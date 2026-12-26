//! Thread <-> goal/task human wait synchronization, reply auto-clear, and
//! pre-post `store_reply` decision-ask guardrail (sole owner: `plugins/swarm`).

use crate::activity::normalize_node_ref;
use crate::actors::{actor_get, canonical_actor_id, strip_agent_prefix, TAG_ACTOR};
use crate::conversation::{
    is_reply_edge_kind, is_valid_thread_parent, reply_in_store, walk_to_thread_root, ReplyReq,
    BRANCH_TAG, MAX_THREAD_ROOT_HOPS, REPLY_PARENT_BODY_KEYS,
};
use crate::edges::{
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_STEP_OF, EDGE_KIND_SUBTASK_OF, MAIN_CHANNEL, TAG_GOAL,
    TAG_TASK,
};
use crate::task_shepherd::{
    actor_bound_node_refs, task_origin_thread_id, is_shepherd_terminal_node, is_pm_instance_principal,
    is_pm_shepherd_actor_sync, node_declared_pm_owner, parent_child_ids,
    resolve_active_pm_for_node_sync,
};
use crate::store_util::{has_tag, read_edges, read_node, read_nodes, read_state_typed};
use crate::waiting::{
    authorize_waiting_mutation, collect_waiting_tags, extract_explicit_human_target_from_body,
    infer_default_human_attention, is_human_or_privileged_role_target, is_human_wait_tag,
    is_human_wait_view, is_inactive_work_node, is_multi_user_state, is_multi_user_store,
    is_wait_message_node, is_waiting_tag, list_active_waits, load_waiting_tag_sources,
    node_should_clear_waits, node_wait_requester, plan_attention_tag_ops, project_waiting_on,
    set_waiting_on_typed, wait_target_for_actor, ActiveWaitNodeKind, ActiveWaitsSnapshot,
    AttentionReason, SetWaitingOnReq, WaitEventCtx, WaitTagDelta, WaitTarget, WaitTargetKind,
    WaitTargetView, WaitingError, MULTI_USER_ADMIN_WAIT_TAG, MULTI_USER_FALLBACK_WAIT_TAG,
    MULTI_USER_FALLBACK_WAIT_TARGET, WAITING_TAG_PREFIX, WAIT_REASON_CLEARED, WAIT_REASON_CLOSED,
    WAIT_REASON_REPLIED,
};
use impromptu_core::{Event, StateFn};
use impromptu_store::backend::{opt_trimmed, StoreRead, StoreReadResult, MAX_SNAPSHOT_READS};
use impromptu_store::{
    canonical_caller_principal, is_human_principal, is_store_principal, Caller, CommitError,
    CommitOp, Edge, Node, NodeQuery, NodeTagEntry, Precondition, Store, StoreAfterCommit,
    StoreError, StoreEvent, DEFAULT_HUMAN_PRINCIPAL, STORE_PRINCIPAL,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Canonical `reason` recorded when a human wait on a reply syncs onto a linked goal/task.
pub const WAIT_REASON_THREAD_ASK: &str = "thread_ask";
/// Canonical `reason` recorded when transitioning a legacy goal to `status:waiting_on_human`
/// opens a default human wait.
pub const WAIT_REASON_GOAL_WAITING: &str = "waiting_on_human";

const SYNC_QUERY_LIMIT: usize = 500;
const MAX_REPLY_CLEAR_RETRIES: usize = 3;
const TERMINAL_WORK_EXCLUDE_TAGS: &[&str] = &[
    "status:done",
    "status:archived",
    "status:closed",
    "status:cancelled",
    "status:canceled",
    "status:shipped",
    "status:resolved",
    "status:completed",
    "status:superseded",
    "superseded",
];
const WORK_THREAD_LINK_KEYS: &[&str] = &[
    "origin_thread_id",
    "origin_message_id",
    "origin_thread",
    "origin_node",
    "source_message_id",
    "feedback_id",
    "message_id",
    "thread_id",
    "threadId",
    "activity_thread_id",
    "node_id",
];
const DECISION_ASK_PHRASES: &[&str] = &[
    "say the word",
    "give me the go-ahead",
    "give the go-ahead",
    "give me the green light",
    "give the green light",
    "please confirm",
    "please approve",
    "please decide",
    "please choose",
    "please pick",
    "please sign off",
    "please review and approve",
    "confirm if you",
    "confirm whether",
    "confirm you'd like",
    "confirm you want",
    "reply to confirm",
    "reply to approve",
    "reply with your",
    "let me know which",
    "let me know whether",
    "let me know if you want",
    "let me know if you'd like",
    "let me know if i should",
    "let me know if we should",
    "let me know how you'd like",
    "let me know how you want",
    "need your decision",
    "need your approval",
    "need your confirmation",
    "need your sign-off",
    "need your sign off",
    "need your call",
    "need your go-ahead",
    "need your input",
    "needs your decision",
    "needs your approval",
    "needs your confirmation",
    "needs your sign-off",
    "needs your sign off",
    "needs your go-ahead",
    "waiting for your approval",
    "waiting for your confirmation",
    "waiting for your decision",
    "waiting for your go-ahead",
    "waiting for your sign-off",
    "awaiting your approval",
    "awaiting your confirmation",
    "awaiting your decision",
    "awaiting your go-ahead",
    "awaiting your sign-off",
    "your call on",
];
const NEGATABLE_DECISION_PHRASES: &[&str] = &[
    "decision needed",
    "approval needed",
    "confirmation needed",
    "sign-off needed",
    "sign off needed",
];
const CODE_PLACEHOLDER: &str = " impcode ";

fn body_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn is_isolated_branch(node: &Node) -> bool {
    has_tag(&node.tags, BRANCH_TAG) && node.body["isolated"].as_bool().unwrap_or(true)
}

/// Returns `true` when `node` is a live legacy `goal` node without the canonical `task` tag.
pub fn is_pure_goal_node(node: &Node) -> bool {
    !node.deleted && has_tag(&node.tags, TAG_GOAL) && !has_tag(&node.tags, TAG_TASK)
}

/// Coarse lifecycle status for read-compatible legacy `goal` nodes (retained for wait
/// synchronization and UI projection until `task_migrate` converts them to `task` nodes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyGoalStatus {
    Active,
    WaitingOnHuman,
    Shipped,
    Archived,
}

impl LegacyGoalStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::WaitingOnHuman => "waiting_on_human",
            Self::Shipped => "shipped",
            Self::Archived => "archived",
        }
    }

    pub const fn tag(self) -> &'static str {
        match self {
            Self::Active => "status:active",
            Self::WaitingOnHuman => "status:waiting_on_human",
            Self::Shipped => "status:shipped",
            Self::Archived => "status:archived",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Shipped | Self::Archived)
    }

    /// Maps a legacy goal or canonical task status string onto [`LegacyGoalStatus`].
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" | "todo" | "in_progress" | "in_review" | "approved" | "blocked" => {
                Some(Self::Active)
            }
            "waiting_on_human" | "needs_decision" => Some(Self::WaitingOnHuman),
            "shipped" | "done" | "resolved" => Some(Self::Shipped),
            "archived" | "cancelled" | "canceled" | "closed" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// Resolves the effective [`LegacyGoalStatus`] from a legacy `goal` node's `status:*` tags
/// (falling back to `body.status`, then [`LegacyGoalStatus::Active`]).
pub fn legacy_goal_status(tags: &[String], body: &Value) -> LegacyGoalStatus {
    let mut from_tags: Option<LegacyGoalStatus> = None;
    let rank = |st: LegacyGoalStatus| match st {
        LegacyGoalStatus::Archived => 0u8,
        LegacyGoalStatus::Shipped => 1,
        LegacyGoalStatus::WaitingOnHuman => 2,
        LegacyGoalStatus::Active => 3,
    };
    for t in tags {
        if t.len() > 7 && t.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("status:")) {
            if let Some(st) = LegacyGoalStatus::parse(&t[7..]) {
                if from_tags.is_none_or(|cur| rank(st) < rank(cur)) {
                    from_tags = Some(st);
                }
            }
        }
    }
    from_tags
        .or_else(|| body.get("status").and_then(Value::as_str).and_then(LegacyGoalStatus::parse))
        .unwrap_or(LegacyGoalStatus::Active)
}

fn is_auto_goal(node: &Node) -> bool {
    node.id.starts_with("goal-auto-")
        || node.id.starts_with("goal-autoh-")
        || body_str(&node.body, "origin_task_id").is_some()
}

fn is_active_work_node(node: &Node) -> bool {
    !node.deleted
        && (has_tag(&node.tags, TAG_GOAL) || has_tag(&node.tags, TAG_TASK))
        && !node_should_clear_waits(&node.tags, &node.body)
        && !is_inactive_work_node(node)
}

fn is_actor_or_inbox(node: &Node) -> bool {
    node.id.starts_with("agent:")
        || node.id.starts_with("human:")
        || has_tag(&node.tags, TAG_ACTOR)
        || has_tag(&node.tags, "inbox")
        || has_tag(&node.tags, "digest")
}

pub(crate) fn has_human_wait_tag<'a>(tags: impl IntoIterator<Item = &'a String>) -> bool {
    tags.into_iter().any(|t| is_human_wait_tag(t))
}

fn is_generic_human_id(id: &str) -> bool {
    matches!(id, "human" | "owner" | "local" | "user" | "you")
}

fn default_human_wait_tag() -> Option<String> {
    WaitTarget::parse(DEFAULT_HUMAN_PRINCIPAL).ok().map(|t| t.to_tag())
}

fn parse_human_wait_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    let cand = if low.contains(':') {
        low
    } else {
        format!("human:{}", low.trim_start_matches('@'))
    };
    WaitTarget::parse(&cand).ok().filter(|t| t.kind() == WaitTargetKind::Human).map(|t| t.to_tag())
}

fn node_body_human_author_tag(node: &Node) -> Option<String> {
    node_body_human_author_tag_from_body(&node.body)
}

fn node_human_owner_or_author_tag(node: &Node) -> Option<String> {
    if is_human_principal(&node.owner) {
        if let Some(tag) = wait_target_for_actor(&node.owner)
            .filter(|t| t.kind() == WaitTargetKind::Human)
            .map(|t| t.to_tag())
        {
            return Some(tag);
        }
    }
    node_body_human_author_tag(node)
}

fn is_human_authored_message(node: &Node) -> bool {
    is_wait_message_node(node)
        && (is_human_principal(&node.owner) || node_body_human_author_tag(node).is_some())
}

