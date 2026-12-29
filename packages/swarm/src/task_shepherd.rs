//! Multi-child parent task ephemeral `pm-task-<id>` shepherd identity, ownership resolution, and
//! compact index helpers.
//!
//! Built directly over explicit parent `task` `Node`s (`subtask_of` edges in `packages/tasks`),
//! read-compatible legacy `goal` `Node`s (`step_of` edges), `derived_from` provenance edges, and
//! read-only `Actor` `Node`s (`role:pm`) with zero new `Store` tables. Scoped `pm` shepherding is
//! strictly limited to multi-child parent tasks (`>= MIN_PM_SHEPHERD_CHILDREN` live children).

use crate::activity::{normalize_node_ref, EVENT_WORKER_ERROR};
use crate::actor_bridge::watchdog::{
    ephemeral_for_tasks, is_actor_node_wakeable, is_paged_out_wakeable_actor,
};
use crate::actors::{
    canonical_actor_id, is_ephemeral_actor, is_retired_actor, strip_agent_prefix, Actor, TAG_ACTOR,
    TAG_OFFLINE, TAG_RETIRED,
};
use crate::conversation::BRANCH_TAG;
use crate::edges::{
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_STEP_OF, EDGE_KIND_SUBTASK_OF, TAG_GOAL, TAG_TASK,
};
use crate::role_fork::{fork_parent_of_actor, is_fork_actor, is_fork_node};
use crate::store_util::{has_tag, read_edges, read_node, read_nodes, status_of};
use crate::task_dispatch::short_id_hash;
use impromptu_core::StateFn;
use impromptu_core::state::{opt_trimmed, Node, NodeQuery, StoreEvent, STORE_PRINCIPAL};
use impromptu_core::state::{StoreBackend, StoreBackendExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// Canonical role name for ephemeral per-task PM shepherds.
pub const ROLE_PM: &str = "pm";
/// Canonical role tag stamped on every per-task `pm-task-<id>` actor.
pub const TAG_ROLE_PM: &str = "role:pm";
/// Canonical role tag for standing/forked lead coordinators.
pub const TAG_ROLE_LEAD: &str = "role:lead";
/// Minimum live child subtasks (`subtask_of`, or legacy `step_of`) required for read-only `pm`
/// shepherding on a parent task.
pub const MIN_PM_SHEPHERD_CHILDREN: usize = 2;
/// Required bare-principal prefix for distinct PM shepherd instances (never bare `pm`).
/// Retained for routing/retiring already-persisted legacy `agent:pm-*` shepherds.
pub const PM_PRINCIPAL_PREFIX: &str = "pm-";
/// Canonical bare-principal prefix minted for new per-task PM shepherds (`pm-task-<id>`).
pub const PM_TASK_PRINCIPAL_PREFIX: &str = "pm-task-";
/// Header tag for `lead`'s compact changed-only active PM-shepherded tasks index.
pub const ACTIVE_PM_TASKS_INDEX_TAG: &str = "[active-pm-tasks]";
/// Actor `meta` key recording the owning scope node ID of a PM shepherd.
pub const META_SHEPHERD_SCOPE_ID: &str = "goal_id";
/// Actor `meta` key recording the shepherded task's originating human thread root ID.
pub const META_ORIGIN_THREAD_ID: &str = "origin_thread_id";
/// Compact completion (or cross-task escalation) receipt event emitted when a PM closes out.
pub const EVENT_TASK_PM_RECEIPT: &str = "goal.pm_receipt";
/// Maximum entries rendered in `lead`'s compact active PM tasks index.
pub const MAX_ACTIVE_PM_TASKS_INDEX_ENTRIES: usize = 24;

const PRIMARY_LEAD_ID: &str = "agent:lead";
const ROLE_LEAD: &str = "lead";
const GOAL_QUERY_LIMIT: usize = 500;
const MAX_WALK_HOPS: usize = 16;
const MAX_INDEX_TITLE_CHARS: usize = 80;
const PM_TASK_SLUG_MAX_LEN: usize = 25;
const TERMINAL_GOAL_EXCLUDE_TAGS: &[&str] = &[
    "status:shipped",
    "status:archived",
    "status:done",
    "status:closed",
    "status:cancelled",
    "status:canceled",
];

/// Active, wakeable per-task PM shepherd resolved for a shepherded scope, task, or thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskShepherd {
    pub goal_id: String,
    /// Canonical `agent:pm-<id>` actor ID (newly minted as `agent:pm-task-<id>`).
    pub pm_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    pub title: String,
}

/// Liveness classification of a shepherded task's declared `pm-<id>` shepherd for `lead`'s index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskShepherdState {
    Active,
    PagedOut,
    Offline,
    Retired,
    Missing,
}

impl TaskShepherdState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::PagedOut => "paged_out",
            Self::Offline => "offline",
            Self::Retired => "retired",
            Self::Missing => "missing",
        }
    }
}

/// One row of `lead`'s compact active PM-shepherded tasks index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePmTaskIndexEntry {
    pub goal_id: String,
    pub title: String,
    pub status: String,
    /// Canonical `agent:pm-<id>` actor ID (newly minted as `agent:pm-task-<id>`).
    pub pm_id: String,
    pub pm_state: TaskShepherdState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    pub step_count: usize,
}

fn task_pm_slug_parts(scope_id: &str) -> (String, bool) {
    let raw = scope_id.trim();
    let clean = raw.strip_prefix("node:").unwrap_or(raw).trim();
    let mut normalized = String::with_capacity(clean.len());
    let mut needs_hash = false;
    for ch in clean.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            normalized.push(ch.to_ascii_lowercase());
        } else {
            normalized.push('-');
            needs_hash = true;
        }
    }
    let trimmed = normalized.trim_matches('-');
    if trimmed.len() != normalized.len() {
        needs_hash = true;
    }
    let stripped = if let Some(rest) = trimmed.strip_prefix("goal-auto-task-") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("goal-task-") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("goal-") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("task-") {
        rest
    } else if let Some(rest) =
        trimmed.strip_prefix("goal_").or_else(|| trimmed.strip_prefix("task_"))
    {
        needs_hash = true;
        rest
    } else if matches!(trimmed, "goal" | "task") {
        ""
    } else {
        trimmed
    };
    let sanitized = if stripped.contains("goal") {
        needs_hash = true;
        stripped.replace("goal", "task")
    } else {
        stripped.to_string()
    };
    let mut stem = sanitized.trim_matches(['-', '_']);
    if stem.len() != sanitized.len() {
        needs_hash = true;
    }
    if stem.len() > PM_TASK_SLUG_MAX_LEN {
        stem = stem[..PM_TASK_SLUG_MAX_LEN].trim_end_matches(['-', '_']);
        needs_hash = true;
    }
    (stem.to_string(), needs_hash || stem.is_empty())
}

fn format_task_pm_principal(stem: &str, hash_input: Option<&str>) -> String {
    match (stem.is_empty(), hash_input) {
        (true, src) => {
            format!("{PM_TASK_PRINCIPAL_PREFIX}{:06x}", short_id_hash(src.unwrap_or("")) & 0xff_ffff)
        }
        (false, Some(src)) => {
            format!("{PM_TASK_PRINCIPAL_PREFIX}{stem}-{:06x}", short_id_hash(src) & 0xff_ffff)
        }
        (false, None) => format!("{PM_TASK_PRINCIPAL_PREFIX}{stem}"),
    }
}

/// Deterministic, bounded bare principal (`pm-task-<slug>`, `<= 40` chars) for a dedicated
/// per-task PM shepherd, matching `worker-task-<id>` / `reviewer-task-<id>` and never containing
/// `goal`.
pub fn task_pm_principal(scope_id: &str) -> String {
    let (stem, needs_hash) = task_pm_slug_parts(scope_id);
    format_task_pm_principal(&stem, needs_hash.then_some(scope_id))
}

/// Deterministic canonical actor ID (`agent:pm-task-<slug>`) for a dedicated per-task PM shepherd.
pub fn task_pm_actor_id(scope_id: &str) -> String {
    format!("agent:{}", task_pm_principal(scope_id))
}

/// Returns `true` when `raw` names a distinct `pm-<id>` agent instance (never bare `pm`, `human:*`,
/// or `role:*`).
pub fn is_pm_instance_principal(raw: &str) -> bool {
    let clean = raw.trim().trim_start_matches('@').trim();
    if clean.is_empty() || clean == STORE_PRINCIPAL {
        return false;
    }
    let bare = if let Some(rest) = clean.strip_prefix("agent:") {
        rest
    } else if clean.contains(':') {
        return false;
    } else {
        clean
    };
    bare.strip_prefix(PM_PRINCIPAL_PREFIX).is_some_and(|suffix| !suffix.trim().is_empty())
}

/// Returns `true` when `status` closes a goal and permits retiring its `pm-<id>` shepherd.
pub fn is_shepherd_terminal_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "shipped" | "archived" | "done" | "closed" | "cancelled" | "canceled"
    )
}

/// Returns `true` when `node` is deleted or carries a terminal goal status.
pub fn is_shepherd_terminal_node(node: &Node) -> bool {
    node.deleted || status_of(&node.tags, &node.body).as_deref().is_some_and(is_shepherd_terminal_status)
}

/// Extracts the canonical `agent:pm-<id>` owner declared in `node.body.owner`, if any.
pub(crate) fn node_declared_pm_owner(node: &Node) -> Option<String> {
    if node.deleted {
        return None;
    }
    let raw = opt_trimmed(node.body.get("owner").and_then(Value::as_str))?;
    if !is_pm_instance_principal(&raw) {
        return None;
    }
    let cid = canonical_actor_id(&raw).ok()?;
    is_pm_instance_principal(&cid).then_some(cid)
}

/// Extracts the canonical `agent:pm-<id>` owner declared on a parent `task` (or legacy `goal`)
/// node's `body.owner`, if any.
pub fn task_declared_pm_owner(node: &Node) -> Option<String> {
    if !is_work_node(node) {
        return None;
    }
    node_declared_pm_owner(node)
}

/// Extracts the originating thread root ID recorded on a goal node, if any.
pub fn task_origin_thread_id(goal: &Node) -> Option<String> {
    ["origin_thread_id", "thread_id", "origin_message_id"]
        .into_iter()
        .find_map(|k| goal.body.get(k).and_then(Value::as_str).and_then(normalize_node_ref))
}

/// Returns `true` when `node` is a distinct `pm-<id>` shepherd actor (`role:pm`, non-fork).
pub fn is_pm_shepherd_actor_node(node: &Node) -> bool {
    !node.deleted
        && has_tag(&node.tags, TAG_ACTOR)
        && is_pm_instance_principal(&node.id)
        && !is_fork_node(node)
        && has_tag(&node.tags, TAG_ROLE_PM)
}

/// Returns `true` when `node` is an ephemeral task-scoped `pm-<id>` shepherd actor that should not
/// receive broad `@role:pm` fan-out.
pub fn is_scoped_pm_shepherd_node(node: &Node) -> bool {
    is_pm_shepherd_actor_node(node) && is_ephemeral_actor(&Actor::from_node(node, None))
}

/// Returns `true` when `actor` is an ephemeral task-scoped `pm-<id>` shepherd.
pub fn is_scoped_pm_shepherd_actor(actor: &Actor) -> bool {
    is_pm_instance_principal(&actor.id)
        && has_tag(&actor.tags, TAG_ROLE_PM)
        && is_ephemeral_actor(actor)
}

/// Returns `true` when `node` is a `pm-<id>` shepherd eligible to receive wakes (online and not
/// retired, or intentionally paged out with a valid respawn spec).
pub fn is_wakeable_pm_shepherd_node(node: &Node) -> bool {
    is_pm_shepherd_actor_node(node) && is_actor_node_wakeable(node)
}

/// Returns `true` when an existing actor node is a non-PM actor (e.g. standing
/// `role:program_manager` named `agent:pm-board`) that must not be treated as a pooled PM.
pub fn is_non_pm_existing_actor(node: &Node) -> bool {
    !node.deleted
        && has_tag(&node.tags, TAG_ACTOR)
        && (!has_tag(&node.tags, TAG_ROLE_PM) || !is_ephemeral_actor(&Actor::from_node(node, None)))
}

/// Classifies the liveness of a goal's declared `pm-<id>` actor node.
pub fn classify_pm_actor_state(node: Option<&Node>) -> TaskShepherdState {
    let Some(n) = node.filter(|n| !n.deleted && has_tag(&n.tags, TAG_ACTOR)) else {
        return TaskShepherdState::Missing;
    };
    let actor = Actor::from_node(n, None);
    if is_retired_actor(&actor) || has_tag(&n.tags, TAG_RETIRED) {
        TaskShepherdState::Retired
    } else if !has_tag(&n.tags, TAG_OFFLINE) && is_actor_node_wakeable(n) {
        TaskShepherdState::Active
    } else if is_paged_out_wakeable_actor(&actor) {
        TaskShepherdState::PagedOut
    } else {
        TaskShepherdState::Offline
    }
}

/// Returns `true` when `raw` syntactically addresses `lead` (`lead`, `agent:lead`, `role:lead`).
pub fn is_lead_target_str(raw: &str) -> bool {
    let clean = raw.trim().trim_start_matches('@').trim();
    clean.eq_ignore_ascii_case(ROLE_LEAD)
        || clean.eq_ignore_ascii_case(PRIMARY_LEAD_ID)
        || clean.eq_ignore_ascii_case(TAG_ROLE_LEAD)
}

/// Returns `true` when `node` is `agent:lead`, carries `role:lead`, or is a prefix fork of `lead`.
pub fn is_lead_actor_node(node: &Node) -> bool {
    if node.id.eq_ignore_ascii_case(PRIMARY_LEAD_ID) || has_tag(&node.tags, TAG_ROLE_LEAD) {
        return true;
    }
    let actor = Actor::from_node(node, None);
    fork_parent_of_actor(&actor)
        .is_some_and(|p| strip_agent_prefix(&p).eq_ignore_ascii_case(ROLE_LEAD))
}

/// Returns `true` when `raw` addresses `lead` or resolves to a `role:lead` actor in `store`.
pub fn is_lead_target_sync(store: &dyn StoreBackend, raw: &str) -> bool {
    if is_lead_target_str(raw) {
        return true;
    }
    let clean = raw.trim().trim_start_matches('@').trim();
    if clean.starts_with("human:") || clean.starts_with("role:") || clean.starts_with("node:") {
        return false;
    }
    canonical_actor_id(clean)
        .ok()
        .and_then(|cid| store.node_get(&cid).ok().flatten())
        .is_some_and(|n| !n.deleted && is_lead_actor_node(&n))
}

/// Returns `true` when `raw` addresses `lead` or resolves to a `role:lead` actor via `StateFn`.
pub async fn is_lead_target_state(raw: &str, sf: &StateFn) -> Result<bool, String> {
    if is_lead_target_str(raw) {
        return Ok(true);
    }
    let clean = raw.trim().trim_start_matches('@').trim();
    if clean.starts_with("human:") || clean.starts_with("role:") || clean.starts_with("node:") {
        return Ok(false);
    }
    let Ok(cid) = canonical_actor_id(clean) else {
        return Ok(false);
    };
    Ok(read_node(sf, &cid).await?.is_some_and(|n| !n.deleted && is_lead_actor_node(&n)))
}

/// Canonical marker for an off-topic peel-off handoff routed from a `pm-task-<id>` to `role:lead`.
pub const PM_PEEL_OFF_MARKER: &str = "[peel-off]";
/// Node `body` key recording when an open node first acquired its current active `pm-<id>` claim.
pub const FIELD_PM_ASSIGNED_MS: &str = "pm_assigned_ms";

/// Returns `true` when `node` is a live `goal` or `task` work node whose PM ownership is
/// authoritative (so an unowned work node does not inherit an enclosing thread's PM).
pub(crate) fn is_work_node(node: &Node) -> bool {
    !node.deleted && (has_tag(&node.tags, TAG_GOAL) || has_tag(&node.tags, TAG_TASK))
}

/// Returns `true` when `raw` resolves to a live `goal` or `task` work node via `StateFn`.
pub(crate) async fn is_live_work_node_state(raw: &str, sf: &StateFn) -> Result<bool, String> {
    let Some(id) = normalize_node_ref(raw) else {
        return Ok(false);
    };
    Ok(read_node(sf, &id).await?.as_ref().is_some_and(is_work_node))
}

/// Returns `true` when `raw` resolves to a `role:pm` `pm-<id>` shepherd actor in `store`.
pub fn is_pm_shepherd_actor_sync(store: &dyn StoreBackend, raw: &str) -> bool {
    if !is_pm_instance_principal(raw) {
        return false;
    }
    let clean = raw.trim().trim_start_matches('@').trim();
    canonical_actor_id(clean)
        .ok()
        .and_then(|cid| store.node_get(&cid).ok().flatten())
        .as_ref()
        .is_some_and(is_pm_shepherd_actor_node)
}