fn accept_origin_human_tag(node: &Node, multi_user: bool) -> Option<String> {
    let default_tag = default_human_wait_tag();
    let keep = |tag: &String| !multi_user || default_tag.as_ref() != Some(tag);
    node_human_owner_or_author_tag(node)
        .filter(keep)
        .or_else(|| node_body_human_author_tag(node).filter(keep))
}

fn default_human_wait_tag_for_body(store: &Store, body: &Value) -> Option<String> {
    let multi_user = is_multi_user_store(store);
    if let Some(t) = extract_explicit_human_target_from_body(body, multi_user) {
        return Some(t.to_tag());
    }
    for key in ["origin_message_id", "origin_thread_id", "thread_id"] {
        if let Some(id) = body_str(body, key).and_then(normalize_node_ref) {
            if let Some(node) = store.node_get(&id).ok().flatten().filter(|n| !n.deleted) {
                if let Some(tag) = accept_origin_human_tag(&node, multi_user) {
                    return Some(tag);
                }
            }
        }
    }
    if multi_user {
        Some(MULTI_USER_FALLBACK_WAIT_TAG.to_string())
    } else {
        default_human_wait_tag()
    }
}

/// Builds `RemoveTags` / `AddTags` / `PatchNode` ops transitioning a pure legacy `goal` node
/// to `next` in sync with `body.status`.
pub(crate) fn goal_status_transition_ops(
    node: &Node,
    next: LegacyGoalStatus,
    actor: &str,
    now_ms: i64,
) -> Vec<CommitOp> {
    if !is_pure_goal_node(node) || legacy_goal_status(&node.tags, &node.body) == next {
        return Vec::new();
    }
    let next_tag = next.tag();
    let old_status_tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| {
            t.len() > 7
                && t.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("status:"))
                && !t.eq_ignore_ascii_case(next_tag)
        })
        .cloned()
        .collect();
    let mut ops = Vec::new();
    if !old_status_tags.is_empty() {
        ops.push(CommitOp::RemoveTags {
            id: node.id.clone(),
            tags: old_status_tags,
            actor: actor.to_string(),
        });
    }
    if !has_tag(&node.tags, next_tag) {
        ops.push(CommitOp::AddTags {
            id: node.id.clone(),
            tags: vec![next_tag.to_string()],
            actor: actor.to_string(),
        });
    }
    ops.push(CommitOp::PatchNode {
        id: node.id.clone(),
        patch: json!({ "status": next.as_str(), "updated_at_ms": now_ms }),
        actor: actor.to_string(),
    });
    ops
}

/// Returns status-sync ops when a `WaitTagDelta` flips human-wait presence on a pure `goal`.
pub(crate) fn goal_status_ops_for_wait_delta(
    node: &Node,
    current: &BTreeSet<String>,
    delta: &WaitTagDelta,
    actor: &str,
    now_ms: i64,
) -> Vec<CommitOp> {
    if !is_pure_goal_node(node) || !is_active_work_node(node) {
        return Vec::new();
    }
    let had_human = has_human_wait_tag(current.iter());
    let has_human = has_human_wait_tag(delta.remaining.iter());
    match (legacy_goal_status(&node.tags, &node.body), had_human, has_human) {
        (LegacyGoalStatus::Active, false, true) => {
            goal_status_transition_ops(node, LegacyGoalStatus::WaitingOnHuman, actor, now_ms)
        }
        (LegacyGoalStatus::WaitingOnHuman, true, false) => {
            goal_status_transition_ops(node, LegacyGoalStatus::Active, actor, now_ms)
        }
        _ => Vec::new(),
    }
}

fn effective_human_attention(node: &Node) -> AttentionReason {
    AttentionReason::from_tags(&node.tags)
        .ok()
        .flatten()
        .unwrap_or_else(|| infer_default_human_attention(node))
}

/// CAS-guarded status transition for a live legacy `goal` node, keeping `waiting:*`,
/// `attention:*`, `AwaitsEdge`, and paired `wait.opened`/`wait.resolved` events in sync.
pub fn transition_legacy_goal_status(
    store: &Store,
    caller: &Caller,
    goal_id: &str,
    next: LegacyGoalStatus,
    expected_version: Option<u64>,
) -> Result<Node, CommitError> {
    let actor = canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?;
    let goal = store
        .node_get(goal_id)
        .map_err(CommitError::Backend)?
        .filter(is_pure_goal_node)
        .ok_or_else(|| CommitError::Validation(format!("legacy goal '{goal_id}' not found")))?;
    let expected = expected_version.unwrap_or(goal.version);
    if goal.version != expected {
        return Err(CommitError::PreconditionFailed(format!(
            "goal '{goal_id}' version is {}, expected {expected}",
            goal.version
        )));
    }
    let prev = legacy_goal_status(&goal.tags, &goal.body);
    let cur_waits = collect_waiting_tags(&goal.tags);
    let (desired_waits, open_reason, resolve_reason) = if next.is_terminal() {
        (BTreeSet::new(), None, Some(WAIT_REASON_CLOSED))
    } else if next == LegacyGoalStatus::WaitingOnHuman && !has_human_wait_tag(cur_waits.iter()) {
        let mut desired = cur_waits.clone();
        if let Some(tag) = default_human_wait_tag_for_body(store, &goal.body) {
            desired.insert(tag);
        }
        (desired, Some(WAIT_REASON_GOAL_WAITING), None)
    } else if next == LegacyGoalStatus::Active
        && prev == LegacyGoalStatus::WaitingOnHuman
        && has_human_wait_tag(cur_waits.iter())
    {
        let desired = cur_waits.iter().filter(|tag| !is_human_wait_tag(tag)).cloned().collect();
        (desired, None, Some(WAIT_REASON_CLEARED))
    } else {
        (cur_waits.clone(), None, None)
    };
    let delta =
        WaitTagDelta::from_sets(&cur_waits, &desired_waits).map_err(CommitError::Validation)?;
    let tag_sources = if delta.removed.is_empty() {
        BTreeMap::new()
    } else {
        load_waiting_tag_sources(store, &goal.id)
    };
    if !delta.is_empty() && !next.is_terminal() {
        authorize_waiting_mutation(store, &actor, &goal, &delta, &tag_sources)
            .map_err(CommitError::PermissionDenied)?;
    }
    let remaining_has_human = has_human_wait_tag(delta.remaining.iter());
    let attn_ops =
        plan_attention_tag_ops(&goal, &actor, None, remaining_has_human, delta.remaining.is_empty());
    let status_ops = goal_status_transition_ops(&goal, next, &actor, store.now_ms());
    if delta.is_empty() && attn_ops.is_empty() && status_ops.is_empty() {
        return Ok(goal);
    }
    let mut ops = delta.tag_ops(&goal.id, &actor);
    ops.extend(attn_ops);
    ops.extend(status_ops);
    if !delta.is_empty() {
        let fallback = work_fallback_requester(&goal);
        let event_attn = remaining_has_human.then(|| effective_human_attention(&goal));
        ops.extend(delta.event_ops_with_attention(
            &WaitEventCtx {
                node_id: &goal.id,
                actor: &actor,
                resolved_by: None,
                open_reason,
                resolve_reason,
                tag_sources: Some(&tag_sources),
                fallback_requester: fallback.as_deref().or(Some(&actor)),
                wake_via_lifecycle: false,
            },
            event_attn,
        ));
    }
    store.commit_as(
        &Caller::new(&actor),
        &[Precondition::NodeVersion { id: goal.id.clone(), expected }],
        &ops,
    )?;
    store
        .node_get(goal_id)
        .map_err(CommitError::Backend)?
        .ok_or_else(|| CommitError::Backend(format!("legacy goal '{goal_id}' missing after commit")))
}

const PROJECTED_LEGACY_GOAL_KEY: &str = "_projected_legacy_goal";
const PROJECTED_UNTAGGED_WAIT_KEY: &str = "_projected_untagged_waiting_goal";
const TAG_TASK_CONTAINER: &str = "task:container";
const MAX_WAIT_ASK_CHARS: usize = 180;

fn commit_err_to_waiting(err: CommitError) -> WaitingError {
    match err {
        CommitError::PreconditionFailed(m) | CommitError::IdempotencyConflict(m) => {
            WaitingError::Conflict(m)
        }
        CommitError::PermissionDenied(m) => WaitingError::Forbidden(m),
        CommitError::Vetoed { .. } => WaitingError::Forbidden(err.to_string()),
        CommitError::Validation(m) => WaitingError::Invalid(m),
        CommitError::DepthExceeded { .. } | CommitError::Backend(_) => {
            WaitingError::Internal(err.to_string())
        }
    }
}

fn store_err_to_waiting(err: StoreError) -> WaitingError {
    match err {
        StoreError::NotFound(m) => WaitingError::NotFound(m),
        StoreError::BadRequest(m) => WaitingError::Invalid(m),
        StoreError::Internal(m) => WaitingError::Internal(m),
    }
}

fn is_projected_legacy_goal(node: &Node) -> bool {
    has_tag(&node.tags, TAG_GOAL)
        && node.body.get(PROJECTED_LEGACY_GOAL_KEY).and_then(Value::as_bool) == Some(true)
}

/// Returns `true` when `node` is an in-memory projected legacy `goal` carrying
/// `status:waiting_on_human` with no explicit `waiting:human:*` tags.
pub fn is_projected_untagged_waiting_goal(node: &Node) -> bool {
    is_projected_legacy_goal(node)
        && node.body.get(PROJECTED_UNTAGGED_WAIT_KEY).and_then(Value::as_bool) == Some(true)
}

/// Returns the fallback `node:<id>` origin handle for a projected legacy `goal` lacking a
/// `derived_from` edge (returns `None` for canonical `task` nodes).
pub fn projected_legacy_goal_origin(node: &Node) -> Option<String> {
    if !is_projected_legacy_goal(node) {
        return None;
    }
    ["origin_message_id", "origin_thread_id"]
        .into_iter()
        .find_map(|k| body_str(&node.body, k).and_then(normalize_node_ref))
        .map(|id| format!("node:{id}"))
}

/// Projects a live legacy `goal` node into a read-only, in-memory `task`-shaped [`Node`] clone
/// (never persisted) so unified Tasks list/summary/detail projections handle it uniformly.
pub fn project_legacy_goal_as_task_node(store: &Store, goal: &Node) -> Node {
    let has_children = parent_child_ids(store, &goal.id).is_ok_and(|ids| !ids.is_empty());
    let has_human = has_human_wait_tag(goal.tags.iter());
    let has_human_target = project_waiting_on(&goal.tags).iter().any(is_human_wait_view);
    let status = legacy_goal_status(&goal.tags, &goal.body);
    let mapped = match status {
        LegacyGoalStatus::Shipped => "done",
        LegacyGoalStatus::Archived => "archived",
        LegacyGoalStatus::WaitingOnHuman => "needs_decision",
        LegacyGoalStatus::Active if has_human => "needs_decision",
        LegacyGoalStatus::Active => "in_progress",
    };
    let mut out = goal.clone();
    out.tags
        .retain(|t| !(t.len() > 7 && t.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("status:"))));
    if !has_tag(&out.tags, TAG_TASK) {
        out.tags.push(TAG_TASK.to_string());
    }
    out.tags.push(format!("status:{mapped}"));
    if has_children && !has_tag(&out.tags, TAG_TASK_CONTAINER) {
        out.tags.push(TAG_TASK_CONTAINER.to_string());
    }
    if !out.body.is_object() {
        out.body = json!({});
    }
    if let Some(obj) = out.body.as_object_mut() {
        obj.insert("status".into(), json!(mapped));
        obj.insert(PROJECTED_LEGACY_GOAL_KEY.into(), json!(true));
        if status == LegacyGoalStatus::WaitingOnHuman && !has_human_target {
            obj.insert(PROJECTED_UNTAGGED_WAIT_KEY.into(), json!(true));
        } else {
            obj.remove(PROJECTED_UNTAGGED_WAIT_KEY);
        }
    }
    out
}

fn is_goal_waiting_for_viewer(
    node: &Node,
    waits: &[WaitTargetView],
    matches_viewer: &impl Fn(&WaitTargetView) -> bool,
    multi_user: bool,
) -> bool {
    if !is_pure_goal_node(node)
        || is_shepherd_terminal_node(node)
        || node_should_clear_waits(&node.tags, &node.body)
    {
        return false;
    }
    if waits.iter().any(is_human_wait_view) {
        waits.iter().any(matches_viewer)
    } else if legacy_goal_status(&node.tags, &node.body) == LegacyGoalStatus::WaitingOnHuman {
        !multi_user
            || WaitTarget::parse(MULTI_USER_FALLBACK_WAIT_TARGET)
                .ok()
                .is_some_and(|t| matches_viewer(&WaitTargetView::from(t)))
    } else {
        false
    }
}

/// Loads live legacy `goal` nodes awaiting the viewer (including untagged
/// `status:waiting_on_human` goals), projected as read-only in-memory `task`-shaped [`Node`]s.
pub fn load_waiting_legacy_goals_as_tasks(
    store: &Store,
    active_waits: &ActiveWaitsSnapshot,
    include_superseded: bool,
    matches_viewer: impl Fn(&WaitTargetView) -> bool,
) -> Result<Vec<Node>, String> {
    let mut waits_by_id = BTreeMap::new();
    let mut goal_ids = Vec::new();
    for item in &active_waits.items {
        if item.kind == ActiveWaitNodeKind::Goal {
            if item.waiting_on.iter().any(&matches_viewer) {
                goal_ids.push(item.node_id.clone());
            }
            waits_by_id.insert(item.node_id.clone(), item.waiting_on.clone());
        }
    }
    let mut goals: BTreeMap<String, Node> = BTreeMap::new();
    for chunk in goal_ids.chunks(MAX_SNAPSHOT_READS) {
        let reads = chunk.iter().map(|id| StoreRead::Node { id: id.clone() }).collect();
        if let StoreReadResult::Snapshot(res) = store.read(StoreRead::Snapshot { reads })? {
            for item in res.results {
                if let StoreReadResult::Node(Some(node)) = item {
                    goals.insert(node.id.clone(), node);
                }
            }
        }
    }
    for node in store.node_query(NodeQuery {
        tags: vec![TAG_GOAL.into(), LegacyGoalStatus::WaitingOnHuman.tag().into()],
        limit: Some(SYNC_QUERY_LIMIT),
        ..Default::default()
    })? {
        goals.entry(node.id.clone()).or_insert(node);
    }
    let multi_user = !goals.is_empty() && is_multi_user_store(store);
    Ok(goals
        .into_values()
        .filter(|n| {
            if !include_superseded && has_tag(&n.tags, "superseded") {
                return false;
            }
            let waits =
                waits_by_id.get(&n.id).cloned().unwrap_or_else(|| project_waiting_on(&n.tags));
            is_goal_waiting_for_viewer(n, &waits, &matches_viewer, multi_user)
        })
        .map(|g| project_legacy_goal_as_task_node(store, &g))
        .collect())
}

/// Inputs for [`patch_legacy_goal`] (status, reply/comment, snooze, and `waiting_on` updates on
/// a read-compatible legacy `goal` node; metadata edits are rejected before any mutation).
pub struct LegacyGoalPatch<'a> {
    pub expected_version: Option<u64>,
    pub has_unsupported_fields: bool,
    pub status: Option<LegacyGoalStatus>,
    pub reply: Option<&'a str>,
    pub source_view: Option<&'a str>,
    pub comment: Option<&'a str>,
    pub deferred_until_ms: Option<i64>,
    pub wait_req: Option<SetWaitingOnReq>,
    pub extra_human_handles: &'a [&'a str],
}

/// Applies a CAS-guarded status/reply/comment/snooze/`waiting_on` update to a live legacy `goal`
/// node, rejecting unsupported task metadata edits before posting any reply. Returns the
/// projected in-memory `task`-shaped [`Node`] and any posted reply message ID.
pub fn patch_legacy_goal(
    store: &Store,
    caller: &Caller,
    mut goal: Node,
    patch: LegacyGoalPatch<'_>,
) -> Result<(Node, Option<String>), WaitingError> {
    if let Some(exp) = patch.expected_version {
        if goal.version != exp {
            return Err(WaitingError::Conflict(format!(
                "PreconditionFailed: goal '{}' version is {}, expected {exp}",
                goal.id, goal.version
            )));
        }
    }
    if patch.has_unsupported_fields {
        return Err(WaitingError::Invalid(format!(
            "legacy goal '{}' only supports status, reply/comment, deferred_until_ms, and waiting_on updates; run task_migrate before editing task fields",
            goal.id
        )));
    }
    let reload = |id: &str| -> Result<Node, WaitingError> {
        store
            .node_get(id)
            .map_err(WaitingError::Internal)?
            .filter(|n| !n.deleted)
            .ok_or_else(|| WaitingError::NotFound(format!("goal '{id}' not found")))
    };
    let reply_body = patch
        .reply
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| patch.comment.map(str::trim).filter(|s| !s.is_empty()));
    let source_view = patch
        .source_view
        .map(crate::conversation::validate_source_view)
        .transpose()
        .map_err(WaitingError::Invalid)?
        .map(str::to_string);
    if source_view.is_some() && reply_body.is_none() {
        return Err(WaitingError::Invalid("source_view requires a non-empty reply".into()));
    }
    let mut posted_human_reply = false;
    let mut reply_id = None;
    if let Some(text) = reply_body {
        let thread_id = task_origin_thread_id(&goal)
            .filter(|tid| store.node_get(tid).ok().flatten().is_some_and(|n| !n.deleted));
        let out = reply_in_store(
            store,
            caller,
            ReplyReq {
                body: text.to_string(),
                thread_id,
                node_id: Some(goal.id.clone()),
                source_view,
                ..Default::default()
            },
        )
        .map_err(store_err_to_waiting)?;
        if caller.is_human() && !patch.extra_human_handles.is_empty() {
            if let Err(e) = resolve_human_reply_waits_in_store(
                store,
                caller,
                &out.message,
                patch.extra_human_handles,
            ) {
                eprintln!("[swarm] resolve_human_reply_waits (patch_legacy_goal): {e}");
            }
        }
        posted_human_reply = caller.is_human();
        reply_id = Some(out.message.id);
        goal = reload(&goal.id)?;
    }
    let apply_status = match patch.status {
        Some(LegacyGoalStatus::Active)
            if posted_human_reply && has_human_wait_tag(goal.tags.iter()) =>
        {
            None
        }
        other => other,
    };
    if let Some(next) = apply_status {
        goal = transition_legacy_goal_status(store, caller, &goal.id, next, Some(goal.version))
            .map_err(commit_err_to_waiting)?;
    }
    if let Some(until_ms) = patch.deferred_until_ms {
        let actor = canonical_caller_principal(&caller.principal).map_err(WaitingError::Invalid)?;
        let body_patch = if until_ms <= 0 {
            json!({ "deferred_until_ms": null, "deferred_at_ms": null })
        } else {
            json!({ "deferred_until_ms": until_ms, "deferred_at_ms": store.now_ms() })
        };
        store
            .commit_as(
                &Caller::new(&actor),
                &[Precondition::NodeVersion { id: goal.id.clone(), expected: goal.version }],
                &[CommitOp::PatchNode { id: goal.id.clone(), patch: body_patch, actor }],
            )
            .map_err(commit_err_to_waiting)?;
        goal = reload(&goal.id)?;
    }
    if let Some(wr) = patch.wait_req {
        set_waiting_on_typed(store, caller, wr)?;
        goal = reload(&goal.id)?;
    }
    Ok((project_legacy_goal_as_task_node(store, &goal), reply_id))
}

/// Evaluates a typed `waiting` query filter (`me`, `human`, `@<agent>`, or canonical
/// `WaitTarget`, with optional `waiting:` prefix) against projected [`WaitTargetView`]s.
pub fn matches_wait_filter(
    raw: &str,
    waits: &[WaitTargetView],
    matches_viewer: impl Fn(&WaitTargetView) -> bool,
) -> Result<bool, String> {
    let trimmed = raw.trim();
    let bare = trimmed.strip_prefix(WAITING_TAG_PREFIX).unwrap_or(trimmed).trim();
    if bare.eq_ignore_ascii_case("me") || bare.eq_ignore_ascii_case("human") {
        return Ok(waits.iter().any(matches_viewer));
    }
    let normalized = if let Some(agent) = bare.strip_prefix('@') {
        format!("agent:{}", agent.trim().to_ascii_lowercase())
    } else {
        bare.to_ascii_lowercase()
    };
    let target =
        WaitTarget::parse(&normalized).map_err(|e| format!("invalid wait filter '{raw}': {e}"))?;
    Ok(waits.iter().any(|w| w.wait_target == target))
}