/// Returns `true` when `raw` resolves to a `role:pm` `pm-<id>` shepherd actor via `StateFn`.
pub async fn is_pm_shepherd_actor_state(raw: &str, sf: &StateFn) -> Result<bool, String> {
    if !is_pm_instance_principal(raw) {
        return Ok(false);
    }
    let clean = raw.trim().trim_start_matches('@').trim();
    let Ok(cid) = canonical_actor_id(clean) else {
        return Ok(false);
    };
    Ok(read_node(sf, &cid).await?.as_ref().is_some_and(is_pm_shepherd_actor_node))
}

pub(crate) fn is_non_pm_shepherd_actor_node(node: &Node) -> bool {
    !node.deleted && has_tag(&node.tags, TAG_ACTOR) && !is_pm_shepherd_actor_node(node)
}

fn goal_title(goal: &Node) -> String {
    opt_trimmed(goal.body.get("title").and_then(Value::as_str))
        .unwrap_or_else(|| goal.id.clone())
}

fn build_shepherd(goal: &Node, pm_id: String) -> TaskShepherd {
    TaskShepherd {
        goal_id: goal.id.clone(),
        pm_id,
        origin_thread_id: task_origin_thread_id(goal),
        title: goal_title(goal),
    }
}

fn sort_goals_newest_first(goals: &mut [Node]) {
    goals.sort_by(|a, b| (Reverse(a.updated_at), a.id.as_str()).cmp(&(Reverse(b.updated_at), b.id.as_str())));
}

fn shepherd_claim_ms(goal: &Node) -> i64 {
    [FIELD_PM_ASSIGNED_MS, "created_ms", "created_at"]
        .into_iter()
        .find_map(|k| goal.body.get(k).and_then(Value::as_i64))
        .unwrap_or(goal.updated_at)
}

fn natural_id_key(id: &str) -> (&str, u8, u64, &str) {
    if let Some((prefix, suffix)) = id.rsplit_once('-') {
        if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(n) = suffix.parse::<u64>() {
                return (prefix, 0, n, id);
            }
        }
    }
    (id, 1, 0, id)
}

fn is_eligible_derived_thread_candidate(
    goal: &Node,
    thread_ids: &BTreeSet<String>,
    linked_to_root: bool,
) -> bool {
    if is_shepherd_terminal_node(goal) || task_declared_pm_owner(goal).is_none() {
        return false;
    }
    // A shepherd whose primary thread lives elsewhere only competes on this thread when attached
    // directly to its root (e.g. `add_origins` on a new top-level post), never via a provenance
    // back-link to a peeled-off mid-thread reply.
    match task_origin_thread_id(goal) {
        Some(ot) if !thread_ids.contains(&ot) => linked_to_root,
        _ => true,
    }
}

/// Orders open PM-owned thread candidates so the single original default owner stays pinned until
/// its parent task finishes: primary-thread owners before foreign `add_origins` links, earliest PM
/// claim timestamp (`pm_assigned_ms`, falling back to `created_ms`/`created_at`/`updated_at`),
/// thread-root origin anchor, then natural ID (`task-9` before `task-10`).
fn sort_thread_owner_candidates(
    goals: &mut [Node],
    thread_ids: &BTreeSet<String>,
    thread_root: Option<&str>,
) {
    let rank = |g: &Node| {
        let primary_rank =
            u8::from(!task_origin_thread_id(g).is_some_and(|ot| thread_ids.contains(&ot)));
        let claim_ms = shepherd_claim_ms(g);
        let root_anchor_rank = u8::from(!thread_root.is_some_and(|root| {
            body_node_ref(&g.body, "origin_message_id").as_deref() == Some(root)
        }));
        (primary_rank, claim_ms, root_anchor_rank)
    };
    goals.sort_by(|a, b| (rank(a), natural_id_key(&a.id)).cmp(&(rank(b), natural_id_key(&b.id))));
}

fn is_safe_query_value(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| matches!(c, '&' | '=' | '?' | ',' | '\n' | '\r'))
}

fn body_node_ref(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).and_then(normalize_node_ref)
}

fn direct_work_refs(node: &Node) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["goal_id", "task_id", "node_id"] {
        if let Some(id) = body_node_ref(&node.body, key) {
            if id != node.id
                && !matches!(id.as_str(), "new" | "none")
                && !out.iter().any(|cur| cur == &id)
            {
                out.push(id);
            }
        }
    }
    out
}

fn parent_thread_ref(node: &Node) -> Option<String> {
    crate::conversation::parent_thread_ref(node)
}

/// Collects candidate bound node IDs (`working_on`, `meta.task_id`, `meta.goal_id`,
/// `meta.scope_id`, `ephemeral_for:*`) for an actor.
pub fn actor_bound_node_refs(actor: &Actor) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        if let Some(id) = normalize_node_ref(raw) {
            if !out.iter().any(|cur| cur == &id) {
                out.push(id);
            }
        }
    };
    if let Some(ref wo) = actor.working_on {
        push(wo);
    }
    for key in ["task_id", META_SHEPHERD_SCOPE_ID, "scope_id", "ephemeral_for"] {
        if let Some(raw) = actor.meta.get(key).and_then(Value::as_str) {
            push(raw);
        }
    }
    for tid in ephemeral_for_tasks(actor) {
        push(&tid);
    }
    out
}

// --- Multi-child parent task membership & synchronous `&dyn StoreBackend` resolution ---