/// Parses a `PATCH` `waiting_on` field (either a replacement array of target strings or a
/// [`SetWaitingOnReq`] update object) scoped to `node_id`.
pub fn parse_patch_wait_req(node_id: &str, raw: Value) -> Result<SetWaitingOnReq, WaitingError> {
    match raw {
        Value::Array(items) => {
            let mut set = Vec::with_capacity(items.len());
            for it in items {
                let s = it.as_str().ok_or_else(|| {
                    WaitingError::Invalid("waiting_on entries must be strings".into())
                })?;
                set.push(s.to_string());
            }
            Ok(SetWaitingOnReq {
                node_id: node_id.to_string(),
                set: Some(set),
                ..Default::default()
            })
        }
        Value::Object(_) => SetWaitingOnReq::from_node_json(node_id, raw),
        _ => Err(WaitingError::Invalid(
            "waiting_on must be an array of targets or an update object".into(),
        )),
    }
}

/// Viewer-waiting message snippets indexed by directly linked work ID and by `thread_id`.
#[derive(Debug, Default)]
pub struct WaitingMessageAsks {
    pub by_task: HashMap<String, (Option<i64>, String)>,
    by_thread: HashMap<String, (Option<i64>, String)>,
}

impl WaitingMessageAsks {
    /// Collects single-line ask snippets for `msg_wait_ids` awaiting the viewer.
    pub fn collect(
        msg_wait_ids: &[String],
        aux_nodes: &BTreeMap<String, Node>,
        waits_by_node: &HashMap<String, Vec<WaitTargetView>>,
        derived_from: &BTreeMap<String, BTreeSet<String>>,
        non_terminal_ids: &BTreeSet<String>,
        matches_viewer: impl Fn(&WaitTargetView) -> bool,
    ) -> Self {
        let mut out = Self::default();
        if msg_wait_ids.is_empty() {
            return out;
        }
        let mut tasks_by_origin: HashMap<String, Vec<String>> = HashMap::new();
        for (tid, origs) in derived_from {
            if !non_terminal_ids.contains(tid) {
                continue;
            }
            for h in origs {
                let oid = normalize_node_ref(h).unwrap_or_else(|| h.trim().to_string());
                tasks_by_origin.entry(oid).or_default().push(tid.clone());
            }
        }
        for mid in msg_wait_ids {
            let Some(mn) = aux_nodes.get(mid).filter(|n| !n.deleted) else { continue };
            let since = waits_by_node
                .get(mid)
                .and_then(|ws| {
                    ws.iter().filter(|w| matches_viewer(w)).filter_map(|w| w.since_ms).min()
                })
                .or(Some(mn.updated_at));
            let text = body_str(&mn.body, "body")
                .or_else(|| body_str(&mn.body, "text"))
                .map(|raw| {
                    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                    let mut chars = flat.chars();
                    let mut s: String = chars.by_ref().take(MAX_WAIT_ASK_CHARS).collect();
                    if chars.next().is_some() {
                        s.push('…');
                    }
                    s
                })
                .unwrap_or_else(|| "Question awaiting your reply".to_string());
            if let Some(nid) = body_str(&mn.body, "node_id") {
                if non_terminal_ids.contains(nid) {
                    out.by_task.entry(nid.to_string()).or_insert_with(|| (since, text.clone()));
                }
            }
            if let Some(ts) = tasks_by_origin.get(mid) {
                for tid in ts {
                    out.by_task.entry(tid.clone()).or_insert_with(|| (since, text.clone()));
                }
            }
            if !is_isolated_branch(mn) {
                if let Some(th) = body_str(&mn.body, "thread_id").and_then(normalize_node_ref) {
                    match out.by_thread.entry(th) {
                        std::collections::hash_map::Entry::Occupied(mut e) => {
                            if since > e.get().0 {
                                e.insert((since, text));
                            }
                        }
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert((since, text));
                        }
                    }
                }
            }
        }
        out
    }

    /// Returns the newest waiting-message snippet on `node`'s linked thread (used strictly to
    /// label a work node that already carries a viewer wait, never to mark sibling work waiting).
    pub fn thread_question_for(&self, node: &Node) -> Option<String> {
        ["origin_thread_id", "discussion_thread_id", "thread_id"]
            .into_iter()
            .find_map(|k| {
                body_str(&node.body, k)
                    .and_then(normalize_node_ref)
                    .and_then(|tid| self.by_thread.get(&tid))
            })
            .map(|(_, text)| text.clone())
    }
}

fn work_body_link_ids(node: &Node) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut push = |raw: &str| {
        if let Some(id) = normalize_node_ref(raw) {
            if id != node.id {
                out.insert(id);
            }
        }
    };
    for key in WORK_THREAD_LINK_KEYS {
        if let Some(raw) = body_str(&node.body, key) {
            push(raw);
        }
    }
    for key in ["origin_message_ids", "origins"] {
        if let Some(arr) = node.body.get(key).and_then(Value::as_array) {
            for raw in arr.iter().filter_map(Value::as_str) {
                push(raw);
            }
        }
    }
    out
}

fn add_work_edge_link_ids(node_id: &str, edges: &[Edge], out: &mut BTreeSet<String>) {
    for e in edges {
        if matches!(e.kind.trim(), EDGE_KIND_DERIVED_FROM | "origin") && e.dst.starts_with("node:")
        {
            if let Some(id) = normalize_node_ref(&e.dst) {
                if id != node_id {
                    out.insert(id);
                }
            }
        }
    }
}

fn work_directly_matches_msg(node: &Node, edges: &[Edge], msg_id: &str) -> bool {
    if body_str(&node.body, "origin_message_id")
        .and_then(normalize_node_ref)
        .as_deref()
        == Some(msg_id)
    {
        return true;
    }
    edges.iter().any(|e| {
        e.kind.trim() == EDGE_KIND_DERIVED_FROM
            && normalize_node_ref(&e.dst).as_deref() == Some(msg_id)
    })
}

fn work_owns_activity_thread(node: &Node, root_id: &str) -> bool {
    ["thread_id", "threadId", "activity_thread_id"].into_iter().any(|k| {
        body_str(&node.body, k).and_then(normalize_node_ref).as_deref() == Some(root_id)
    })
}

fn work_links_to_root_sync(
    store: &Store,
    node: &Node,
    root_id: &str,
    anchors: &BTreeSet<String>,
) -> bool {
    let mut links = work_body_link_ids(node);
    if links.contains(root_id) || links.iter().any(|id| anchors.contains(id)) {
        return true;
    }
    if let Ok(edges) = store.edge_list(Some(&node.id), None) {
        add_work_edge_link_ids(&node.id, &edges, &mut links);
    }
    if links.contains(root_id) || links.iter().any(|id| anchors.contains(id)) {
        return true;
    }
    for lid in links {
        if let Some(ln) = store.node_get(&lid).ok().flatten().filter(is_valid_thread_parent) {
            if walk_to_thread_root(store, ln).is_some_and(|r| r.id == root_id) {
                return true;
            }
        }
    }
    false
}

fn actor_matches_work_node(node: &Node, actor: &str, bound: &BTreeSet<String>) -> bool {
    if bound.contains(&node.id) {
        return true;
    }
    let bare = strip_agent_prefix(actor);
    if node_declared_pm_owner(node).as_deref() == Some(actor) {
        return true;
    }
    for key in ["owner", "dispatched_worker"] {
        if let Some(raw) = body_str(&node.body, key) {
            if raw.eq_ignore_ascii_case(actor)
                || strip_agent_prefix(raw).eq_ignore_ascii_case(bare)
            {
                return true;
            }
        }
    }
    false
}

fn resolve_reply_sync_work_nodes(
    store: &Store,
    actor: &str,
    target_node: Option<&Node>,
    thread_node: Option<&Node>,
    isolated_branch: bool,
) -> Result<Vec<Node>, String> {
    if isolated_branch {
        return Ok(Vec::new());
    }
    if let Some(tn) = target_node {
        if is_active_work_node(tn) {
            return Ok(vec![tn.clone()]);
        }
    }
    let Some(root) = thread_node
        .filter(|n| is_valid_thread_parent(n))
        .and_then(|n| walk_to_thread_root(store, n.clone()))
    else {
        return Ok(Vec::new());
    };
    if is_isolated_branch(&root) {
        return Ok(Vec::new());
    }
    let mut anchors = BTreeSet::from([root.id.clone()]);
    if let Some(tn) = thread_node {
        anchors.insert(tn.id.clone());
    }
    if let Some(tn) = target_node.filter(|n| is_wait_message_node(n)) {
        anchors.insert(tn.id.clone());
    }

    let bound: BTreeSet<String> = actor_get(store, actor)
        .ok()
        .flatten()
        .map(|a| actor_bound_node_refs(&a).into_iter().collect())
        .unwrap_or_default();
    let canon_actor = canonical_actor_id(actor).unwrap_or_else(|_| actor.to_string());
    let is_pm = is_pm_instance_principal(&canon_actor) || is_pm_shepherd_actor_sync(store, &canon_actor);

    let exclude_tags: Vec<String> =
        TERMINAL_WORK_EXCLUDE_TAGS.iter().map(|s| (*s).to_string()).collect();
    let mut candidates: BTreeMap<String, Node> = BTreeMap::new();
    for bid in &bound {
        if let Some(n) = store.node_get(bid)?.filter(is_active_work_node) {
            if work_links_to_root_sync(store, &n, &root.id, &anchors) {
                candidates.insert(n.id.clone(), n);
            }
        }
    }
    for aid in &anchors {
        let dst = format!("node:{aid}");
        for e in store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_DERIVED_FROM))? {
            if !candidates.contains_key(&e.src) {
                if let Some(n) = store.node_get(&e.src)?.filter(is_active_work_node) {
                    candidates.insert(n.id.clone(), n);
                }
            }
        }
    }
    for tag in [TAG_GOAL, TAG_TASK] {
        let rows = store.node_query(NodeQuery {
            tags: vec![tag.into()],
            exclude_tags: exclude_tags.clone(),
            limit: Some(SYNC_QUERY_LIMIT),
            ..Default::default()
        })?;
        for n in rows {
            if candidates.contains_key(&n.id) || !is_active_work_node(&n) {
                continue;
            }
            let links = work_body_link_ids(&n);
            if links.contains(&root.id) || links.iter().any(|id| anchors.contains(id)) {
                candidates.insert(n.id.clone(), n);
            }
        }
    }
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    // A scoped PM shepherd syncs strictly to its own shepherded goal/task on this thread,
    // never to a peeled-off sibling task or a spun-off PM's goal sharing `origin_thread_id`.
    if is_pm {
        let owned: Vec<Node> = candidates
            .values()
            .filter(|n| {
                node_declared_pm_owner(n).as_deref() == Some(canon_actor.as_str())
                    || bound.contains(&n.id)
            })
            .cloned()
            .collect();
        let owned_goals: Vec<Node> =
            owned.iter().filter(|n| is_pure_goal_node(n)).cloned().collect();
        if !owned_goals.is_empty() {
            return Ok(owned_goals);
        }
        return Ok(owned);
    }

    let mut pool: Vec<Node> = candidates.into_values().collect();
    if let Some(sub_msg) = target_node.filter(|n| is_wait_message_node(n) && n.id != root.id) {
        let narrowed: Vec<Node> = pool
            .iter()
            .filter(|n| {
                let edges = store
                    .edge_list_kind(Some(&n.id), None, Some(EDGE_KIND_DERIVED_FROM))
                    .unwrap_or_default();
                work_directly_matches_msg(n, &edges, &sub_msg.id)
            })
            .cloned()
            .collect();
        if !narrowed.is_empty() {
            pool = narrowed;
        }
    }
    let activity_owners: Vec<Node> =
        pool.iter().filter(|n| work_owns_activity_thread(n, &root.id)).cloned().collect();
    if !activity_owners.is_empty() {
        pool = activity_owners;
    }

    let manual_goals: Vec<Node> =
        pool.iter().filter(|n| is_pure_goal_node(n) && !is_auto_goal(n)).cloned().collect();
    if manual_goals.len() == 1 {
        return Ok(manual_goals);
    }
    if manual_goals.len() > 1 {
        if let Some(shep) = resolve_active_pm_for_node_sync(store, &root.id, true).ok().flatten() {
            if let Some(g) = manual_goals.into_iter().find(|n| n.id == shep.goal_id) {
                return Ok(vec![g]);
            }
        }
        return Ok(Vec::new());
    }

    let tasks: Vec<Node> = pool.iter().filter(|n| has_tag(&n.tags, TAG_TASK)).cloned().collect();
    if !tasks.is_empty() {
        let task_ids: BTreeSet<String> = tasks.iter().map(|t| t.id.clone()).collect();
        let top_tasks: Vec<Node> = tasks
            .into_iter()
            .filter(|t| {
                let edges = store.edge_list(Some(&t.id), None).unwrap_or_default();
                !edges.iter().any(|e| {
                    matches!(e.kind.trim(), EDGE_KIND_SUBTASK_OF | EDGE_KIND_STEP_OF)
                        && normalize_node_ref(&e.dst).is_some_and(|pid| task_ids.contains(&pid))
                })
            })
            .collect();
        if top_tasks.len() == 1 {
            return Ok(top_tasks);
        }
        let mine: Vec<Node> = top_tasks
            .into_iter()
            .filter(|t| actor_matches_work_node(t, &canon_actor, &bound))
            .collect();
        if mine.len() == 1 {
            return Ok(mine);
        }
        return Ok(Vec::new());
    }

    let auto_goals: Vec<Node> = pool.into_iter().filter(is_pure_goal_node).collect();
    if auto_goals.len() == 1 {
        return Ok(auto_goals);
    }
    Ok(Vec::new())
}

/// Inputs for [`append_reply_work_wait_sync_ops`].
pub(crate) struct ReplyWorkWaitSyncSpec<'a> {
    pub actor: &'a str,
    pub desired_waits: &'a BTreeSet<String>,
    pub target_node: Option<&'a Node>,
    pub thread_node: Option<&'a Node>,
    pub isolated_branch: bool,
    pub now_ms: i64,
}

/// Appends CAS preconditions and ops syncing newly opened `waiting:human:*` tags from an agent
/// reply onto its linked active `goal`/`task` (with `wake_via_lifecycle: true` to avoid
/// double-waking the human alongside the reply message's own `wait.opened`).
pub(crate) fn append_reply_work_wait_sync_ops(
    store: &Store,
    spec: &ReplyWorkWaitSyncSpec<'_>,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<(), String> {
    let actor = spec.actor;
    if is_human_principal(actor) || is_store_principal(actor) || spec.isolated_branch {
        return Ok(());
    }
    let human_waits: BTreeSet<String> = spec
        .desired_waits
        .iter()
        .filter(|t| WaitTarget::from_tag(t).is_ok_and(|wt| is_human_or_privileged_role_target(&wt)))
        .cloned()
        .collect();
    if human_waits.is_empty() {
        return Ok(());
    }
    let empty_sources = BTreeMap::new();
    for work in resolve_reply_sync_work_nodes(
        store,
        actor,
        spec.target_node,
        spec.thread_node,
        spec.isolated_branch,
    )? {
        let cur = collect_waiting_tags(&work.tags);
        let mut next = cur.clone();
        next.extend(human_waits.iter().cloned());
        let delta = WaitTagDelta::from_sets(&cur, &next)?;
        let status_ops = if is_pure_goal_node(&work)
            && legacy_goal_status(&work.tags, &work.body) == LegacyGoalStatus::Active
        {
            goal_status_transition_ops(&work, LegacyGoalStatus::WaitingOnHuman, actor, spec.now_ms)
        } else {
            Vec::new()
        };
        let attn_ops = plan_attention_tag_ops(&work, actor, None, true, false);
        if delta.is_empty() && status_ops.is_empty() && attn_ops.is_empty() {
            continue;
        }
        if authorize_waiting_mutation(store, actor, &work, &delta, &empty_sources).is_err() {
            continue;
        }
        pre.push(Precondition::NodeVersion { id: work.id.clone(), expected: work.version });
        ops.extend(delta.tag_ops(&work.id, actor));
        ops.extend(attn_ops);
        ops.extend(status_ops);
        if !delta.is_empty() {
            let attn = effective_human_attention(&work);
            ops.extend(delta.event_ops_with_attention(
                &WaitEventCtx {
                    node_id: &work.id,
                    actor,
                    resolved_by: None,
                    open_reason: Some(WAIT_REASON_THREAD_ASK),
                    resolve_reason: None,
                    tag_sources: None,
                    fallback_requester: Some(actor),
                    wake_via_lifecycle: true,
                },
                Some(attn),
            ));
        }
    }
    Ok(())
}

fn reply_parent_refs(
    msg_id: &str,
    body: &Value,
    edges: &[Edge],
) -> (Vec<String>, Option<String>) {
    let mut parents = Vec::new();
    let mut push = |raw: &str| {
        if let Some(id) = normalize_node_ref(raw) {
            if id != msg_id && !parents.contains(&id) {
                parents.push(id);
            }
        }
    };
    for key in REPLY_PARENT_BODY_KEYS {
        if let Some(raw) = body_str(body, key) {
            push(raw);
        }
    }
    for e in edges {
        if is_reply_edge_kind(&e.kind) && e.dst.starts_with("node:") {
            push(&e.dst);
        }
    }
    let explicit_node = ["node_id", "nodeId"]
        .into_iter()
        .find_map(|k| body_str(body, k).and_then(normalize_node_ref))
        .filter(|id| id != msg_id);
    if let Some(ref nid) = explicit_node {
        push(nid);
    }
    (parents, explicit_node)
}

#[derive(Clone, Copy, Default)]
struct HumanClearRoles {
    owner: bool,
    admin: bool,
}

impl HumanClearRoles {
    fn from_tags(tags: &[String]) -> Self {
        Self { owner: has_tag(tags, "role:owner"), admin: has_tag(tags, "role:admin") }
    }
}

fn compute_human_clear_tags(
    actor: &str,
    msg_body: &Value,
    msg_own_waits: &BTreeSet<String>,
    extra_human_handles: &[&str],
    thread_root: Option<&Node>,
    actor_roles: HumanClearRoles,
    multi_user: bool,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if !is_human_principal(actor) {
        return out;
    }
    let Some(actor_target) =
        wait_target_for_actor(actor).filter(|t| t.kind() == WaitTargetKind::Human)
    else {
        return out;
    };
    let actor_tag = actor_target.to_tag();
    out.insert(actor_tag.clone());
    if !multi_user && is_generic_human_id(actor_target.id()) {
        if let Some(def) = default_human_wait_tag() {
            out.insert(def);
        }
        let mut added_extra = false;
        for raw in extra_human_handles {
            if let Some(tag) = parse_human_wait_tag(raw) {
                if WaitTarget::from_tag(&tag).is_ok_and(|t| !is_generic_human_id(t.id())) {
                    out.insert(tag);
                    added_extra = true;
                }
            }
        }
        if !added_extra {
            if let Some(author_tag) = node_body_human_author_tag_from_body(msg_body) {
                out.insert(author_tag);
            }
        }
    } else if !multi_user {
        // Concrete human principal (`human:alice`): never trust `body.author` or extra handles
        // so `human:bob` cannot clear `human:alice`. Also clear generic `waiting:human:owner`
        // only when this caller holds `role:owner` or matches the concrete `body.author` of a
        // `human:owner`-owned thread root.
        let root_matches_owner = thread_root.is_some_and(|root| {
            root.owner.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                && node_body_human_author_tag(root).as_ref() == Some(&actor_tag)
        });
        if actor_roles.owner || root_matches_owner {
            if let Some(def) = default_human_wait_tag() {
                out.insert(def);
            }
        }
    } else {
        if actor_roles.owner {
            out.insert(MULTI_USER_FALLBACK_WAIT_TAG.to_string());
        }
        if actor_roles.admin {
            out.insert(MULTI_USER_ADMIN_WAIT_TAG.to_string());
        }
    }
    for own in msg_own_waits {
        out.remove(own);
    }
    out
}

fn node_body_human_author_tag_from_body(body: &Value) -> Option<String> {
    let raw = body_str(body, "author")?;
    let low = raw.to_ascii_lowercase();
    low.starts_with("human:").then(|| parse_human_wait_tag(&low)).flatten()
}

fn work_fallback_requester(node: &Node) -> Option<String> {
    node_declared_pm_owner(node)
        .or_else(|| {
            body_str(&node.body, "owner")
                .filter(|s| !is_store_principal(s))
                .map(str::to_string)
        })
        .or_else(|| node_wait_requester(node))
}

struct ClearEmitCtx<'a> {
    commit_actor: &'a str,
    resolved_by: Option<&'a str>,
    now_ms: i64,
    clear_tags: &'a BTreeSet<String>,
    woken: &'a mut BTreeSet<(String, String)>,
}