fn explicit_legacy_goal_id(node: &Node) -> Option<String> {
    node.body
        .get("goal_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !matches!(*s, "none" | "new"))
        .and_then(normalize_node_ref)
}

/// Lists sorted unique live child task IDs attached to `parent_id` via `subtask_of` (and
/// read-compatible legacy `step_of`) edges targeting `node:<parent_id>`, plus live tasks carrying
/// an explicit `body.goal_id == parent_id` for legacy `goal`-tagged nodes with no containment edge.
pub fn parent_child_ids(store: &dyn StoreBackend, parent_id: &str) -> Result<Vec<String>, String> {
    let Some(pid) = normalize_node_ref(parent_id) else {
        return Ok(Vec::new());
    };
    let dst = format!("node:{pid}");
    let mut seen = BTreeSet::new();
    let mut live = Vec::new();
    for kind in [EDGE_KIND_SUBTASK_OF, EDGE_KIND_STEP_OF] {
        for e in store.edge_list_by_kind(None, Some(&dst), Some(kind))? {
            if e.src != pid
                && seen.insert(e.src.clone())
                && store.node_get(&e.src)?.is_some_and(|n| !n.deleted)
            {
                live.push(e.src);
            }
        }
    }
    if store
        .node_get(&pid)?
        .is_some_and(|n| !n.deleted && has_tag(&n.tags, TAG_GOAL) && !has_tag(&n.tags, TAG_TASK))
    {
        let tasks = store.node_query(NodeQuery {
            tags: vec![TAG_TASK.into()],
            limit: Some(GOAL_QUERY_LIMIT),
            ..Default::default()
        })?;
        for task in tasks {
            if task.deleted
                || task.id == pid
                || seen.contains(&task.id)
                || explicit_legacy_goal_id(&task).as_deref() != Some(pid.as_str())
            {
                continue;
            }
            let has_explicit_parent = store
                .edge_list_by_kind(Some(&task.id), None, Some(EDGE_KIND_SUBTASK_OF))?
                .into_iter()
                .chain(store.edge_list_by_kind(Some(&task.id), None, Some(EDGE_KIND_STEP_OF))?)
                .any(|e| normalize_node_ref(&e.dst).is_some());
            if !has_explicit_parent && seen.insert(task.id.clone()) {
                live.push(task.id);
            }
        }
    }
    live.sort();
    Ok(live)
}

fn count_live_children_at_least_sync(
    store: &dyn StoreBackend,
    parent_id: &str,
    min_children: usize,
) -> Result<bool, String> {
    if min_children == 0 {
        return Ok(true);
    }
    let dst = format!("node:{parent_id}");
    let mut seen = BTreeSet::new();
    let mut count = 0usize;
    for kind in [EDGE_KIND_SUBTASK_OF, EDGE_KIND_STEP_OF] {
        for e in store.edge_list_by_kind(None, Some(&dst), Some(kind))? {
            if e.src != parent_id
                && seen.insert(e.src.clone())
                && store.node_get(&e.src)?.is_some_and(|n| is_work_node(&n))
            {
                count += 1;
                if count >= min_children {
                    return Ok(true);
                }
            }
        }
    }
    if store
        .node_get(parent_id)?
        .is_some_and(|n| !n.deleted && has_tag(&n.tags, TAG_GOAL) && !has_tag(&n.tags, TAG_TASK))
    {
        for task in store.node_query(NodeQuery {
            tags: vec![TAG_TASK.into()],
            limit: Some(GOAL_QUERY_LIMIT),
            ..Default::default()
        })? {
            if task.id == parent_id
                || seen.contains(&task.id)
                || !is_work_node(&task)
                || explicit_legacy_goal_id(&task).as_deref() != Some(parent_id)
            {
                continue;
            }
            let has_explicit_parent = store
                .edge_list_by_kind(Some(&task.id), None, Some(EDGE_KIND_SUBTASK_OF))?
                .into_iter()
                .chain(store.edge_list_by_kind(Some(&task.id), None, Some(EDGE_KIND_STEP_OF))?)
                .any(|e| normalize_node_ref(&e.dst).is_some());
            if !has_explicit_parent && seen.insert(task.id) {
                count += 1;
                if count >= min_children {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

async fn count_live_children_at_least_state(
    parent_id: &str,
    min_children: usize,
    sf: &StateFn,
) -> Result<bool, String> {
    if min_children == 0 {
        return Ok(true);
    }
    if !is_safe_query_value(parent_id) {
        return Ok(false);
    }
    let mut seen = BTreeSet::new();
    let mut count = 0usize;
    for kind in [EDGE_KIND_SUBTASK_OF, EDGE_KIND_STEP_OF] {
        for e in read_edges(sf, &format!("edges?dst=node:{parent_id}&kind={kind}")).await? {
            if e.src != parent_id
                && seen.insert(e.src.clone())
                && read_node(sf, &e.src).await?.is_some_and(|n| is_work_node(&n))
            {
                count += 1;
                if count >= min_children {
                    return Ok(true);
                }
            }
        }
    }
    if read_node(sf, parent_id)
        .await?
        .is_some_and(|n| !n.deleted && has_tag(&n.tags, TAG_GOAL) && !has_tag(&n.tags, TAG_TASK))
    {
        for task in read_nodes(sf, &format!("nodes?tags={TAG_TASK}&limit={GOAL_QUERY_LIMIT}")).await?
        {
            if task.id == parent_id
                || seen.contains(&task.id)
                || !is_work_node(&task)
                || explicit_legacy_goal_id(&task).as_deref() != Some(parent_id)
                || !is_safe_query_value(&task.id)
            {
                continue;
            }
            let has_sub = !read_edges(
                sf,
                &format!("edges?src={}&kind={EDGE_KIND_SUBTASK_OF}", task.id),
            )
            .await?
            .is_empty();
            let has_step = !has_sub
                && !read_edges(sf, &format!("edges?src={}&kind={EDGE_KIND_STEP_OF}", task.id))
                    .await?
                    .is_empty();
            if !has_sub && !has_step && seen.insert(task.id) {
                count += 1;
                if count >= min_children {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Returns `true` when `node` is a live parent `task` (or legacy `goal`) with at least
/// [`MIN_PM_SHEPHERD_CHILDREN`] live child tasks via `subtask_of`/`step_of`.
pub fn is_multi_child_parent_sync(store: &dyn StoreBackend, node: &Node) -> Result<bool, String> {
    if !is_work_node(node) {
        return Ok(false);
    }
    count_live_children_at_least_sync(store, &node.id, MIN_PM_SHEPHERD_CHILDREN)
}

/// Async [`StateFn`] counterpart of [`is_multi_child_parent_sync`].
pub async fn is_multi_child_parent_state(node: &Node, sf: &StateFn) -> Result<bool, String> {
    if !is_work_node(node) {
        return Ok(false);
    }
    count_live_children_at_least_state(&node.id, MIN_PM_SHEPHERD_CHILDREN, sf).await
}

fn query_open_pm_parents_sync(store: &dyn StoreBackend) -> Result<Vec<Node>, String> {
    let exclude_tags: Vec<String> =
        TERMINAL_GOAL_EXCLUDE_TAGS.iter().map(|s| (*s).to_string()).collect();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tag in [TAG_TASK, TAG_GOAL] {
        let open = store.node_query(NodeQuery {
            tags: vec![tag.into()],
            exclude_tags: exclude_tags.clone(),
            limit: Some(GOAL_QUERY_LIMIT),
            ..Default::default()
        })?;
        for node in open {
            if !is_shepherd_terminal_node(&node)
                && task_declared_pm_owner(&node).is_some()
                && seen.insert(node.id.clone())
            {
                out.push(node);
            }
        }
    }
    Ok(out)
}

async fn query_open_pm_parents_state(sf: &StateFn) -> Result<Vec<Node>, String> {
    let exclude = TERMINAL_GOAL_EXCLUDE_TAGS.join(",");
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tag in [TAG_TASK, TAG_GOAL] {
        let open = read_nodes(
            sf,
            &format!("nodes?tags={tag}&exclude_tags={exclude}&limit={GOAL_QUERY_LIMIT}"),
        )
        .await?;
        for node in open {
            if !is_shepherd_terminal_node(&node)
                && task_declared_pm_owner(&node).is_some()
                && seen.insert(node.id.clone())
            {
                out.push(node);
            }
        }
    }
    Ok(out)
}

fn active_shepherd_for_scope_sync(store: &dyn StoreBackend, goal: &Node) -> Result<Option<TaskShepherd>, String> {
    if is_shepherd_terminal_node(goal) {
        return Ok(None);
    }
    let Some(pm_id) = task_declared_pm_owner(goal) else {
        return Ok(None);
    };
    if !is_multi_child_parent_sync(store, goal)? {
        return Ok(None);
    }
    let wakeable = store
        .node_get(&pm_id)?
        .as_ref()
        .is_some_and(is_wakeable_pm_shepherd_node);
    Ok(wakeable.then(|| build_shepherd(goal, pm_id)))
}

/// Resolves the active, wakeable `pm-<id>` shepherd for `task_id` via `subtask_of`/`step_of`
/// ancestor parent edges (bound strictly to multi-child parent tasks).
pub fn resolve_active_pm_for_task_sync(
    store: &dyn StoreBackend,
    task_id: &str,
) -> Result<Option<TaskShepherd>, String> {
    let Some(start) = normalize_node_ref(task_id) else {
        return Ok(None);
    };
    let mut visited = BTreeSet::from([start.clone()]);
    let mut frontier = vec![start];
    for _ in 0..MAX_WALK_HOPS {
        if frontier.is_empty() {
            break;
        }
        let mut parents = Vec::new();
        let mut next_frontier = Vec::new();
        for tid in frontier {
            let mut edges = store.edge_list_by_kind(Some(&tid), None, Some(EDGE_KIND_SUBTASK_OF))?;
            edges.extend(store.edge_list_by_kind(Some(&tid), None, Some(EDGE_KIND_STEP_OF))?);
            let mut parent_refs: Vec<String> =
                edges.into_iter().filter_map(|e| normalize_node_ref(&e.dst)).collect();
            let mut from_legacy_goal_field = false;
            if parent_refs.is_empty() {
                if let Some(gid) = store
                    .node_get(&tid)?
                    .filter(|n| !n.deleted)
                    .as_ref()
                    .and_then(explicit_legacy_goal_id)
                {
                    parent_refs.push(gid);
                    from_legacy_goal_field = true;
                }
            }
            for raw_gid in parent_refs {
                let Some(gid) = Some(raw_gid).filter(|id| visited.insert(id.clone())) else {
                    continue;
                };
                if let Some(g) = store.node_get(&gid)?.filter(|n| {
                    !n.deleted
                        && (!from_legacy_goal_field
                            || (has_tag(&n.tags, TAG_GOAL) && !has_tag(&n.tags, TAG_TASK)))
                }) {
                    next_frontier.push(g.id.clone());
                    if !is_shepherd_terminal_node(&g) && task_declared_pm_owner(&g).is_some() {
                        parents.push(g);
                    }
                }
            }
        }
        sort_goals_newest_first(&mut parents);
        for g in &parents {
            if let Some(s) = active_shepherd_for_scope_sync(store, g)? {
                return Ok(Some(s));
            }
        }
        frontier = next_frontier;
    }
    Ok(None)
}

fn has_any_wakeable_pm_sync(store: &dyn StoreBackend) -> Result<bool, String> {
    let pms = store.node_query(NodeQuery {
        tags: vec![TAG_ACTOR.into(), TAG_ROLE_PM.into()],
        exclude_tags: vec![TAG_RETIRED.into()],
        limit: Some(GOAL_QUERY_LIMIT),
        ..Default::default()
    })?;
    Ok(pms.iter().any(is_wakeable_pm_shepherd_node))
}

fn resolve_active_pm_for_threads_sync(
    store: &dyn StoreBackend,
    thread_ids: &BTreeSet<String>,
    thread_root: Option<&str>,
) -> Result<Option<TaskShepherd>, String> {
    if thread_ids.is_empty() || !has_any_wakeable_pm_sync(store)? {
        return Ok(None);
    }
    let mut derived_srcs: BTreeMap<String, bool> = BTreeMap::new();
    for tid in thread_ids {
        let is_root = thread_root == Some(tid.as_str());
        let dst = format!("node:{tid}");
        for e in store.edge_list_by_kind(None, Some(&dst), Some(EDGE_KIND_DERIVED_FROM))? {
            *derived_srcs.entry(e.src).or_insert(false) |= is_root;
        }
    }
    let mut candidates = Vec::new();
    let mut seen = BTreeSet::new();
    for (src, linked_to_root) in derived_srcs {
        if let Some(g) = store.node_get(&src)? {
            if is_eligible_derived_thread_candidate(&g, thread_ids, linked_to_root)
                && is_multi_child_parent_sync(store, &g)?
                && seen.insert(g.id.clone())
            {
                candidates.push(g);
            }
        }
    }
    for g in query_open_pm_parents_sync(store)? {
        if !seen.contains(&g.id)
            && task_origin_thread_id(&g).is_some_and(|ot| thread_ids.contains(&ot))
            && is_multi_child_parent_sync(store, &g)?
        {
            seen.insert(g.id.clone());
            candidates.push(g);
        }
    }
    sort_thread_owner_candidates(&mut candidates, thread_ids, thread_root);
    for g in &candidates {
        let Some(pm_id) = task_declared_pm_owner(g) else {
            continue;
        };
        let pm_node = store.node_get(&pm_id)?;
        if pm_node.as_ref().is_some_and(is_wakeable_pm_shepherd_node) {
            return Ok(Some(build_shepherd(g, pm_id)));
        }
        if pm_node.as_ref().is_some_and(is_non_pm_shepherd_actor_node) {
            continue;
        }
        // Keep the open default owner's thread falling back to `lead` while its shepherd is
        // offline, retired, or missing instead of letting a spun-off PM hijack it.
        return Ok(None);
    }
    Ok(None)
}

fn resolve_direct_work_refs_sync(
    store: &dyn StoreBackend,
    node: &Node,
) -> Result<Option<Option<TaskShepherd>>, String> {
    let mut saw_work_ref = false;
    for wref in direct_work_refs(node) {
        if let Some(wn) = store.node_get(&wref)?.filter(|n| !n.deleted) {
            if is_work_node(&wn) {
                saw_work_ref = true;
                if let Some(s) = active_shepherd_for_scope_sync(store, &wn)? {
                    return Ok(Some(Some(s)));
                }
                if has_tag(&wn.tags, TAG_TASK) {
                    if let Some(s) = resolve_active_pm_for_task_sync(store, &wn.id)? {
                        return Ok(Some(Some(s)));
                    }
                }
            }
        }
    }
    Ok(saw_work_ref.then_some(None))
}

/// Resolves the active, wakeable `pm-<id>` shepherd for a goal, task, or thread/message node ID.
///
/// When `include_self_as_thread` is `false`, a standalone root message with no parent/thread ref
/// skips thread-level goal matching.
pub fn resolve_active_pm_for_node_sync(
    store: &dyn StoreBackend,
    node_id: &str,
    include_self_as_thread: bool,
) -> Result<Option<TaskShepherd>, String> {
    let Some(start) = normalize_node_ref(node_id) else {
        return Ok(None);
    };
    let mut thread_ids = BTreeSet::new();
    let mut thread_root = None;
    if include_self_as_thread {
        thread_ids.insert(start.clone());
        thread_root = Some(start.clone());
    }
    let mut visited = BTreeSet::new();
    let mut cur_id = Some(start);
    let mut fallback_thread: Option<String> = None;
    for hop in 0..MAX_WALK_HOPS {
        let Some(id) = cur_id.take().filter(|i| visited.insert(i.clone())) else {
            break;
        };
        let Some(node) = store.node_get(&id)?.filter(|n| !n.deleted) else {
            if let Some(ft) = fallback_thread.take().filter(|f| !visited.contains(f)) {
                thread_ids.insert(ft.clone());
                thread_root = Some(ft.clone());
                cur_id = Some(ft);
                continue;
            }
            break;
        };
        if is_work_node(&node) {
            if let Some(s) = active_shepherd_for_scope_sync(store, &node)? {
                return Ok(Some(s));
            }
            if has_tag(&node.tags, TAG_TASK) {
                return resolve_active_pm_for_task_sync(store, &node.id);
            }
            return Ok(None);
        }
        if hop == 0 {
            if let Some(resolved) = resolve_direct_work_refs_sync(store, &node)? {
                return Ok(resolved);
            }
        }
        let isolated = has_tag(&node.tags, BRANCH_TAG)
            && node.body.get("isolated").and_then(Value::as_bool).unwrap_or(true);
        let mut next = if isolated { None } else { parent_thread_ref(&node) };
        if next.is_none() && !isolated {
            for e in store.edge_list_by_kind(Some(&node.id), None, None)? {
                if crate::conversation::is_reply_edge_kind(&e.kind) && e.dst.starts_with("node:") {
                    if let Some(dst) = normalize_node_ref(&e.dst).filter(|d| d != &node.id) {
                        next = Some(dst);
                        break;
                    }
                }
            }
        }
        if hop > 0 && next.is_none() {
            if let Some(Some(s)) = resolve_direct_work_refs_sync(store, &node)? {
                return Ok(Some(s));
            }
        }
        if isolated {
            break;
        }
        fallback_thread = body_node_ref(&node.body, "thread_id")
            .or_else(|| body_node_ref(&node.body, "threadId"))
            .filter(|ft| ft != &node.id && next.as_deref() != Some(ft.as_str()));
        if let Some(ref nid) = next {
            if !visited.contains(nid) {
                thread_ids.insert(nid.clone());
                thread_root = Some(nid.clone());
            }
        }
        cur_id = next;
    }
    resolve_active_pm_for_threads_sync(store, &thread_ids, thread_root.as_deref())
}

/// Resolves an escalation target for `node_id`: when `fallback` addresses `lead` and `node_id`
/// belongs to an active, wakeable `pm-<id>` (distinct from `exclude_principal`), returns
/// `agent:pm-<id>`; otherwise returns `fallback` unchanged. Never redirects a `role:pm`
/// shepherd's own escalation to a sibling PM.
pub fn resolve_escalation_target_for_node(
    store: &dyn StoreBackend,
    node_id: &str,
    fallback: &str,
    exclude_principal: Option<&str>,
) -> String {
    if !is_lead_target_sync(store, fallback) {
        return fallback.to_string();
    }
    let excluded = exclude_principal.map(strip_agent_prefix).filter(|s| !s.is_empty());
    if excluded.is_some_and(|ex| is_pm_shepherd_actor_sync(store, ex)) {
        return fallback.to_string();
    }
    match resolve_active_pm_for_node_sync(store, node_id, true) {
        Ok(Some(s)) if excluded != Some(strip_agent_prefix(&s.pm_id)) => s.pm_id,
        _ => fallback.to_string(),
    }
}

/// Resolves the active, wakeable `pm-<id>` shepherd (and matching bound node ID) for `actor`,
/// checking `hint_node_id` first, then the actor's bound work refs. Never returns `actor` itself
/// or redirects a `role:pm` shepherd to a sibling PM.
pub fn resolve_active_pm_for_actor_sync(
    store: &dyn StoreBackend,
    principal: &str,
    actor: Option<&Actor>,
    hint_node_id: Option<&str>,
) -> Option<(TaskShepherd, String)> {
    let is_pm = match actor {
        Some(a) => {
            is_pm_instance_principal(&a.id) && has_tag(&a.tags, TAG_ROLE_PM) && !is_fork_actor(a)
        }
        None => is_pm_shepherd_actor_sync(store, principal),
    };
    if is_pm {
        return None;
    }
    let short_me = strip_agent_prefix(principal);
    let mut refs = Vec::new();
    if let Some(h) = hint_node_id.and_then(normalize_node_ref) {
        refs.push(h);
    }
    if let Some(a) = actor {
        for r in actor_bound_node_refs(a) {
            if !refs.iter().any(|cur| cur == &r) {
                refs.push(r);
            }
        }
    }
    for nid in refs {
        if let Ok(Some(s)) = resolve_active_pm_for_node_sync(store, &nid, true) {
            if strip_agent_prefix(&s.pm_id) != short_me {
                return Some((s, nid));
            }
        }
    }
    None
}

// --- Asynchronous `&StateFn` resolution (for Store-scope `WakeRouter`) ---

async fn active_shepherd_for_scope_state(
    goal: &Node,
    sf: &StateFn,
) -> Result<Option<TaskShepherd>, String> {
    if is_shepherd_terminal_node(goal) {
        return Ok(None);
    }
    let Some(pm_id) = task_declared_pm_owner(goal) else {
        return Ok(None);
    };
    if !is_multi_child_parent_state(goal, sf).await? {
        return Ok(None);
    }
    let wakeable = read_node(sf, &pm_id).await?.as_ref().is_some_and(is_wakeable_pm_shepherd_node);
    Ok(wakeable.then(|| build_shepherd(goal, pm_id)))
}

/// Resolves the active, wakeable `pm-<id>` shepherd for `task_id` via `StateFn` (walking
/// `subtask_of`/`step_of` ancestor parent tasks, bound strictly to multi-child parent tasks).
pub async fn resolve_active_pm_for_task_state(
    task_id: &str,
    sf: &StateFn,
) -> Result<Option<TaskShepherd>, String> {
    let Some(start) = normalize_node_ref(task_id) else {
        return Ok(None);
    };
    let mut visited = BTreeSet::from([start.clone()]);
    let mut frontier = vec![start];
    for _ in 0..MAX_WALK_HOPS {
        if frontier.is_empty() {
            break;
        }
        let mut parents = Vec::new();
        let mut next_frontier = Vec::new();
        for tid in frontier {
            if !is_safe_query_value(&tid) {
                continue;
            }
            let mut edges =
                read_edges(sf, &format!("edges?src={tid}&kind={EDGE_KIND_SUBTASK_OF}")).await?;
            edges.extend(
                read_edges(sf, &format!("edges?src={tid}&kind={EDGE_KIND_STEP_OF}")).await?,
            );
            let mut parent_refs: Vec<String> =
                edges.into_iter().filter_map(|e| normalize_node_ref(&e.dst)).collect();
            let mut from_legacy_goal_field = false;
            if parent_refs.is_empty() {
                if let Some(gid) = read_node(sf, &tid)
                    .await?
                    .filter(|n| !n.deleted)
                    .as_ref()
                    .and_then(explicit_legacy_goal_id)
                {
                    parent_refs.push(gid);
                    from_legacy_goal_field = true;
                }
            }
            for raw_gid in parent_refs {
                let Some(gid) = Some(raw_gid).filter(|id| visited.insert(id.clone())) else {
                    continue;
                };
                if let Some(g) = read_node(sf, &gid).await?.filter(|n| {
                    !n.deleted
                        && (!from_legacy_goal_field
                            || (has_tag(&n.tags, TAG_GOAL) && !has_tag(&n.tags, TAG_TASK)))
                }) {
                    next_frontier.push(g.id.clone());
                    if !is_shepherd_terminal_node(&g) && task_declared_pm_owner(&g).is_some() {
                        parents.push(g);
                    }
                }
            }
        }
        sort_goals_newest_first(&mut parents);
        for g in &parents {
            if let Some(s) = active_shepherd_for_scope_state(g, sf).await? {
                return Ok(Some(s));
            }
        }
        frontier = next_frontier;
    }
    Ok(None)
}

async fn has_any_wakeable_pm_state(sf: &StateFn) -> Result<bool, String> {
    let pms = read_nodes(
        sf,
        &format!(
            "nodes?tags={TAG_ACTOR},{TAG_ROLE_PM}&exclude_tags={TAG_RETIRED}&limit={GOAL_QUERY_LIMIT}"
        ),
    )
    .await?;
    Ok(pms.iter().any(is_wakeable_pm_shepherd_node))
}

async fn resolve_active_pm_for_threads_state(
    thread_ids: &BTreeSet<String>,
    thread_root: Option<&str>,
    sf: &StateFn,
) -> Result<Option<TaskShepherd>, String> {
    if thread_ids.is_empty() || !has_any_wakeable_pm_state(sf).await? {
        return Ok(None);
    }
    let mut derived_srcs: BTreeMap<String, bool> = BTreeMap::new();
    for tid in thread_ids {
        if !is_safe_query_value(tid) {
            continue;
        }
        let is_root = thread_root == Some(tid.as_str());
        let edges =
            read_edges(sf, &format!("edges?dst=node:{tid}&kind={EDGE_KIND_DERIVED_FROM}")).await?;
        for e in edges {
            *derived_srcs.entry(e.src).or_insert(false) |= is_root;
        }
    }
    let mut candidates = Vec::new();
    let mut seen = BTreeSet::new();
    for (src, linked_to_root) in derived_srcs {
        if let Some(g) = read_node(sf, &src).await? {
            if is_eligible_derived_thread_candidate(&g, thread_ids, linked_to_root)
                && is_multi_child_parent_state(&g, sf).await?
                && seen.insert(g.id.clone())
            {
                candidates.push(g);
            }
        }
    }
    for g in query_open_pm_parents_state(sf).await? {
        if !seen.contains(&g.id)
            && task_origin_thread_id(&g).is_some_and(|ot| thread_ids.contains(&ot))
            && is_multi_child_parent_state(&g, sf).await?
        {
            seen.insert(g.id.clone());
            candidates.push(g);
        }
    }
    sort_thread_owner_candidates(&mut candidates, thread_ids, thread_root);
    for g in &candidates {
        let Some(pm_id) = task_declared_pm_owner(g) else {
            continue;
        };
        let pm_node = read_node(sf, &pm_id).await?;
        if pm_node.as_ref().is_some_and(is_wakeable_pm_shepherd_node) {
            return Ok(Some(build_shepherd(g, pm_id)));
        }
        if pm_node.as_ref().is_some_and(is_non_pm_shepherd_actor_node) {
            continue;
        }
        // Keep the open default owner's thread falling back to `lead` while its shepherd is
        // offline, retired, or missing instead of letting a spun-off PM hijack it.
        return Ok(None);
    }
    Ok(None)
}

async fn resolve_direct_work_refs_state(
    node: &Node,
    sf: &StateFn,
) -> Result<Option<Option<TaskShepherd>>, String> {
    let mut saw_work_ref = false;
    for wref in direct_work_refs(node) {
        if let Some(wn) = read_node(sf, &wref).await?.filter(|n| !n.deleted) {
            if is_work_node(&wn) {
                saw_work_ref = true;
                if let Some(s) = active_shepherd_for_scope_state(&wn, sf).await? {
                    return Ok(Some(Some(s)));
                }
                if has_tag(&wn.tags, TAG_TASK) {
                    if let Some(s) = resolve_active_pm_for_task_state(&wn.id, sf).await? {
                        return Ok(Some(Some(s)));
                    }
                }
            }
        }
    }
    Ok(saw_work_ref.then_some(None))
}

/// Resolves the active, wakeable `pm-<id>` shepherd for a goal, task, or thread/message node ID
/// via `StateFn`.
pub async fn resolve_active_pm_for_node_state(
    node_id: &str,
    include_self_as_thread: bool,
    sf: &StateFn,
) -> Result<Option<TaskShepherd>, String> {
    let Some(start) = normalize_node_ref(node_id) else {
        return Ok(None);
    };
    let mut thread_ids = BTreeSet::new();
    let mut thread_root = None;
    if include_self_as_thread {
        thread_ids.insert(start.clone());
        thread_root = Some(start.clone());
    }
    let mut visited = BTreeSet::new();
    let mut cur_id = Some(start);
    let mut fallback_thread: Option<String> = None;
    for hop in 0..MAX_WALK_HOPS {
        let Some(id) = cur_id.take().filter(|i| visited.insert(i.clone())) else {
            break;
        };
        let Some(node) = read_node(sf, &id).await?.filter(|n| !n.deleted) else {
            if let Some(ft) = fallback_thread.take().filter(|f| !visited.contains(f)) {
                thread_ids.insert(ft.clone());
                thread_root = Some(ft.clone());
                cur_id = Some(ft);
                continue;
            }
            break;
        };
        if is_work_node(&node) {
            if let Some(s) = active_shepherd_for_scope_state(&node, sf).await? {
                return Ok(Some(s));
            }
            if has_tag(&node.tags, TAG_TASK) {
                return resolve_active_pm_for_task_state(&node.id, sf).await;
            }
            return Ok(None);
        }
        if hop == 0 {
            if let Some(resolved) = resolve_direct_work_refs_state(&node, sf).await? {
                return Ok(resolved);
            }
        }
        let isolated = has_tag(&node.tags, BRANCH_TAG)
            && node.body.get("isolated").and_then(Value::as_bool).unwrap_or(true);
        let mut next = if isolated { None } else { parent_thread_ref(&node) };
        if next.is_none() && !isolated && is_safe_query_value(&node.id) {
            for e in read_edges(sf, &format!("edges?src={}", node.id)).await? {
                if crate::conversation::is_reply_edge_kind(&e.kind) && e.dst.starts_with("node:") {
                    if let Some(dst) = normalize_node_ref(&e.dst).filter(|d| d != &node.id) {
                        next = Some(dst);
                        break;
                    }
                }
            }
        }
        if hop > 0 && next.is_none() {
            if let Some(Some(s)) = resolve_direct_work_refs_state(&node, sf).await? {
                return Ok(Some(s));
            }
        }
        if isolated {
            break;
        }
        fallback_thread = body_node_ref(&node.body, "thread_id")
            .or_else(|| body_node_ref(&node.body, "threadId"))
            .filter(|ft| ft != &node.id && next.as_deref() != Some(ft.as_str()));
        if let Some(ref nid) = next {
            if !visited.contains(nid) {
                thread_ids.insert(nid.clone());
                thread_root = Some(nid.clone());
            }
        }
        cur_id = next;
    }
    resolve_active_pm_for_threads_state(&thread_ids, thread_root.as_deref(), sf).await
}

/// Resolves the active, wakeable `pm-<id>` shepherd for an actor's bound work refs via `StateFn`.
/// Never returns `principal` itself or redirects a `role:pm` shepherd to a sibling PM.
pub async fn resolve_active_pm_for_actor_state(
    principal: &str,
    sf: &StateFn,
) -> Result<Option<(TaskShepherd, String)>, String> {
    let short_me = strip_agent_prefix(principal);
    let Ok(cid) = canonical_actor_id(short_me) else {
        return Ok(None);
    };
    let Some(node) = read_node(sf, &cid).await?.filter(|n| !n.deleted && has_tag(&n.tags, TAG_ACTOR))
    else {
        return Ok(None);
    };
    if is_pm_shepherd_actor_node(&node) {
        return Ok(None);
    }
    let actor = Actor::from_node(&node, None);
    for nid in actor_bound_node_refs(&actor) {
        if let Some(s) = resolve_active_pm_for_node_state(&nid, true, sf).await? {
            if strip_agent_prefix(&s.pm_id) != short_me {
                return Ok(Some((s, nid)));
            }
        }
    }
    Ok(None)
}

// --- Compact active PM tasks index for `lead` ---

/// Lists open multi-child parent tasks (`>= MIN_PM_SHEPHERD_CHILDREN` live children) owned by a
/// distinct `pm-<id>` shepherd (newest updated first, bounded by `limit`), skipping entries whose
/// owner is an existing non-PM standing actor.
pub fn list_active_pm_tasks(
    store: &dyn StoreBackend,
    limit: usize,
) -> Result<Vec<ActivePmTaskIndexEntry>, String> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut goals = query_open_pm_parents_sync(store)?;
    sort_goals_newest_first(&mut goals);

    let mut out = Vec::new();
    for g in goals {
        if out.len() >= limit {
            break;
        }
        let Some(pm_id) = task_declared_pm_owner(&g) else {
            continue;
        };
        let step_count = parent_child_ids(store, &g.id)?.len();
        if step_count < MIN_PM_SHEPHERD_CHILDREN {
            continue;
        }
        let pm_node = store.node_get(&pm_id)?;
        if pm_node.as_ref().is_some_and(is_non_pm_existing_actor) {
            continue;
        }
        let pm_state = classify_pm_actor_state(pm_node.as_ref());
        let status = status_of(&g.tags, &g.body).unwrap_or_else(|| "todo".to_string());
        out.push(ActivePmTaskIndexEntry {
            goal_id: g.id.clone(),
            title: compact_single_line(&goal_title(&g), MAX_INDEX_TITLE_CHARS),
            status,
            pm_id,
            pm_state,
            origin_thread_id: task_origin_thread_id(&g),
            step_count,
        });
    }
    Ok(out)
}

/// Formats [`ActivePmTaskIndexEntry`] rows into a compact tail-appended index for `lead`.
/// Returns an empty string when `entries` is empty.
pub fn format_active_pm_tasks_index(entries: &[ActivePmTaskIndexEntry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(entries.len() + 1);
    lines.push(format!(
        "{ACTIVE_PM_TASKS_INDEX_TAG} Attach related asks to an existing task's shepherd instead of spawning a duplicate (offline/retired/missing shepherds fall back to lead until recovered):"
    ));
    for e in entries {
        let pm_bare = strip_agent_prefix(&e.pm_id);
        let thread = e.origin_thread_id.as_deref().unwrap_or("-");
        let step_word = if e.step_count == 1 { "step" } else { "steps" };
        lines.push(format!(
            "- {} ({}, {} {step_word}) | owner=@{pm_bare} [{}] | thread={thread} | {}",
            e.goal_id,
            e.status,
            e.step_count,
            e.pm_state.as_str(),
            e.title,
        ));
    }
    lines.join("\n")
}

/// Truncates and collapses whitespace to a single line for compact receipts and index entries.
pub(crate) fn compact_single_line(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = flat.chars().take(keep).collect();
    out.push('…');
    out
}

/// Returns `true` when `raw_actor` identifies the same actor as `canonical_target`.
pub(crate) fn is_same_actor(canonical_target: &str, raw_actor: &str) -> bool {
    let a = raw_actor.trim();
    if a.is_empty() || a == STORE_PRINCIPAL {
        return false;
    }
    if a == canonical_target {
        return true;
    }
    !a.contains(':') && canonical_actor_id(a).ok().as_deref() == Some(canonical_target)
}

/// Resolves the active, wakeable `pm-<id>` shepherd for a custom `StoreEvent`, treating explicit
/// live `goal`/`task` work refs as authoritative and never redirecting a `role:pm` subject's own
/// event to itself or a sibling PM.
pub(crate) async fn resolve_event_goal_shepherd(
    ev: &StoreEvent,
    ref_node_id: &str,
    sf: &StateFn,
) -> Result<Option<TaskShepherd>, String> {
    let mut keys: Vec<(&str, &str, bool)> = Vec::new();
    for key in ["goal_id", "task_id", "node_id", "scope_id", "thread_id", "message_id"] {
        if let Some(v) =
            ev.payload.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        {
            if !keys.iter().any(|(_, cur, _)| *cur == v) {
                keys.push((key, v, key != "message_id"));
            }
        }
    }
    if keys.is_empty() && !ref_node_id.is_empty() {
        keys.push(("node_id", ref_node_id, true));
    }
    let subject = ev
        .payload
        .get("principal")
        .or_else(|| ev.payload.get("actor_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(sub) = subject {
        if is_pm_shepherd_actor_state(sub, sf).await? {
            return Ok(None);
        }
    }
    let mut saw_work_node = false;
    for (key, nid, include_self) in keys {
        if saw_work_node && matches!(key, "thread_id" | "message_id") {
            return Ok(None);
        }
        if let Some(s) = resolve_active_pm_for_node_state(nid, include_self, sf).await? {
            if subject.is_some_and(|sub| is_same_actor(&s.pm_id, sub)) {
                return Ok(None);
            }
            return Ok(Some(s));
        }
        if is_live_work_node_state(nid, sf).await? {
            saw_work_node = true;
        }
    }
    if saw_work_node {
        return Ok(None);
    }
    if ev.kind == EVENT_WORKER_ERROR {
        let who = subject.unwrap_or(ev.actor.as_str());
        if let Some((s, _)) = resolve_active_pm_for_actor_state(who, sf).await? {
            return Ok(Some(s));
        }
    }
    Ok(None)
}

/// Returns `true` when `body["to"]` explicitly addresses a non-default `role:pm` shepherd or (when
/// `lead` is not being redirected) `lead`.
pub(crate) async fn body_to_targets_other_owner(
    body: &Value,
    shepherd: &TaskShepherd,
    redirect_lead_to_pm: bool,
    sf: &StateFn,
) -> Result<bool, String> {
    let Some(arr) = body.get("to").and_then(Value::as_array) else {
        return Ok(false);
    };
    for raw in arr.iter().filter_map(Value::as_str) {
        if !redirect_lead_to_pm && is_lead_target_state(raw, sf).await? {
            return Ok(true);
        }
        if !is_same_actor(&shepherd.pm_id, raw.trim().trim_start_matches('@'))
            && is_pm_shepherd_actor_state(raw, sf).await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ShepherdActorFlags {
    is_lead: bool,
    is_pm: bool,
    is_scoped_pm: bool,
}

/// Per-event memoized lookup of `lead` / `role:pm` / scoped-PM actor flags for `WakeRouter`.
#[derive(Default)]
pub(crate) struct ShepherdTargetCache {
    flags: BTreeMap<String, ShepherdActorFlags>,
}

impl ShepherdTargetCache {
    async fn classify(&mut self, raw: &str, sf: &StateFn) -> Result<ShepherdActorFlags, String> {
        if let Some(&cached) = self.flags.get(raw) {
            return Ok(cached);
        }
        let clean = raw.trim().trim_start_matches('@').trim();
        let flags = if is_lead_target_str(raw) {
            ShepherdActorFlags { is_lead: true, is_pm: false, is_scoped_pm: false }
        } else if clean.starts_with("human:")
            || clean.starts_with("role:")
            || clean.starts_with("node:")
        {
            ShepherdActorFlags::default()
        } else if let Ok(cid) = canonical_actor_id(clean) {
            match read_node(sf, &cid).await? {
                Some(n) if !n.deleted => ShepherdActorFlags {
                    is_lead: is_lead_actor_node(&n),
                    is_pm: is_pm_shepherd_actor_node(&n),
                    is_scoped_pm: is_scoped_pm_shepherd_node(&n),
                },
                _ => ShepherdActorFlags::default(),
            }
        } else {
            ShepherdActorFlags::default()
        };
        self.flags.insert(raw.to_string(), flags);
        Ok(flags)
    }

    pub(crate) async fn is_lead(&mut self, raw: &str, sf: &StateFn) -> Result<bool, String> {
        Ok(self.classify(raw, sf).await?.is_lead)
    }

    pub(crate) async fn is_pm(&mut self, raw: &str, sf: &StateFn) -> Result<bool, String> {
        if !is_pm_instance_principal(raw) {
            return Ok(false);
        }
        Ok(self.classify(raw, sf).await?.is_pm)
    }

    pub(crate) async fn is_scoped_pm(&mut self, raw: &str, sf: &StateFn) -> Result<bool, String> {
        if !is_pm_instance_principal(raw) {
            return Ok(false);
        }
        Ok(self.classify(raw, sf).await?.is_scoped_pm)
    }
}

/// Routing context for single-default-PM wake isolation in `WakeRouter`.
pub(crate) struct ShepherdRouteCtx<'a> {
    pub(crate) shepherd: &'a TaskShepherd,
    pub(crate) is_human_author: bool,
    pub(crate) from_pm: bool,
    pub(crate) actor: &'a str,
    pub(crate) targets_other_owner: bool,
}

/// Minimal view of a `WakeRouter` candidate evaluated by [`ShepherdRouteCtx::decide`].
pub(crate) struct ShepherdCandidateView<'a> {
    pub(crate) target: &'a str,
    pub(crate) is_subscription: bool,
    pub(crate) is_channel_lead: bool,
    pub(crate) is_self_target: bool,
    pub(crate) is_mention: bool,
}

/// Disposition returned by [`ShepherdRouteCtx::decide`] for one wake candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShepherdWakeAction {
    Keep,
    Drop,
    Redirect { promote_wake: bool },
}

impl ShepherdRouteCtx<'_> {
    pub(crate) async fn is_other_owner_target(
        &self,
        target: &str,
        cache: &mut ShepherdTargetCache,
        sf: &StateFn,
    ) -> Result<bool, String> {
        if is_same_actor(&self.shepherd.pm_id, target) {
            return Ok(false);
        }
        if (self.is_human_author || self.from_pm) && cache.is_lead(target, sf).await? {
            return Ok(true);
        }
        cache.is_pm(target, sf).await
    }

    pub(crate) async fn decide(
        &self,
        cand: ShepherdCandidateView<'_>,
        suppress_default_pm_sub: bool,
        cache: &mut ShepherdTargetCache,
        sf: &StateFn,
    ) -> Result<ShepherdWakeAction, String> {
        if !cache.is_lead(cand.target, sf).await? {
            if is_same_actor(&self.shepherd.pm_id, cand.target) {
                if suppress_default_pm_sub && cand.is_subscription {
                    return Ok(ShepherdWakeAction::Drop);
                }
            } else if (cand.is_subscription || cand.is_channel_lead)
                && cache.is_scoped_pm(cand.target, sf).await?
            {
                return Ok(ShepherdWakeAction::Drop);
            }
            return Ok(ShepherdWakeAction::Keep);
        }
        if self.is_human_author || self.from_pm {
            if cand.is_subscription {
                return Ok(ShepherdWakeAction::Drop);
            }
            if cand.is_channel_lead && self.is_human_author {
                return Ok(ShepherdWakeAction::Redirect { promote_wake: false });
            }
            return Ok(ShepherdWakeAction::Keep);
        }
        if cand.is_subscription {
            return Ok(if !suppress_default_pm_sub && !cand.is_self_target {
                ShepherdWakeAction::Redirect { promote_wake: false }
            } else {
                ShepherdWakeAction::Drop
            });
        }
        if cand.is_mention && cand.is_self_target {
            return Ok(ShepherdWakeAction::Drop);
        }
        Ok(ShepherdWakeAction::Redirect { promote_wake: true })
    }
}

/// Formats the scope-gate, off-topic [`PM_PEEL_OFF_MARKER`], and single-default-PM thread
/// ownership briefing appended to every dispatched `pm-task-<id>` shepherd prompt.
pub fn format_pm_scope_gate_briefing(
    scope_id: &str,
    principal: &str,
    existing_default_pm: Option<&str>,
) -> String {
    let mut out = format!(
        "Scope gate & off-topic `{PM_PEEL_OFF_MARKER}`: on every human reply, check whether it fits parent task `{scope_id}`. \
         (1) Same scope / steering: handle in place under `{scope_id}` and attach `add_origins=[\"<msg_id>\"]`. \
         (2) Clearly different topic (or mixed \"do X here, and also Y\"): keep X, immediately peel Y off back to `role:lead` via `store_reply(thread_id=\"<origin_id>\", node_id=\"<msg_id>\", to=[\"role:lead\"], body=\"...\")` (preserving the exact originating message ID in `node_id=\"<msg_id>\"` and quoting `{PM_PEEL_OFF_MARKER}` + `origin_message_id=\"<msg_id>\"` / `add_origins` on internal task-thread handoffs) so `lead` routes Y as a standalone one-shot task or a fresh `pm-task-<new>`, and post a concise one-line plain-English handoff note pointing to the spun-off work (no raw Store IDs or internal role handles in human-facing prose). \
         (3) Borderline overlap: default to peeling off when independent; ask a single one-line clarification (\"fold into this task or run separately?\") only when the boundary changes how the work is built."
    );
    let self_bare = strip_agent_prefix(principal);
    if let Some(other) = existing_default_pm
        .map(strip_agent_prefix)
        .filter(|o| !o.is_empty() && *o != self_bare)
    {
        out.push_str(&format!(
            "\nThread ownership (non-default / spun-off): `@{other}` is currently the single default PM on the originating thread until its parent task finishes or is cancelled. \
             Unmentioned replies stay with `@{other}`; do not talk over it — optionally open a dedicated root thread (linking it via `add_origins`) or reply on the originating thread only when explicitly `@{self_bare}`-mentioned or reporting completion."
        ));
    } else {
        out.push_str(
            "\nThread ownership (single default PM): at most one active `pm-task-<id>` owns default unmentioned wakes on a thread until its parent task finishes or is cancelled; explicit `@pm-task-<other>` and `@lead` mentions route strictly to the named principal.",
        );
    }
    out.push_str(&format!(
        "\nHuman decision waits: whenever asking a human a question, confirmation, or decision on the originating thread (including \"want me to...?\" or \"say the word\" prompts), ALWAYS pass `waiting_on=[\"human:<id>\"]` (typically `\"human:owner\"` or the originating human's `human:<id>`) on `store_reply` — it tags the reply and syncs `{scope_id}` as waiting on the human (and auto-clears when that human replies). Omit `waiting_on` (or pass `waiting_on=[]` for rhetorical/non-blocking notes) on routine acknowledgements, milestone updates, and completion replies."
    ));
    out
}