fn append_clear_ops_for_node(
    cand: &Node,
    tag_sources: &BTreeMap<String, String>,
    allow_untagged_goal_resume: bool,
    ctx: &mut ClearEmitCtx<'_>,
    pre: &mut Vec<Precondition>,
    ops: &mut Vec<CommitOp>,
) -> Result<bool, String> {
    let cur = collect_waiting_tags(&cand.tags);
    let mut next = cur.clone();
    for tag in ctx.clear_tags {
        next.remove(tag);
    }
    let delta = WaitTagDelta::from_sets(&cur, &next)?;
    let status_ops = if is_pure_goal_node(cand)
        && legacy_goal_status(&cand.tags, &cand.body) == LegacyGoalStatus::WaitingOnHuman
        && !has_human_wait_tag(next.iter())
        && (!delta.removed.is_empty() || allow_untagged_goal_resume)
    {
        goal_status_transition_ops(cand, LegacyGoalStatus::Active, ctx.commit_actor, ctx.now_ms)
    } else {
        Vec::new()
    };
    if delta.is_empty() && status_ops.is_empty() {
        return Ok(false);
    }
    let fallback = if has_tag(&cand.tags, TAG_GOAL) || has_tag(&cand.tags, TAG_TASK) {
        work_fallback_requester(cand)
    } else {
        node_wait_requester(cand)
    };
    pre.push(Precondition::NodeVersion { id: cand.id.clone(), expected: cand.version });
    ops.extend(delta.tag_ops(&cand.id, ctx.commit_actor));
    ops.extend(status_ops);
    for tag in &delta.removed {
        let req = tag_sources
            .get(tag)
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty() && !is_store_principal(s))
            .or(fallback.as_deref())
            .unwrap_or("")
            .to_string();
        let already_woken = !req.is_empty() && !ctx.woken.insert((req, tag.clone()));
        let single = WaitTagDelta {
            added: Vec::new(),
            removed: vec![tag.clone()],
            remaining: Vec::new(),
        };
        ops.extend(single.event_ops(&WaitEventCtx {
            node_id: &cand.id,
            actor: ctx.commit_actor,
            resolved_by: ctx.resolved_by,
            open_reason: None,
            resolve_reason: Some(WAIT_REASON_REPLIED),
            tag_sources: Some(tag_sources),
            fallback_requester: fallback.as_deref(),
            wake_via_lifecycle: already_woken,
        }));
    }
    Ok(true)
}

/// Plans CAS-guarded ops clearing matching `waiting:human:*` tags across the thread root,
/// child reply messages, and linked active `goal`/`task` nodes for a human reply.
pub(crate) struct HumanReplyClearSpec<'a> {
    pub actor: &'a str,
    pub msg_id: &'a str,
    pub msg_body: &'a Value,
    pub msg_own_waits: &'a BTreeSet<String>,
    pub msg_edges: &'a [Edge],
    pub extra_human_handles: &'a [&'a str],
    pub now_ms: i64,
}

pub(crate) fn plan_human_reply_clear_sync(
    store: &Store,
    spec: &HumanReplyClearSpec<'_>,
) -> Result<(Vec<Precondition>, Vec<CommitOp>, usize), String> {
    if !is_human_principal(spec.actor) {
        return Ok((Vec::new(), Vec::new(), 0));
    }
    let (parents, explicit_node_id) = reply_parent_refs(spec.msg_id, spec.msg_body, spec.msg_edges);
    if parents.is_empty() {
        return Ok((Vec::new(), Vec::new(), 0));
    }
    let parent_set: BTreeSet<String> = parents.iter().cloned().collect();
    let thread_root = parents
        .iter()
        .find_map(|pid| store.node_get(pid).ok().flatten().filter(is_valid_thread_parent))
        .and_then(|n| walk_to_thread_root(store, n));
    let in_isolated_branch = thread_root.as_ref().is_some_and(is_isolated_branch);
    let explicit_work_id = explicit_node_id.as_deref().and_then(|nid| {
        store.node_get(nid).ok().flatten().filter(is_active_work_node).map(|n| n.id)
    });
    let actor_roles = actor_get(store, spec.actor)
        .ok()
        .flatten()
        .map(|a| HumanClearRoles::from_tags(&a.tags))
        .unwrap_or_default();
    let multi_user = is_multi_user_store(store);
    let clear_tags = compute_human_clear_tags(
        spec.actor,
        spec.msg_body,
        spec.msg_own_waits,
        spec.extra_human_handles,
        thread_root.as_ref(),
        actor_roles,
        multi_user,
    );
    if clear_tags.is_empty() {
        return Ok((Vec::new(), Vec::new(), 0));
    }

    let mut cands: BTreeMap<String, Node> = BTreeMap::new();
    for n in store.node_query(NodeQuery {
        any_tags: clear_tags.iter().cloned().collect(),
        limit: Some(SYNC_QUERY_LIMIT),
        ..Default::default()
    })? {
        cands.insert(n.id.clone(), n);
    }
    if !in_isolated_branch {
        for n in store.node_query(NodeQuery {
            tags: vec![TAG_GOAL.into(), LegacyGoalStatus::WaitingOnHuman.tag().into()],
            limit: Some(SYNC_QUERY_LIMIT),
            ..Default::default()
        })? {
            cands.entry(n.id.clone()).or_insert(n);
        }
    }

    // Process messages before work nodes so the message's `wait.resolved` carries the primary wake.
    let mut ordered: Vec<Node> = cands.into_values().collect();
    ordered.sort_by_key(|n| {
        let is_work = has_tag(&n.tags, TAG_GOAL) || has_tag(&n.tags, TAG_TASK);
        (is_work, n.id.clone())
    });

    let mut pre = Vec::new();
    let mut ops = Vec::new();
    let mut woken = BTreeSet::new();
    let mut count = 0usize;
    let mut ctx = ClearEmitCtx {
        commit_actor: spec.actor,
        resolved_by: None,
        now_ms: spec.now_ms,
        clear_tags: &clear_tags,
        woken: &mut woken,
    };
    for cand in ordered {
        if cand.deleted || cand.id == spec.msg_id || is_actor_or_inbox(&cand) {
            continue;
        }
        let is_work = has_tag(&cand.tags, TAG_GOAL) || has_tag(&cand.tags, TAG_TASK);
        let (matched, allow_untagged) = if is_work {
            if in_isolated_branch || !is_active_work_node(&cand) {
                (false, false)
            } else {
                let hit = match explicit_work_id.as_deref() {
                    Some(wid) => cand.id == wid,
                    None => thread_root
                        .as_ref()
                        .is_some_and(|r| work_links_to_root_sync(store, &cand, &r.id, &parent_set)),
                };
                let untagged_ok = hit
                    && is_pure_goal_node(&cand)
                    && default_human_wait_tag_for_body(store, &cand.body)
                        .is_some_and(|t| clear_tags.contains(&t));
                (hit, untagged_ok)
            }
        } else if is_wait_message_node(&cand) {
            let hit = match thread_root.as_ref() {
                Some(root) => {
                    cand.id == root.id
                        || walk_to_thread_root(store, cand.clone()).is_some_and(|r| r.id == root.id)
                }
                None => !in_isolated_branch && parent_set.contains(&cand.id),
            };
            (hit, false)
        } else {
            (false, false)
        };
        if !matched {
            continue;
        }
        let sources = load_waiting_tag_sources(store, &cand.id);
        if append_clear_ops_for_node(&cand, &sources, allow_untagged, &mut ctx, &mut pre, &mut ops)?
        {
            count += 1;
        }
    }
    Ok((pre, ops, count))
}

/// Idempotently clears matching `waiting:human:*` tags after a newly created (`version == 1`)
/// human reply node is committed (e.g. standalone UI `/api/commit` or `/api/reply` without
/// in-process `Swarm` hooks, or when an authenticated proxy header supplies `human:<viewer>`).
pub fn resolve_human_reply_waits_in_store(
    store: &Store,
    caller: &Caller,
    msg: &Node,
    extra_human_handles: &[&str],
) -> Result<usize, String> {
    if msg.deleted
        || msg.version != 1
        || !is_wait_message_node(msg)
        || is_actor_or_inbox(msg)
        || !is_human_principal(&msg.owner)
    {
        return Ok(0);
    }
    let actor = canonical_caller_principal(&caller.principal)?;
    if !is_human_principal(&actor) {
        return Ok(0);
    }
    let own_waits = collect_waiting_tags(&msg.tags);
    let edges = store.edge_list(Some(&msg.id), None).unwrap_or_default();
    let commit_caller = Caller::new(&actor);
    for attempt in 0..=MAX_REPLY_CLEAR_RETRIES {
        let spec = HumanReplyClearSpec {
            actor: &actor,
            msg_id: &msg.id,
            msg_body: &msg.body,
            msg_own_waits: &own_waits,
            msg_edges: &edges,
            extra_human_handles,
            now_ms: store.now_ms(),
        };
        let (pre, ops, count) = plan_human_reply_clear_sync(store, &spec)?;
        if ops.is_empty() {
            return Ok(0);
        }
        match store.commit_as(&commit_caller, &pre, &ops) {
            Ok(_) => return Ok(count),
            Err(CommitError::PreconditionFailed(_)) if attempt < MAX_REPLY_CLEAR_RETRIES => {
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(0)
}

async fn walk_to_thread_root_state(sf: &StateFn, start: Node) -> Result<Option<Node>, String> {
    let mut cur = start;
    let mut seen = HashSet::from([cur.id.clone()]);
    for _ in 0..MAX_THREAD_ROOT_HOPS {
        if cur.has_tag(BRANCH_TAG) {
            break;
        }
        let explicit_thread_present = ["thread_id", "threadId"]
            .into_iter()
            .any(|k| body_str(&cur.body, k).and_then(normalize_node_ref).is_some());
        let mut next_node = None;
        for key in REPLY_PARENT_BODY_KEYS {
            if let Some(nid) = body_str(&cur.body, key).and_then(normalize_node_ref) {
                if nid != cur.id && !seen.contains(&nid) {
                    if let Some(p) = read_node(sf, &nid).await?.filter(is_valid_thread_parent) {
                        next_node = Some(p);
                        break;
                    }
                }
            }
        }
        if next_node.is_none() && !explicit_thread_present {
            if let Some(nid) = ["node_id", "nodeId"]
                .into_iter()
                .find_map(|k| body_str(&cur.body, k).and_then(normalize_node_ref))
                .filter(|id| id != &cur.id && !seen.contains(id))
            {
                next_node = read_node(sf, &nid).await?.filter(is_valid_thread_parent);
            }
        }
        if next_node.is_none() {
            for e in read_edges(sf, &format!("edges?src={}", cur.id)).await? {
                let kind = e.kind.trim();
                if !(is_reply_edge_kind(kind) || kind.is_empty()) || !e.dst.starts_with("node:") {
                    continue;
                }
                if let Some(nid) = normalize_node_ref(&e.dst).filter(|id| !seen.contains(id)) {
                    if let Some(p) = read_node(sf, &nid).await?.filter(is_valid_thread_parent) {
                        next_node = Some(p);
                        break;
                    }
                }
            }
        }
        let Some(parent) = next_node else {
            break;
        };
        seen.insert(parent.id.clone());
        cur = parent;
    }
    Ok(is_valid_thread_parent(&cur).then_some(cur))
}

async fn work_links_to_root_state(
    sf: &StateFn,
    node: &Node,
    root_id: &str,
    anchors: &BTreeSet<String>,
) -> Result<bool, String> {
    let mut links = work_body_link_ids(node);
    if links.contains(root_id) || links.iter().any(|id| anchors.contains(id)) {
        return Ok(true);
    }
    let edges = read_edges(sf, &format!("edges?src={}", node.id)).await?;
    add_work_edge_link_ids(&node.id, &edges, &mut links);
    if links.contains(root_id) || links.iter().any(|id| anchors.contains(id)) {
        return Ok(true);
    }
    for lid in links {
        if let Some(ln) = read_node(sf, &lid).await?.filter(is_valid_thread_parent) {
            if walk_to_thread_root_state(sf, ln).await?.is_some_and(|r| r.id == root_id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

async fn default_human_wait_tag_for_body_state(
    sf: &StateFn,
    body: &Value,
) -> Result<Option<String>, String> {
    let multi_user = is_multi_user_state(sf).await;
    if let Some(t) = extract_explicit_human_target_from_body(body, multi_user) {
        return Ok(Some(t.to_tag()));
    }
    for key in ["origin_message_id", "origin_thread_id", "thread_id"] {
        if let Some(id) = body_str(body, key).and_then(normalize_node_ref) {
            if let Some(node) = read_node(sf, &id).await?.filter(|n| !n.deleted) {
                if let Some(tag) = accept_origin_human_tag(&node, multi_user) {
                    return Ok(Some(tag));
                }
            }
        }
    }
    if multi_user {
        Ok(Some(MULTI_USER_FALLBACK_WAIT_TAG.to_string()))
    } else {
        Ok(default_human_wait_tag())
    }
}

/// `store.commit.after` hook handler clearing matching `waiting:human:*` tags when a human
/// posts a fresh (`version == 1`) thread reply via direct `PutNode` (e.g. Chat UI `/api/commit`).
pub(crate) async fn reconcile_human_reply_after_commit(
    ev: &StoreEvent,
    msg: &Node,
    sf: &StateFn,
) -> Result<Option<Event>, String> {
    let event_version = ev.payload.get("version").and_then(Value::as_u64).unwrap_or(msg.version);
    if event_version != 1
        || msg.deleted
        || !is_wait_message_node(msg)
        || is_actor_or_inbox(msg)
        || !is_human_principal(&msg.owner)
        || !is_human_principal(&ev.actor)
    {
        return Ok(None);
    }
    let msg_edges = read_edges(sf, &format!("edges?src={}", msg.id)).await?;
    let (parents, explicit_node_id) = reply_parent_refs(&msg.id, &msg.body, &msg_edges);
    if parents.is_empty() {
        return Ok(None);
    }
    let parent_set: BTreeSet<String> = parents.iter().cloned().collect();
    let mut thread_root = None;
    for pid in &parents {
        if let Some(p) = read_node(sf, pid).await?.filter(is_valid_thread_parent) {
            thread_root = walk_to_thread_root_state(sf, p).await?;
            break;
        }
    }
    let in_isolated_branch = thread_root.as_ref().is_some_and(is_isolated_branch);
    let explicit_work_id = match explicit_node_id.as_deref() {
        Some(nid) => read_node(sf, nid).await?.filter(is_active_work_node).map(|n| n.id),
        None => None,
    };
    let actor_roles = read_node(sf, &ev.actor)
        .await?
        .filter(|n| !n.deleted)
        .map(|n| HumanClearRoles::from_tags(&n.tags))
        .unwrap_or_default();
    let multi_user = is_multi_user_state(sf).await;
    let own_waits = collect_waiting_tags(&msg.tags);
    let clear_tags = compute_human_clear_tags(
        &ev.actor,
        &msg.body,
        &own_waits,
        &[],
        thread_root.as_ref(),
        actor_roles,
        multi_user,
    );
    if clear_tags.is_empty() {
        return Ok(None);
    }

    let any_csv = clear_tags.iter().cloned().collect::<Vec<_>>().join(",");
    let mut cands: BTreeMap<String, Node> = BTreeMap::new();
    for n in read_nodes(sf, &format!("nodes?any_tags={any_csv}&limit={SYNC_QUERY_LIMIT}")).await? {
        cands.insert(n.id.clone(), n);
    }
    if !in_isolated_branch {
        let q = format!(
            "nodes?tags={TAG_GOAL},{}&limit={SYNC_QUERY_LIMIT}",
            LegacyGoalStatus::WaitingOnHuman.tag()
        );
        for n in read_nodes(sf, &q).await? {
            cands.entry(n.id.clone()).or_insert(n);
        }
    }
    if cands.is_empty() {
        return Ok(None);
    }

    let mut ordered: Vec<Node> = cands.into_values().collect();
    ordered.sort_by_key(|n| {
        let is_work = has_tag(&n.tags, TAG_GOAL) || has_tag(&n.tags, TAG_TASK);
        (is_work, n.id.clone())
    });

    let mut pre = Vec::new();
    let mut ops = Vec::new();
    let mut woken = BTreeSet::new();
    let now_ms = if ev.created_at > 0 { ev.created_at } else { msg.updated_at };
    let mut ctx = ClearEmitCtx {
        commit_actor: STORE_PRINCIPAL,
        resolved_by: Some(ev.actor.as_str()),
        now_ms,
        clear_tags: &clear_tags,
        woken: &mut woken,
    };
    for cand in ordered {
        if cand.deleted || cand.id == msg.id || is_actor_or_inbox(&cand) {
            continue;
        }
        let is_work = has_tag(&cand.tags, TAG_GOAL) || has_tag(&cand.tags, TAG_TASK);
        let (matched, allow_untagged) = if is_work {
            if in_isolated_branch || !is_active_work_node(&cand) {
                (false, false)
            } else {
                let hit = match explicit_work_id.as_deref() {
                    Some(wid) => cand.id == wid,
                    None => match thread_root.as_ref() {
                        Some(r) => work_links_to_root_state(sf, &cand, &r.id, &parent_set).await?,
                        None => false,
                    },
                };
                let untagged_ok = if hit && is_pure_goal_node(&cand) {
                    default_human_wait_tag_for_body_state(sf, &cand.body)
                        .await?
                        .is_some_and(|t| clear_tags.contains(&t))
                } else {
                    false
                };
                (hit, untagged_ok)
            }
        } else if is_wait_message_node(&cand) {
            let hit = match thread_root.as_ref() {
                Some(root) => {
                    cand.id == root.id
                        || walk_to_thread_root_state(sf, cand.clone())
                            .await?
                            .is_some_and(|r| r.id == root.id)
                }
                None => !in_isolated_branch && parent_set.contains(&cand.id),
            };
            (hit, false)
        } else {
            (false, false)
        };
        if !matched {
            continue;
        }
        let mut sources = BTreeMap::new();
        if let Ok(Some(entries)) =
            read_state_typed::<Vec<NodeTagEntry>>(sf, &format!("tag_entries:{}", cand.id)).await
        {
            for entry in entries {
                if is_waiting_tag(&entry.tag) && !entry.source.trim().is_empty() {
                    sources.insert(entry.tag, entry.source);
                }
            }
        }
        append_clear_ops_for_node(&cand, &sources, allow_untagged, &mut ctx, &mut pre, &mut ops)?;
    }
    if ops.is_empty() {
        return Ok(None);
    }
    Ok(Some(StoreAfterCommit { preconditions: pre, ops, on_ok_emit: Vec::new() }.into_event()))
}

fn strip_markdown_for_ask_scan(text: &str) -> String {
    use pulldown_cmark::{Event as MdEvent, LinkType, Parser, Tag, TagEnd};
    let mut out = String::with_capacity(text.len());
    let (mut code_depth, mut quote_depth, mut autolink_depth, mut html_code_depth) =
        (0usize, 0usize, 0usize, 0usize);
    for ev in Parser::new(text) {
        match ev {
            MdEvent::Start(Tag::CodeBlock(_)) => code_depth += 1,
            MdEvent::End(TagEnd::CodeBlock) => {
                code_depth = code_depth.saturating_sub(1);
                out.push('\n');
            }
            MdEvent::Start(Tag::BlockQuote(_)) => quote_depth += 1,
            MdEvent::End(TagEnd::BlockQuote(_)) => {
                quote_depth = quote_depth.saturating_sub(1);
                out.push('\n');
            }
            MdEvent::Start(Tag::Link { link_type: LinkType::Autolink | LinkType::Email, .. }) => {
                autolink_depth += 1;
            }
            MdEvent::End(TagEnd::Link) if autolink_depth > 0 => {
                autolink_depth -= 1;
                out.push(' ');
            }
            MdEvent::InlineHtml(h) | MdEvent::Html(h) => {
                let low = h.to_ascii_lowercase();
                for tag in ["<code", "<pre"] {
                    html_code_depth += low.matches(tag).count();
                }
                for tag in ["</code", "</pre"] {
                    html_code_depth = html_code_depth.saturating_sub(low.matches(tag).count());
                }
                out.push(' ');
            }
            MdEvent::Code(_) => {
                if code_depth == 0 && quote_depth == 0 && autolink_depth == 0 && html_code_depth == 0
                {
                    // Keep a compact word token so ``switch to `foo`?`` preserves the trailing `?`.
                    out.push_str(CODE_PLACEHOLDER.trim_end());
                }
            }
            MdEvent::Text(t) => {
                if code_depth == 0 && quote_depth == 0 && autolink_depth == 0 && html_code_depth == 0
                {
                    out.push_str(&t);
                }
            }
            MdEvent::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::Heading(_)) => {
                html_code_depth = 0;
                out.push(' ');
            }
            MdEvent::SoftBreak | MdEvent::HardBreak => {
                out.push(' ');
            }
            _ => {}
        }
    }
    out
}

fn is_url_like_token(tok: &str) -> bool {
    let trimmed = tok.trim_matches(['(', ')', '[', ']', '<', '>', '"', '\'', ',', ';']);
    let low = trimmed.to_ascii_lowercase();
    low.contains("://")
        || low.starts_with("www.")
        || low.starts_with("mailto:")
        || low.starts_with("/?")
        || (low.starts_with('/') && low.contains('?'))
}

fn is_negated_prefix(before: &str) -> bool {
    let trimmed = before.trim_end();
    if trimmed.ends_with("no longer")
        && trimmed[..trimmed.len() - "no longer".len()]
            .bytes()
            .last()
            .is_none_or(|b| !b.is_ascii_alphanumeric())
    {
        return true;
    }
    trimmed.split_whitespace().next_back().is_some_and(|w| {
        matches!(
            w.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()),
            "no" | "zero" | "without" | "not" | "don't" | "doesn't" | "didn't" | "never"
        )
    })
}

fn contains_phrase_at_boundary(hay: &str, phrase: &str) -> bool {
    let bytes = hay.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = hay[start..].find(phrase) {
        let idx = start + rel;
        let end = idx + phrase.len();
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok && !is_negated_prefix(&hay[..idx]) {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Returns `true` when `body` (ignoring markdown code, blockquotes, and URLs) contains a
/// sentence-ending question mark or an explicit human confirmation/decision/go-ahead prompt.
pub fn looks_like_human_decision_ask(body: &str) -> bool {
    let stripped = strip_markdown_for_ask_scan(body);
    let mut words = Vec::new();
    for raw_tok in stripped.split_whitespace() {
        if is_url_like_token(raw_tok) {
            continue;
        }
        let tail_trimmed = raw_tok.trim_end_matches([')', ']', '"', '\'', '!', '*', '_']);
        if tail_trimmed.ends_with('?') && !tail_trimmed.contains('=') {
            let stem = tail_trimmed.trim_end_matches('?');
            if stem.chars().any(|c| c.is_ascii_alphanumeric()) {
                return true;
            }
        }
        words.push(raw_tok);
    }
    if words.is_empty() {
        return false;
    }
    let normalized = words.join(" ").replace('\u{2019}', "'").to_ascii_lowercase();
    DECISION_ASK_PHRASES
        .iter()
        .chain(NEGATABLE_DECISION_PHRASES.iter())
        .any(|p| contains_phrase_at_boundary(&normalized, p))
}

fn is_human_recipient(raw: &str) -> bool {
    let low = raw.trim().trim_start_matches('@').to_ascii_lowercase();
    low.starts_with("human:")
        || matches!(low.as_str(), "human" | "owner" | "role:owner" | "role:human")
}

fn thread_already_has_human_wait(
    store: &Store,
    thread_root: Option<&Node>,
    linked_work: &[Node],
) -> bool {
    if !linked_work.is_empty() {
        return linked_work.iter().any(|w| has_human_wait_tag(w.tags.iter()));
    }
    let Some(root) = thread_root else {
        return false;
    };
    if has_human_wait_tag(root.tags.iter()) {
        return true;
    }
    list_active_waits(store).ok().is_some_and(|snap| {
        snap.items.iter().any(|it| {
            it.waiting_on.iter().any(|w| w.kind == WaitTargetKind::Human)
                && (it.node_id == root.id
                    || it.thread_id.as_deref() == Some(root.id.as_str())
                    || it.linked_message_ids.iter().any(|m| m == &root.id))
        })
    })
}

/// Pre-post `store_reply` tool guardrail invoked only when `waiting_on` was omitted (or `null`).
///
/// Rejects (without posting or auto-tagging) when a non-human agent sends a human-directed
/// question or explicit confirmation/decision ask while no human wait is active on the linked
/// goal/task (or thread), prompting explicit `waiting_on: ["human:<id>"]` or `waiting_on: []`.
pub(crate) fn check_untagged_human_decision_reply(
    store: &Store,
    caller: &Caller,
    req: &ReplyReq,
) -> Result<(), String> {
    let Ok(actor) = canonical_caller_principal(&caller.principal) else {
        return Ok(());
    };
    if is_human_principal(&actor) || is_store_principal(&actor) {
        return Ok(());
    }
    let to_clean: Vec<String> =
        req.to.iter().filter_map(|s| opt_trimmed(Some(s.as_str()))).collect();
    let to_has_human = to_clean.iter().any(|s| is_human_recipient(s));
    let to_has_non_human = to_clean.iter().any(|s| !is_human_recipient(s));
    if !to_has_human && to_has_non_human {
        return Ok(());
    }
    if !looks_like_human_decision_ask(&req.body) {
        return Ok(());
    }

    let lookup = |raw: Option<&str>| -> Option<Node> {
        let id = opt_trimmed(raw)?;
        store.node_get(&id).ok().flatten().filter(|n| !n.deleted)
    };
    let target_node = lookup(req.node_id.as_deref());
    let explicit_thread = lookup(req.thread_id.as_deref());
    if (opt_trimmed(req.node_id.as_deref()).is_some() && target_node.is_none())
        || (opt_trimmed(req.thread_id.as_deref()).is_some() && explicit_thread.is_none())
    {
        return Ok(());
    }
    let thread_node = explicit_thread.or_else(|| {
        target_node
            .as_ref()
            .filter(|n| is_valid_thread_parent(n))
            .and_then(|n| walk_to_thread_root(store, n.clone()))
    });
    let thread_root = thread_node
        .as_ref()
        .filter(|n| is_valid_thread_parent(n))
        .and_then(|n| walk_to_thread_root(store, n.clone()));
    if thread_node.as_ref().is_some_and(is_isolated_branch)
        || thread_root.as_ref().is_some_and(is_isolated_branch)
    {
        return Ok(());
    }

    let stripped_body = strip_markdown_for_ask_scan(&req.body);
    let (prose_direct, prose_roles) =
        crate::wake_router::extract_mentions_and_roles(&stripped_body, &json!({}));
    let is_human_role = |r: &String| {
        r.eq_ignore_ascii_case("owner") || r.eq_ignore_ascii_case("human")
    };
    let mut mentioned_human: Option<String> = None;
    let mut mentions_human = prose_roles.iter().any(is_human_role);
    let mut mentions_agent = prose_roles.iter().any(|r| !is_human_role(r));
    let root_author_handle = thread_root
        .as_ref()
        .or(target_node.as_ref())
        .and_then(node_body_human_author_tag)
        .and_then(|t| WaitTarget::from_tag(&t).ok())
        .map(|t| t.id().to_string());
    for raw in &prose_direct {
        let low = raw.to_ascii_lowercase();
        if low.starts_with("human:") {
            mentions_human = true;
            if mentioned_human.is_none() {
                mentioned_human = WaitTarget::parse(&low)
                    .ok()
                    .filter(|t| t.kind() == WaitTargetKind::Human)
                    .map(|t| t.as_target_string());
            }
        } else if matches!(low.as_str(), "owner" | "human")
            || root_author_handle.as_deref() == Some(low.as_str())
        {
            mentions_human = true;
        } else if low.starts_with("agent:") || low.starts_with("agent://") {
            mentions_agent = true;
        } else {
            let hid = format!("human:{low}");
            if store.node_get(&hid).ok().flatten().is_some_and(|n| !n.deleted) {
                mentions_human = true;
                if mentioned_human.is_none() {
                    mentioned_human = WaitTarget::parse(&hid)
                        .ok()
                        .filter(|t| t.kind() == WaitTargetKind::Human)
                        .map(|t| t.as_target_string());
                }
            } else if actor_get(store, raw).ok().flatten().is_some() {
                mentions_agent = true;
            }
        }
    }

    let on_human_thread = thread_root.as_ref().is_some_and(is_human_authored_message)
        || thread_node.as_ref().is_some_and(is_human_authored_message)
        || target_node.as_ref().is_some_and(is_human_authored_message);
    let is_main_root = thread_node.is_none()
        && target_node.is_none()
        && opt_trimmed(req.channel.as_deref())
            .is_none_or(|ch| ch.trim_start_matches("channel:").eq_ignore_ascii_case(MAIN_CHANNEL))
        && !mentions_agent;
    let human_thread_ask = on_human_thread && (!mentions_agent || mentions_human || to_has_human);
    if !(to_has_human || human_thread_ask || mentions_human || is_main_root) {
        return Ok(());
    }

    let linked_work = resolve_reply_sync_work_nodes(
        store,
        &actor,
        target_node.as_ref(),
        thread_node.as_ref(),
        false,
    )
    .unwrap_or_default();
    if thread_already_has_human_wait(store, thread_root.as_ref(), &linked_work) {
        return Ok(());
    }

    let multi_user = is_multi_user_store(store);
    let suggested = to_clean
        .iter()
        .find_map(|s| {
            let low = s.trim_start_matches('@').to_ascii_lowercase();
            low.starts_with("human:")
                .then(|| WaitTarget::parse(&low).ok())
                .flatten()
                .filter(|t| t.kind() == WaitTargetKind::Human)
                .map(|t| t.as_target_string())
                .filter(|s| !multi_user || s != DEFAULT_HUMAN_PRINCIPAL)
        })
        .or_else(|| {
            thread_root
                .as_ref()
                .or(target_node.as_ref())
                .and_then(|n| accept_origin_human_tag(n, multi_user))
                .and_then(|tag| WaitTarget::from_tag(&tag).ok())
                .map(|t| t.as_target_string())
        })
        .or(mentioned_human.filter(|s| !multi_user || s != DEFAULT_HUMAN_PRINCIPAL))
        .unwrap_or_else(|| {
            if multi_user {
                MULTI_USER_FALLBACK_WAIT_TARGET.to_string()
            } else {
                DEFAULT_HUMAN_PRINCIPAL.to_string()
            }
        });
    let work_hint = if linked_work.is_empty() {
        String::new()
    } else {
        let ids: Vec<&str> = linked_work.iter().map(|n| n.id.as_str()).collect();
        format!(" and linked `{}`", ids.join("`, `"))
    };
    Err(format!(
        "store_reply not posted: this human-directed reply appears to ask a question, \
         confirmation, or decision without an explicit `waiting_on`. Re-call `store_reply` with \
         `waiting_on: [\"{suggested}\"]` to mark the thread{work_hint} as waiting on the human \
         (auto-clears on reply), or pass `waiting_on: []` if no human reply is needed."
    ))
}
