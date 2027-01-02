//! `TaskEngine` Store CRUD/CAS operations and `TaskFreshness` (`specs/tasks.md`).

mod create;
mod freshness;
mod lifecycle;

use crate::badge::{edge_list_kind_or_bounded, load_active_tasks, load_all_tasks};
use crate::config::TasksConfig;
use crate::dag::{
    compute_task_readiness, format_commit_err, validate_added_depends_on_in_store,
};
use crate::review::{review_task_in_store, TaskReviewReq, TaskReviewResp};
use crate::schema::{
    resolve_task_actor_handle, AssignedToEdge, DependsOnEdge, DerivedFromEdge, ReviewByEdge,
    WorkingOnEdge,
};
use crate::types::{
    blocked_kind_of, build_dag_epoch_bump, clean_multiline, clean_single_line, external_hold_of,
    has_open_decision, has_tag, is_container_node, is_managed_task_tag, model_to_wl_tag,
    parse_node_handle, status_of_node, strip_managed_caller_tags_for_store, validate_acceptance,
    validate_checks, validate_external_hold, validate_priority, validate_reason_task_deps, validate_steps,
    validate_task_id, BlockedKind, ParentLock,
    TaskCreateReq, TaskCreateResp, TaskDecideReq, TaskDecideResp, TaskDecision, TaskDecisionRecord,
    TaskGetReq, TaskGetResp, TaskGrouping, TaskLinkReq, TaskLinkResp, TaskListReq, TaskListResp,
    TaskListView, TaskReadiness, TaskReadinessReq, TaskResolution, TaskRollup, TaskStatus,
    TaskUpdateReq, TaskUpdateResp, TaskView, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_BLOCKS,
    EDGE_KIND_DEPENDS_ON, EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO, EDGE_KIND_REVIEW_BY,
    EDGE_KIND_SUBTASK_OF, EDGE_KIND_WORKING_ON, EVENT_TASK_DONE, EVENT_TASK_FORCE_OVERRIDE,
    EVENT_TASK_REOPENED, EVENT_TASK_UPDATED, MAX_ACTIVE_FORM_CHARS, MAX_TASK_DEPTH,
    MAX_TASK_DESCRIPTION_CHARS, MAX_TASK_SUMMARY_CHARS, MAX_TASK_TITLE_CHARS, TAG_CIRCUIT_OPEN,
    TAG_PARKED, TAG_PREFIX_CHANNEL, TAG_PREFIX_GOAL, TAG_PREFIX_PRIORITY, TAG_PREFIX_STATUS,
    TAG_PREFIX_WL_MODEL, TAG_SUPERSEDED, TAG_TASK, TASKS_DAG_EPOCH_NODE_ID,
};
use create::{resolve_origin_thread_id, validate_origin_message_in_store};
use impromptu_core::state::{
    is_human_principal, is_store_principal, node_tag_entries_backend, Caller, CommitOp, Handle,
    Node, NodeQuery, PolicyProtectedWritesDoc, Precondition, StoreBackend, StoreBackendExt,
    StoreEvent, OMITTED_ACTOR, POLICY_PROTECTED_WRITES,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub use create::{
    allocate_task_id_and_seq_op_in_store, bootstrap_legacy_seq_max_in_store, create_task_in_store,
    plan_create_in_store, upsert_task_seq_if_higher_op_in_store, TaskCreatePlan,
};
pub use freshness::TaskFreshness;
pub(crate) use lifecycle::{canonical_decision_status_of_node, is_open_canonical_decision_node};
pub use lifecycle::{
    bind_discussion_thread_in_store, bind_reply_discussion_thread_in_store, decide_task_in_store,
    link_task_in_store, prepare_task_nudge_in_store, record_task_nudge_in_store,
    snooze_task_in_store, transition_task_in_store, RecordTaskNudge, TaskNudgeError,
    TaskNudgePreflight, TaskNudgeReady, TaskSnoozeReq,
};

const MAX_CAS_RETRIES: usize = 8;

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn parse_handle_or_node(raw: &str) -> Result<Handle, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("target handle must not be empty".into());
    }
    if trimmed.contains(':') {
        Handle::parse(trimmed)
    } else {
        Ok(Handle::Node(trimmed.to_string()))
    }
}

fn handle_target_str(raw: &str) -> Result<String, String> {
    Ok(parse_handle_or_node(raw)?.as_str())
}

fn normalize_superseded_by_ref(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let id = parse_node_handle(trimmed).unwrap_or(trimmed);
    validate_task_id(id).map(Some)
}

fn pinned_tags_for_caller(
    store: &dyn StoreBackend,
    node_id: &str,
    caller: &str,
    tags: &[String],
    candidates: &[&str],
) -> BTreeSet<String> {
    let mut pinned = BTreeSet::new();
    if is_human_principal(caller) || !candidates.iter().any(|c| has_tag(tags, c)) {
        return pinned;
    }
    let is_store = is_store_principal(caller);
    if let Ok(entries) = node_tag_entries_backend(store, Some(node_id), None, None) {
        for entry in entries {
            if !(is_human_principal(&entry.source)
                || (!is_store && is_store_principal(&entry.source)))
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

/// Returns `true` when `actor` may auto-transition an omitted-status terminal-done resolution
/// update directly to `status:done` (`human:*` or a non-implementer actor node carrying a
/// configured `override_roles` tag and not `role:worker`). Workers and implementers stay
/// non-terminal on omitted-status updates (e.g. step-1 `already_shipped` before `in_review`).
fn actor_can_auto_close_terminal_resolution(
    store: &dyn StoreBackend,
    cfg: &TasksConfig,
    task: &Node,
    actor: &str,
    cur_owner: Option<&str>,
) -> Result<bool, String> {
    if is_human_principal(actor) {
        return Ok(true);
    }
    if is_store_principal(actor) {
        return Ok(false);
    }
    let actor_trimmed = actor.trim();
    if actor_trimmed.is_empty() {
        return Ok(false);
    }
    let actor_canon = crate::schema::canonical_staffing_actor(store, actor_trimmed)
        .unwrap_or_else(|_| actor_trimmed.to_string());
    let matches_actor = |raw: &str| {
        let t = raw.trim();
        !t.is_empty()
            && (t.eq_ignore_ascii_case(actor_trimmed)
                || t.eq_ignore_ascii_case(&actor_canon)
                || crate::schema::canonical_staffing_actor(store, t)
                    .ok()
                    .is_some_and(|c| c.eq_ignore_ascii_case(&actor_canon)))
    };
    if cur_owner.is_some_and(matches_actor) {
        return Ok(false);
    }
    if task
        .body
        .get("dispatched_worker")
        .and_then(Value::as_str)
        .is_some_and(matches_actor)
        || task
            .body
            .get("dispatched_workers")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(matches_actor))
    {
        return Ok(false);
    }
    if store
        .edge_list_kind(Some(&task.id), None, Some(EDGE_KIND_ASSIGNED_TO))?
        .iter()
        .any(|e| matches_actor(&e.dst))
    {
        return Ok(false);
    }
    let task_dst = Handle::Node(task.id.clone()).as_str();
    if store
        .edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_ASSIGNED_TO))?
        .iter()
        .any(|e| matches_actor(&e.src))
    {
        return Ok(false);
    }
    if !store
        .edge_list_kind(Some(&actor_canon), Some(&task_dst), Some(EDGE_KIND_WORKING_ON))?
        .is_empty()
        || (actor_canon != actor_trimmed
            && !store
                .edge_list_kind(Some(actor_trimmed), Some(&task_dst), Some(EDGE_KIND_WORKING_ON))?
                .is_empty())
    {
        return Ok(false);
    }
    let Some(actor_node) = store.node_get(&actor_canon)?.filter(|n| !n.deleted) else {
        return Ok(false);
    };
    Ok(has_tag(&actor_node.tags, "actor")
        && !has_tag(&actor_node.tags, "role:worker")
        && cfg.override_roles.iter().any(|r| {
            let role = r.trim();
            !role.is_empty() && has_tag(&actor_node.tags, role)
        }))
}

/// Populates `view.superseded_by` from the task's outgoing `superseded_by` edge when absent from
/// the node body.
pub fn hydrate_superseded_by_in_store(store: &dyn StoreBackend, view: &mut TaskView) -> Result<(), String> {
    if view.superseded_by.is_some() {
        return Ok(());
    }
    view.superseded_by = store
        .edge_list_kind(Some(&view.id), None, Some(crate::types::EDGE_KIND_SUPERSEDED_BY))?
        .into_iter()
        .filter_map(|e| parse_node_handle(&e.dst).map(str::to_string))
        .min();
    Ok(())
}

pub fn node_to_task(node: &Node) -> Result<TaskView, String> {
    let body = &node.body;
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&node.id)
        .to_string();
    let summary = body
        .get("summary")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let description = body
        .get("description")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let status = status_of_node(node);
    let priority = body
        .get("priority")
        .and_then(Value::as_u64)
        .unwrap_or(2)
        .min(4) as u8;
    let owner = body
        .get("owner")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let channel = body
        .get("channel")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            node.tags
                .iter()
                .find_map(|t| t.strip_prefix(TAG_PREFIX_CHANNEL))
                .map(str::to_string)
        });
    let thread_id = body
        .get("thread_id")
        .or_else(|| body.get("discussion_thread_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let goal_id = body
        .get("goal_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            node.tags
                .iter()
                .find_map(|t| t.strip_prefix(TAG_PREFIX_GOAL))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            node.tags
                .iter()
                .find_map(|t| t.strip_prefix(TAG_PREFIX_WL_MODEL))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let active_form = body
        .get("active_form")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let opt_str = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    let blocked_kind = blocked_kind_of(node);
    let blocked_reason = opt_str("blocked_reason");
    let external_hold = external_hold_of(node);
    let block_category = crate::projection::classify_work_hold_state(
        node,
        &crate::projection::WorkHoldSignals::default(),
    );
    let (human_summary, agent_spec) =
        crate::projection::project_work_copy(summary.as_deref(), description.as_deref(), &[]);
    let parked_reason = opt_str("parked_reason");
    let parked_stage = opt_str("parked_stage");
    let circuit_open = body
        .get("circuit_open")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN);
    let last_promote_error = opt_str("last_promote_error");
    let last_canary_error = opt_str("last_canary_error");
    let last_submit_error = opt_str("last_submit_error");
    let last_dispatch_error = opt_str("last_dispatch_error");
    let origin_message_id = opt_str("origin_message_id");
    let origin_thread_id = opt_str("origin_thread_id");
    let discussion_thread_id = opt_str("discussion_thread_id");
    let activity_thread_id = opt_str("activity_thread_id");
    let resolution = body
        .get("resolution")
        .and_then(Value::as_str)
        .and_then(TaskResolution::parse);
    let superseded_by = body
        .get("superseded_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| parse_node_handle(s).unwrap_or(s).to_string());
    let acceptance: Vec<String> = body
        .get("acceptance")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let checks: Vec<String> = body
        .get("checks")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let steps: Vec<String> = body
        .get("steps")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let file_scopes: Vec<String> = body
        .get("file_scopes")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let pending_change = body
        .get("pending_change")
        .or_else(|| body.get("pending_cl"))
        .filter(|v| !v.is_null())
        .cloned();
    let submitted_change = body
        .get("submitted_change")
        .or_else(|| body.get("submitted_cl"))
        .filter(|v| !v.is_null())
        .cloned();
    let required_approvals = body
        .get("required_approvals")
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    let reviewers: Vec<String> = body
        .get("reviewers")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let rollup = body
        .get("rollup")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<TaskRollup>(v.clone()).ok());
    let decision = body
        .get("decision")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<TaskDecision>(v.clone()).ok());
    let decision_history: Vec<TaskDecisionRecord> = body
        .get("decision_history")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let parent_lock = body
        .get("parent_lock")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<ParentLock>(v.clone()).ok());
    let grouping = body
        .get("grouping")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<TaskGrouping>(v.clone()).ok());
    let is_container = is_container_node(node);

    Ok(TaskView {
        id: node.id.clone(),
        title,
        summary,
        description,
        human_summary,
        agent_spec,
        status,
        priority,
        owner,
        channel,
        thread_id,
        goal_id,
        model,
        active_form,
        blocked_kind,
        blocked_reason,
        block_category,
        external_hold,
        parked_reason,
        parked_stage,
        circuit_open,
        last_promote_error,
        last_canary_error,
        last_submit_error,
        last_dispatch_error,
        origin_message_id,
        origin_thread_id,
        discussion_thread_id,
        activity_thread_id,
        resolution,
        superseded_by,
        acceptance,
        checks,
        steps,
        file_scopes,
        pending_change,
        submitted_change,
        required_approvals,
        reviewers,
        rollup,
        decision,
        decision_history,
        parent_lock,
        grouping,
        is_container,
        tags: node.tags.clone(),
        version: node.version,
        updated_at: node.updated_at,
    })
}

#[derive(Clone, Debug)]
pub struct TaskUpdatePlan {
    pub task_id: String,
    pub expected_version: u64,
    pub prev_node: Node,
    pub prev_status: TaskStatus,
    pub next_status: TaskStatus,
    pub claimed: bool,
    pub quiet_step_update: bool,
    pub tags: Vec<String>,
    pub body: Value,
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<CommitOp>,
}

#[derive(Clone)]
pub struct TaskEngine {
    pub store: Arc<dyn StoreBackend>,
}

pub fn get_live_task_node_in_store(store: &dyn StoreBackend, id: &str) -> Result<Node, String> {
    let clean = id.trim();
    if clean.is_empty() {
        return Err("task_id must not be empty".into());
    }
    if let Some(node) = store.node_get(clean)? {
        if !node.deleted && has_tag(&node.tags, TAG_TASK) {
            return Ok(node);
        }
        return Err(format!("task '{clean}' not found"));
    }
    if clean.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(seq) = clean.parse::<u64>() {
            let canonical = format!("task-{seq:04}");
            if let Some(node) = store.node_get(&canonical)? {
                if !node.deleted && has_tag(&node.tags, TAG_TASK) {
                    return Ok(node);
                }
            }
        }
    }
    Err(format!("task '{clean}' not found"))
}

fn ancestor_prereqs_in_store(store: &dyn StoreBackend, start_parent: Option<&str>) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    let Some(first) = start_parent else {
        return Ok(out);
    };
    let mut cur = first.to_string();
    let mut seen = BTreeSet::from([cur.clone()]);
    for _ in 0..=MAX_TASK_DEPTH {
        for e in store.edge_list_kind(Some(&cur), None, Some(EDGE_KIND_DEPENDS_ON))? {
            if let Some(rid) = parse_node_handle(&e.dst) {
                out.insert(rid.to_string());
            }
        }
        let cur_dst = Handle::Node(cur.clone()).as_str();
        for e in store.edge_list_kind(None, Some(&cur_dst), Some(EDGE_KIND_BLOCKS))? {
            if !e.src.trim().is_empty() {
                out.insert(e.src);
            }
        }
        let Some(next) = store
            .edge_list_kind(Some(&cur), None, Some(EDGE_KIND_SUBTASK_OF))?
            .into_iter()
            .find_map(|e| parse_node_handle(&e.dst).map(str::to_string))
        else {
            break;
        };
        if !seen.insert(next.clone()) {
            break;
        }
        cur = next;
    }
    Ok(out)
}

fn direct_prereqs_in_store(store: &dyn StoreBackend, task_id: &str) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for e in store.edge_list_kind(Some(task_id), None, Some(EDGE_KIND_DEPENDS_ON))? {
        if let Some(rid) = parse_node_handle(&e.dst) {
            out.insert(rid.to_string());
        }
    }
    let dst = Handle::Node(task_id.to_string()).as_str();
    for e in store.edge_list_kind(None, Some(&dst), Some(EDGE_KIND_BLOCKS))? {
        if !e.src.trim().is_empty() {
            out.insert(e.src);
        }
    }
    Ok(out)
}

fn clean_reviewer_list(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for r in raw {
        let trimmed = r.trim().trim_start_matches('@').trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn clean_depends_on_list(raw: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for dep in raw {
        let trimmed = dep.trim();
        if trimmed.is_empty() {
            continue;
        }
        let target = trimmed.strip_prefix("node:").unwrap_or(trimmed).trim();
        let valid = validate_task_id(target)?;
        if seen.insert(valid.clone()) {
            out.push(valid);
        }
    }
    Ok(out)
}

pub(crate) fn normalize_change_value(field: &str, raw: &Value) -> Result<Option<Value>, String> {
    match raw {
        Value::Null => Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                if s.chars().any(char::is_control) {
                    return Err(format!("Validation: {field} must not contain control characters"));
                }
                return Ok(None);
            }
            let clean = clean_single_line(field, trimmed, 256)?;
            if clean.chars().any(char::is_whitespace) {
                Err(format!("Validation: {field} must not contain whitespace"))
            } else {
                Ok(Some(Value::String(clean)))
            }
        }
        other => Ok(Some(other.clone())),
    }
}

/// Copies legacy `pending_cl`/`submitted_cl` into missing canonical
/// `pending_change`/`submitted_change` without overwriting existing canonical values, and removes
/// the legacy keys unless `preserve_legacy` is `true`. Returns the count of updated/stripped keys.
pub(crate) fn canonicalize_legacy_change_fields(
    obj: &mut serde_json::Map<String, Value>,
    preserve_legacy: bool,
) -> usize {
    let mut changed = 0usize;
    for (legacy, canonical) in [
        ("pending_cl", "pending_change"),
        ("submitted_cl", "submitted_change"),
    ] {
        let Some(raw) = obj.get(legacy).cloned() else {
            continue;
        };
        let mut touched = false;
        let has_canonical = obj
            .get(canonical)
            .is_some_and(|v| !v.is_null() && !v.as_str().is_some_and(|s| s.trim().is_empty()));
        if !has_canonical {
            let next = match normalize_change_value(canonical, &raw) {
                Ok(v) => v,
                Err(_) => (!raw.is_null()).then_some(raw),
            };
            if let Some(v) = next {
                obj.insert(canonical.to_string(), v);
                touched = true;
            }
        }
        if !preserve_legacy && obj.remove(legacy).is_some() {
            touched = true;
        }
        if touched {
            changed += 1;
        }
    }
    changed
}

fn task_is_parked(node: &Node) -> bool {
    has_tag(&node.tags, TAG_PARKED)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN)
        || node.body.get("parked").and_then(Value::as_bool) == Some(true)
        || node
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn task_in_progress_since_ms(node: &Node) -> i64 {
    node.body.get("in_progress_at_ms").and_then(Value::as_i64).unwrap_or(node.updated_at)
}

fn task_last_activity_ms(node: &Node) -> i64 {
    node.body
        .get("updated_at_ms")
        .and_then(Value::as_i64)
        .map_or(node.updated_at, |ts| ts.max(node.updated_at))
}

fn owner_is_stalled_for_todo_steal(
    store: &dyn StoreBackend,
    task_id: &str,
    owner: &str,
    now_ms: i64,
) -> Result<bool, String> {
    let owner_canon = crate::schema::canonical_staffing_actor(store, owner).unwrap_or_else(|_| owner.to_string());
    let mut checked = BTreeSet::new();
    let mut has_fresh_in_progress = false;
    let mut edge_task_ids = BTreeSet::new();
    for cand in [owner, owner_canon.as_str()] {
        for e in store.edge_list_kind(None, Some(cand), Some(EDGE_KIND_ASSIGNED_TO))? {
            edge_task_ids.insert(e.src);
        }
        if let Ok(h) = resolve_task_actor_handle(store, cand) {
            let hs = h.as_str();
            for e in store.edge_list_kind(None, Some(&hs), Some(EDGE_KIND_ASSIGNED_TO))? {
                edge_task_ids.insert(e.src);
            }
        }
        for e in store.edge_list_kind(Some(cand), None, Some(EDGE_KIND_ASSIGNED_TO))? {
            if let Ok(Handle::Node(tid)) = Handle::parse(&e.dst) {
                edge_task_ids.insert(tid);
            }
        }
    }
    for tid in edge_task_ids {
        if tid == task_id || !checked.insert(tid.clone()) {
            continue;
        }
        if let Some(other) = store.node_get(&tid)? {
            if !other.deleted
                && has_tag(&other.tags, TAG_TASK)
                && status_of_node(&other) == TaskStatus::InProgress
            {
                if now_ms.saturating_sub(task_in_progress_since_ms(&other))
                    > crate::types::STALLED_OWNER_STEAL_MS
                {
                    return Ok(true);
                }
                has_fresh_in_progress = true;
            }
        }
    }
    let active = store.node_query(NodeQuery {
        tags: vec![TAG_TASK.into(), TaskStatus::InProgress.tag().into()],
        limit: Some(500),
        ..Default::default()
    })?;
    for other in active {
        if other.deleted || other.id == task_id || !checked.insert(other.id.clone()) {
            continue;
        }
        let other_owner = other
            .body
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let matches = other_owner.is_some_and(|oo| {
            oo == owner
                || crate::schema::canonical_staffing_actor(store, oo).ok().as_deref() == Some(owner_canon.as_str())
        });
        if matches {
            if now_ms.saturating_sub(task_in_progress_since_ms(&other))
                > crate::types::STALLED_OWNER_STEAL_MS
            {
                return Ok(true);
            }
            has_fresh_in_progress = true;
        }
    }
    if owner_canon.starts_with("agent:") {
        if let Some(actor_node) = store.node_get(&owner_canon)? {
            if !actor_node.deleted && has_tag(&actor_node.tags, "actor") {
                if has_tag(&actor_node.tags, "offline") {
                    return Ok(true);
                }
                if !has_fresh_in_progress {
                    let last_seen = actor_node
                        .body
                        .get("heartbeat_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(actor_node.updated_at);
                    if now_ms.saturating_sub(last_seen) > crate::types::STALLED_OWNER_STEAL_MS {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

pub fn plan_update_in_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &TasksConfig,
    req: &TaskUpdateReq,
    now_ms: i64,
) -> Result<TaskUpdatePlan, String> {
    let cur = get_live_task_node_in_store(store, &req.task_id)?;
    let expected_ver = req.expected_version.unwrap_or(cur.version);
    let prev_status = status_of_node(&cur);

    if req.force == Some(true) {
        let caller_tags = store
            .node_get(caller.principal.as_str())?
            .map(|n| n.tags)
            .unwrap_or_default();
        if !cfg.caller_can_force(caller.principal.as_str(), &caller_tags) {
            return Err(format!(
                "PermissionDenied: caller '{}' is not permitted to use force=true",
                caller.principal.as_str()
            ));
        }
    }

    let mut body = cur.body.clone();
    let Some(obj) = body.as_object_mut() else {
        return Err(format!("task '{}' body is not an object", cur.id));
    };

    let cur_owner = obj
        .get("owner")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut claimed = false;
    if req.claim_if_unassigned == Some(true) {
        let has_live_children = store
            .edge_list_kind(
                None,
                Some(&Handle::Node(cur.id.clone()).as_str()),
                Some(EDGE_KIND_SUBTASK_OF),
            )?
            .into_iter()
            .any(|e| {
                store
                    .node_get(&e.src)
                    .ok()
                    .flatten()
                    .is_some_and(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
            });
            if is_container_node(&cur) || has_live_children {
                return Err(format!("cannot claim container task '{}'", cur.id));
            }
            if task_is_parked(&cur) {
                return Err(format!(
                    "PreconditionFailed: task '{}' is parked and cannot be self-claimed",
                    cur.id
                ));
            }
            if req.owner.as_deref().is_some_and(|o| {
                let t = o.trim();
                !t.is_empty() && t != caller.principal.as_str()
            }) {
                return Err("Validation: claim_if_unassigned cannot be combined with a different owner".into());
            }
            if has_open_decision(&cur.body) {
                return Err(format!(
                    "PreconditionFailed: cannot claim task '{}' while status is '{prev_status}'",
                    cur.id
                ));
            }
            let same_owner = cur_owner.as_deref().is_some_and(|eo| {
                eo == caller.principal.as_str()
                    || crate::schema::canonical_staffing_actor(store, eo).ok().as_deref()
                        == Some(caller.principal.as_str())
            });
            match (prev_status, cur_owner.as_deref()) {
                (TaskStatus::Todo, None) => {}
                (TaskStatus::Todo, Some(existing_owner)) if !same_owner => {
                    if !owner_is_stalled_for_todo_steal(store, &cur.id, existing_owner, now_ms)? {
                        return Err(format!(
                            "PreconditionFailed: task '{}' already owned by '{existing_owner}' (owner not stalled >10m)",
                            cur.id
                        ));
                    }
                }
                (TaskStatus::InProgress, Some(existing_owner)) if !same_owner => {
                    let idle_ms = now_ms.saturating_sub(task_last_activity_ms(&cur));
                    if idle_ms <= crate::types::STALLED_OWNER_STEAL_MS {
                        return Err(format!(
                            "PreconditionFailed: task '{}' already owned by '{existing_owner}' (active {}s ago, <= 600s)",
                            cur.id,
                            idle_ms / 1000
                        ));
                    }
                }
                (st, Some(existing_owner)) => {
                    return Err(format!(
                        "PreconditionFailed: task '{}' cannot be self-claimed (status: '{st}', owner: '{existing_owner}')",
                        cur.id
                    ));
                }
                (st, None) => {
                    return Err(format!(
                        "PreconditionFailed: cannot claim task '{}' while status is '{st}'",
                        cur.id
                    ));
                }
            }
            obj.insert("owner".into(), json!(caller.principal.as_str()));
            obj.insert("self_claimed_by".into(), json!(caller.principal.as_str()));
            obj.insert("self_claimed_at_ms".into(), json!(now_ms));
            claimed = true;
        }

        let superseded_by_update = req
            .superseded_by
            .as_deref()
            .map(normalize_superseded_by_ref)
            .transpose()?;
        if let Some(Some(ref target)) = superseded_by_update {
            if target == &cur.id {
                return Err(format!("task '{}' cannot be superseded by itself", cur.id));
            }
            if store.node_get(target)?.filter(|n| !n.deleted).is_none() {
                return Err(format!("superseded_by target '{target}' not found"));
            }
        }

        let req_terminal_res = req.resolution.filter(|r| r.is_terminal_done());
        if req.status == Some(TaskStatus::Blocked) {
            if let Some(res) = req_terminal_res {
                return Err(format!(
                    "cannot park task '{}' in status:blocked with terminal resolution '{}'; close as status:done instead",
                    cur.id,
                    res.as_str()
                ));
            }
            if matches!(superseded_by_update, Some(Some(_))) {
                return Err(format!(
                    "cannot park task '{}' in status:blocked with superseded_by; close as status:done with resolution='superseded' instead",
                    cur.id
                ));
            }
        }
        let next_status = match req.status {
            Some(st) => st,
            None if claimed && prev_status == TaskStatus::Todo => TaskStatus::InProgress,
            None if !claimed
                && req_terminal_res.is_some()
                && !matches!(prev_status, TaskStatus::Archived | TaskStatus::Cancelled)
                && (prev_status == TaskStatus::Blocked
                    || actor_can_auto_close_terminal_resolution(
                        store,
                        cfg,
                        &cur,
                        caller.principal.as_str(),
                        cur_owner.as_deref(),
                    )?) =>
            {
                TaskStatus::Done
            }
            None => prev_status,
        };

        if has_open_decision(&cur.body) {
            if matches!(next_status, TaskStatus::Archived | TaskStatus::Cancelled) {
                obj.remove("decision");
            } else if next_status != TaskStatus::NeedsDecision {
                return Err(format!(
                    "task '{}' has an open decision; call task_decide(action='resolve') before transitioning to '{}'",
                    cur.id,
                    next_status.as_str()
                ));
            }
        }

        let mut cached_can_reset_park: Option<bool> = None;
        let mut can_reset_park = || -> Result<bool, String> {
            if let Some(allowed) = cached_can_reset_park {
                return Ok(allowed);
            }
            let allowed = actor_can_auto_close_terminal_resolution(
                store,
                cfg,
                &cur,
                caller.principal.as_str(),
                cur_owner.as_deref(),
            )?;
            cached_can_reset_park = Some(allowed);
            Ok(allowed)
        };

        let mut new_tags = if let Some(ref raw_tags) = req.tags {
            let mut owned_prefixes = store.mutable_tag_prefixes();
            if store.is_remote_rpc() {
                if let Some(node) = store.node_get(POLICY_PROTECTED_WRITES)?.filter(|n| !n.deleted)
                {
                    let doc: PolicyProtectedWritesDoc = serde_json::from_value(node.body)
                        .map_err(|e| format!("invalid {POLICY_PROTECTED_WRITES}: {e}"))?;
                    if doc.replace_defaults {
                        owned_prefixes = doc.mutable_tag_prefixes;
                    } else {
                        for p in doc.mutable_tag_prefixes {
                            if !owned_prefixes.contains(&p) {
                                owned_prefixes.push(p);
                            }
                        }
                    }
                }
            }
            let mut base: Vec<String> = cur
                .tags
                .iter()
                .filter(|t| {
                    let is_external_owned = owned_prefixes.iter().any(|p| {
                        !p.is_empty()
                            && t.get(..p.len()).is_some_and(|tp| tp.eq_ignore_ascii_case(p))
                    });
                    (is_managed_task_tag(t) || is_external_owned)
                        && !t
                            .get(..TAG_PREFIX_STATUS.len())
                            .is_some_and(|p| p.eq_ignore_ascii_case(TAG_PREFIX_STATUS))
                })
                .cloned()
                .collect();
            if !base.iter().any(|t| t.eq_ignore_ascii_case(TAG_TASK)) {
                base.push(TAG_TASK.to_string());
            }
            for ut in strip_managed_caller_tags_for_store(None, raw_tags)? {
                if !base.contains(&ut) {
                    base.push(ut);
                }
            }
            for protected in [TAG_PARKED, TAG_CIRCUIT_OPEN] {
                if has_tag(&cur.tags, protected)
                    && !has_tag(&base, protected)
                    && !can_reset_park()?
                {
                    base.push(protected.to_string());
                }
            }
            base
        } else {
            cur.tags.clone()
        };
        for at in strip_managed_caller_tags_for_store(None, &req.add_tags)? {
            if !new_tags.contains(&at) {
                new_tags.push(at);
            }
        }
        let mut requested_circuit_reset = false;
        for rt in strip_managed_caller_tags_for_store(None, &req.remove_tags)? {
            let is_circuit = rt.eq_ignore_ascii_case(TAG_CIRCUIT_OPEN);
            let is_park = rt.eq_ignore_ascii_case(TAG_PARKED);
            if is_circuit {
                requested_circuit_reset = true;
            }
            if (is_park || is_circuit) && has_tag(&new_tags, &rt) && !can_reset_park()? {
                continue;
            }
            new_tags.retain(|t| t != &rt);
        }

        if let Some(ref ch) = req.channel {
            new_tags.retain(|t| !t.starts_with(TAG_PREFIX_CHANNEL));
            let trimmed = ch.trim().trim_start_matches('#').trim();
            if trimmed.is_empty() {
                obj.remove("channel");
            } else {
                let lc = trimmed.to_ascii_lowercase();
                obj.insert("channel".into(), json!(lc));
                new_tags.push(format!("{TAG_PREFIX_CHANNEL}{lc}"));
            }
        }

        if let Some(p) = req.priority {
            let vp = validate_priority(Some(p))?;
            new_tags.retain(|t| !t.starts_with(TAG_PREFIX_PRIORITY));
            new_tags.push(format!("{TAG_PREFIX_PRIORITY}{vp}"));
            obj.insert("priority".into(), json!(vp));
        }

        if let Some(ref raw_model) = req.model {
            new_tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_WL_MODEL));
            let trimmed = raw_model.trim();
            if trimmed.is_empty() {
                obj.remove("model");
            } else {
                let (clean_model, wl_tag) = model_to_wl_tag(trimmed)?;
                new_tags.push(wl_tag);
                obj.insert("model".into(), json!(clean_model));
            }
        }

        if let Some(ref raw_tid) = req.thread_id {
            let trimmed = raw_tid.trim();
            if trimmed.is_empty() {
                obj.remove("thread_id");
            } else {
                obj.insert("thread_id".into(), json!(validate_task_id(trimmed)?));
            }
        }

        let prev_parked_reason = cur
            .body
            .get("parked_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut new_or_changed_parked_reason: Option<String> = None;
        let normalized_submitted = req
            .submitted_change
            .as_ref()
            .map(|sc| normalize_change_value("submitted_change", sc))
            .transpose()?;
        let submitted_set = matches!(normalized_submitted, Some(Some(_)));
        if let Some(ref raw_pr) = req.parked_reason {
            let trimmed = raw_pr.trim();
            if trimmed.is_empty() {
                if (prev_parked_reason.is_some() || has_tag(&new_tags, TAG_PARKED))
                    && can_reset_park()?
                {
                    obj.remove("parked_reason");
                    new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
                } else if prev_parked_reason.is_none() && !has_tag(&new_tags, TAG_PARKED) {
                    obj.remove("parked_reason");
                }
            } else {
                let clean_pr = clean_single_line("parked_reason", trimmed, MAX_TASK_SUMMARY_CHARS)?;
                if prev_parked_reason.as_deref() != Some(clean_pr.as_str()) {
                    new_or_changed_parked_reason = Some(clean_pr.clone());
                }
                obj.insert("parked_reason".into(), json!(clean_pr));
                if !has_tag(&new_tags, TAG_PARKED) {
                    new_tags.push(TAG_PARKED.to_string());
                }
            }
        } else if submitted_set {
            obj.remove("parked_reason");
            new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
        }

        new_tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS));
        new_tags.push(next_status.tag().to_string());
        new_tags.sort();
        new_tags.dedup();

        if let Some(ref raw_title) = req.title {
            obj.insert(
                "title".into(),
                json!(clean_single_line("title", raw_title, MAX_TASK_TITLE_CHARS)?),
            );
        }
        if let Some(ref raw_sum) = req.summary {
            let s = clean_multiline("summary", raw_sum, MAX_TASK_SUMMARY_CHARS)?;
            if s.is_empty() {
                obj.remove("summary");
            } else {
                obj.insert("summary".into(), json!(s));
            }
        }
        if let Some(ref raw_desc) = req.description {
            let d = clean_multiline("description", raw_desc, MAX_TASK_DESCRIPTION_CHARS)?;
            if d.is_empty() {
                obj.remove("description");
            } else {
                obj.insert("description".into(), json!(d));
            }
        }
        if !claimed {
            if let Some(ref o) = req.owner {
                let trimmed = o.trim();
                let next_owner = (!trimmed.is_empty()).then_some(trimmed);
                let owner_changed = next_owner != cur_owner.as_deref();
                if owner_changed {
                    if let Some(ref co) = cur_owner {
                        if co != caller.principal.as_str() {
                            let claimed_by =
                                cur.body.get("self_claimed_by").and_then(Value::as_str);
                            let claimed_at =
                                cur.body.get("self_claimed_at_ms").and_then(Value::as_i64);
                            if let (Some(cb), Some(at_ms)) = (claimed_by, claimed_at) {
                                let age_ms = now_ms.saturating_sub(at_ms);
                                if cb == co
                                    && age_ms <= crate::types::SELF_CLAIM_GRACE_MS
                                    && req.force != Some(true)
                                {
                                    return Err(format!(
                                        "PreconditionFailed: task '{}' was self-claimed by '{co}' {}ms ago (within 60s self-claim grace window; pass force=true to override)",
                                        cur.id, age_ms
                                    ));
                                }
                            }
                        }
                    }
                    obj.remove("self_claimed_by");
                    obj.remove("self_claimed_at_ms");
                }
                if trimmed.is_empty() {
                    obj.remove("owner");
                } else {
                    let canon_o = resolve_task_actor_handle(store, trimmed)?.as_str();
                    obj.insert("owner".into(), json!(canon_o));
                }
            }
        }
        if next_status == TaskStatus::InProgress && prev_status != TaskStatus::InProgress {
            obj.insert("in_progress_at_ms".into(), json!(now_ms));
        } else if next_status != TaskStatus::InProgress && prev_status == TaskStatus::InProgress {
            obj.remove("in_progress_at_ms");
        }
        if let Some(ref acc) = req.acceptance {
            let cleaned = validate_acceptance(acc)?;
            if cleaned.is_empty() {
                obj.remove("acceptance");
            } else {
                obj.insert("acceptance".into(), json!(cleaned));
            }
        }
        if let Some(ref checks) = req.checks {
            let cleaned = validate_checks(checks)?;
            if cleaned.is_empty() {
                obj.remove("checks");
            } else {
                obj.insert("checks".into(), json!(cleaned));
            }
        }
        if let Some(ref stp) = req.steps {
            let cleaned = validate_steps(stp)?;
            if cleaned.is_empty() {
                obj.remove("steps");
            } else {
                obj.insert("steps".into(), json!(cleaned));
            }
        }
        if let Some(ref af) = req.active_form {
            let trimmed = af.trim();
            if trimmed.is_empty() {
                obj.remove("active_form");
                obj.remove("active_form_at_ms");
            } else {
                obj.insert(
                    "active_form".into(),
                    json!(clean_single_line("active_form", trimmed, MAX_ACTIVE_FORM_CHARS)?),
                );
                obj.insert("active_form_at_ms".into(), json!(now_ms));
            }
        }
        if next_status.is_terminal() {
            obj.remove("active_form");
            obj.remove("active_form_at_ms");
        }
        if req.external_hold.is_some() && req.clear_external_hold == Some(true) {
            return Err(
                "Validation: cannot set both external_hold and clear_external_hold=true".into(),
            );
        }
        if let Some(ref raw_hold) = req.external_hold {
            if next_status.is_terminal() {
                return Err(format!(
                    "Validation: cannot set external_hold on terminal task '{}' (status '{}')",
                    cur.id,
                    next_status.as_str()
                ));
            }
            let cur_circuit_open = has_tag(&cur.tags, TAG_CIRCUIT_OPEN)
                || cur.body.get("circuit_open").and_then(Value::as_bool) == Some(true);
            let cur_failure_parked = cur_circuit_open
                || crate::projection::is_failure_parked_task(
                    &cur,
                    &crate::projection::WorkHoldSignals::default(),
                );
            if cur_failure_parked && !can_reset_park()? {
                return Err(format!(
                    "PermissionDenied: caller '{}' cannot place external_hold on circuit-open or failure-parked task '{}'",
                    caller.principal.as_str(),
                    cur.id
                ));
            }
            let validated = validate_external_hold(raw_hold, now_ms)?;
            obj.insert(
                "external_hold".into(),
                serde_json::to_value(&validated).map_err(|e| e.to_string())?,
            );
            // External holds are non-expiring; drop any stale expiring snooze unless the caller
            // explicitly supplied `deferred_until_ms` in the same request.
            if req.deferred_until_ms.is_none() {
                obj.remove("deferred_until_ms");
                obj.remove("deferred_at_ms");
            }
        } else if req.clear_external_hold == Some(true)
            || next_status.is_terminal()
            || (prev_status == TaskStatus::Blocked
                && !matches!(next_status, TaskStatus::Blocked | TaskStatus::NeedsDecision))
            || (prev_status != TaskStatus::InProgress && next_status == TaskStatus::InProgress)
        {
            obj.remove("external_hold");
        }
        if let Some(until_ms) = req.deferred_until_ms {
            if until_ms <= 0 {
                obj.remove("deferred_until_ms");
                obj.remove("deferred_at_ms");
            } else {
                obj.insert("deferred_until_ms".into(), json!(until_ms));
                obj.insert("deferred_at_ms".into(), json!(now_ms));
            }
        }
        if let Some(ref fs) = req.file_scopes {
            if fs.is_empty() {
                obj.remove("file_scopes");
            } else {
                obj.insert("file_scopes".into(), json!(fs));
            }
        }
        let mut pending_change_changed = false;
        if let Some(ref pc) = req.pending_change {
            let prev_pending_change = obj
                .get("pending_change")
                .or_else(|| obj.get("pending_cl"))
                .cloned();
            obj.remove("pending_cl");
            match normalize_change_value("pending_change", pc)? {
                None => {
                    obj.remove("pending_change");
                    pending_change_changed = true;
                }
                Some(v) => {
                    if prev_pending_change.as_ref() != Some(&v) {
                        pending_change_changed = true;
                    }
                    obj.insert("pending_change".into(), v);
                }
            }
        }
        if let Some(sc) = normalized_submitted {
            obj.remove("submitted_cl");
            match sc {
                None => {
                    obj.remove("submitted_change");
                }
                Some(v) => {
                    obj.insert("submitted_change".into(), v);
                }
            }
        }
        if req.verified_receipt.is_some() && req.clear_verified_receipt == Some(true) {
            return Err(
                "Validation: cannot set both verified_receipt and clear_verified_receipt=true"
                    .into(),
            );
        }
        if let Some(ref receipt) = req.verified_receipt {
            let validated = crate::types::validate_verified_receipt(receipt, now_ms)?;
            obj.remove("verify_receipt");
            obj.insert(
                "verified_receipt".into(),
                serde_json::to_value(&validated).map_err(|e| e.to_string())?,
            );
        } else if req.clear_verified_receipt == Some(true) || pending_change_changed {
            obj.remove("verified_receipt");
            obj.remove("verify_receipt");
        }
        let cleaned_reviewers: Option<(Vec<String>, Vec<Handle>)> = match req.reviewers.as_ref() {
            Some(raw_revs) => {
                let revs = clean_reviewer_list(raw_revs);
                let handles: Vec<Handle> = revs
                    .iter()
                    .map(|r| resolve_task_actor_handle(store, r))
                    .collect::<Result<_, _>>()?;
                let revs: Vec<String> = handles.iter().map(Handle::as_str).collect();
                if revs.is_empty() {
                    obj.remove("reviewers");
                } else {
                    obj.insert("reviewers".into(), json!(revs));
                }
                Some((revs, handles))
            }
            None => None,
        };
        if let Some(ra) = req.required_approvals {
            obj.insert("required_approvals".into(), json!(ra));
        }
        if let Some(res_val) = req.resolution {
            obj.insert("resolution".into(), json!(res_val));
        } else if req.clear_resolution == Some(true) {
            obj.remove("resolution");
        }
        if let Some(om) = req
            .origin_message_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let clean_om =
                validate_origin_message_in_store(store, "origin_message_id", om, Some(&cur.id))?;
            if !obj.contains_key("origin_message_id") {
                obj.insert("origin_message_id".into(), json!(clean_om));
                if !obj.contains_key("origin_thread_id") {
                    if let Some(otid) = resolve_origin_thread_id(store, &clean_om)? {
                        obj.insert("origin_thread_id".into(), json!(otid));
                    }
                }
            }
        }
        if !req.add_origins.is_empty() && !req.remove_origins.is_empty() {
            let remove_set: BTreeSet<String> = req
                .remove_origins
                .iter()
                .map(|r| r.trim().strip_prefix("node:").unwrap_or(r.trim()).trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            for ao in &req.add_origins {
                let clean = ao.trim().strip_prefix("node:").unwrap_or(ao.trim()).trim();
                if remove_set.contains(clean) {
                    return Err(format!(
                        "origin '{clean}' cannot appear in both add_origins and remove_origins"
                    ));
                }
            }
        }
        for ao in &req.add_origins {
            let t = ao.trim();
            if !t.is_empty() && (!t.contains(':') || t.starts_with("node:")) {
                validate_origin_message_in_store(store, "add_origins", t, Some(&cur.id))?;
            }
        }
        if !req.add_origins.is_empty()
            || !req.remove_origins.is_empty()
            || req.origin_message_id.as_deref().is_some_and(|s| !s.trim().is_empty())
        {
            let mut cur_origs: Vec<String> = obj
                .get("origins")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            if cur_origs.is_empty() {
                for e in store.edge_list_kind(Some(&cur.id), None, Some(EDGE_KIND_DERIVED_FROM))? {
                    let id = parse_node_handle(&e.dst).unwrap_or(e.dst.as_str()).to_string();
                    if !cur_origs.contains(&id) {
                        cur_origs.push(id);
                    }
                }
            }
            if let Some(om) = req.origin_message_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let clean = om.strip_prefix("node:").unwrap_or(om).trim().to_string();
                if !clean.is_empty() && !cur_origs.contains(&clean) {
                    cur_origs.push(clean);
                }
            }
            for ao in &req.add_origins {
                let t = ao.trim();
                let clean = t.strip_prefix("node:").unwrap_or(t).trim().to_string();
                if !clean.is_empty() && !cur_origs.contains(&clean) {
                    cur_origs.push(clean);
                }
            }
            for ro in &req.remove_origins {
                let t = ro.trim();
                let clean = t.strip_prefix("node:").unwrap_or(t).trim();
                if !clean.is_empty() {
                    cur_origs.retain(|x| x != clean);
                }
            }
            if cur_origs.is_empty() {
                obj.remove("origins");
                obj.remove("origin_message_id");
                obj.remove("origin_thread_id");
            } else {
                let head = cur_origs[0].clone();
                let cur_om = obj.get("origin_message_id").and_then(Value::as_str).map(str::to_string);
                let next_om = match cur_om {
                    Some(ref existing) if cur_origs.contains(existing) => existing.clone(),
                    _ => head,
                };
                obj.insert("origins".into(), json!(cur_origs));
                obj.insert("origin_message_id".into(), json!(next_om.clone()));
                if let Some(otid) = resolve_origin_thread_id(store, &next_om)? {
                    obj.insert("origin_thread_id".into(), json!(otid));
                } else {
                    obj.remove("origin_thread_id");
                }
            }
        }
        if let Some(ref desired) = superseded_by_update {
            match desired {
                Some(target) => {
                    obj.insert("superseded_by".into(), json!(target));
                }
                None => {
                    obj.remove("superseded_by");
                }
            }
        }
        let prev_resolution = cur
            .body
            .get("resolution")
            .and_then(Value::as_str)
            .and_then(TaskResolution::parse);
        let effective_resolution = obj
            .get("resolution")
            .and_then(Value::as_str)
            .and_then(TaskResolution::parse);
        let effective_superseded_by = obj
            .get("superseded_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| parse_node_handle(s).unwrap_or(s).to_string());
        let terminal_done_close = next_status == TaskStatus::Done
            && effective_resolution.is_some_and(TaskResolution::is_terminal_done);
        if terminal_done_close
            && req
                .parked_reason
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            let res = effective_resolution.unwrap_or(TaskResolution::Superseded);
            return Err(format!(
                "cannot set parked_reason when closing task '{}' as status:done with resolution '{}'",
                cur.id,
                res.as_str()
            ));
        }
        let tag_in = |list: &[String], want: &str| {
            list.iter().any(|t| t.trim().eq_ignore_ascii_case(want))
        };
        let explicit_park_reason_set =
            req.parked_reason.as_deref().is_some_and(|s| !s.trim().is_empty());
        let explicit_park_reason_clear =
            req.parked_reason.as_deref().is_some_and(|s| s.trim().is_empty());
        let explicit_add_park = tag_in(&req.add_tags, TAG_PARKED)
            || req.tags.as_ref().is_some_and(|ts| tag_in(ts, TAG_PARKED));
        let explicit_add_circuit = tag_in(&req.add_tags, TAG_CIRCUIT_OPEN)
            || req.tags.as_ref().is_some_and(|ts| tag_in(ts, TAG_CIRCUIT_OPEN));
        let explicit_remove_park = tag_in(&req.remove_tags, TAG_PARKED);
        let explicit_remove_circuit =
            requested_circuit_reset || tag_in(&req.remove_tags, TAG_CIRCUIT_OPEN);
        let explicit_park_requested = explicit_park_reason_set
            || explicit_add_park
            || explicit_add_circuit
            || (next_status == TaskStatus::Blocked
                && req.blocked_kind == Some(BlockedKind::Parked));
        let caller_may_reset_park = (explicit_park_reason_clear
            || explicit_remove_park
            || explicit_remove_circuit
            || (!explicit_park_requested
                && (req.status == Some(TaskStatus::Todo)
                    || (prev_status == TaskStatus::Blocked
                        && req.status == Some(TaskStatus::InProgress)))))
            && can_reset_park()?;
        let active_unpark = caller_may_reset_park
            && !explicit_park_requested
            && (req.status == Some(TaskStatus::Todo)
                || (prev_status == TaskStatus::Blocked
                    && req.status == Some(TaskStatus::InProgress))
                || (matches!(
                    req.status,
                    Some(TaskStatus::InProgress | TaskStatus::InReview | TaskStatus::Approved)
                ) && (explicit_park_reason_clear
                    || explicit_remove_park
                    || explicit_remove_circuit)));
        let clear_park = caller_may_reset_park
            && !explicit_park_reason_set
            && !explicit_add_park
            && (active_unpark || explicit_park_reason_clear || explicit_remove_park);
        let clear_circuit = caller_may_reset_park
            && !explicit_add_circuit
            && (active_unpark
                || explicit_remove_circuit
                || explicit_remove_park
                || explicit_park_reason_clear);
        let reset_retry_requested = caller_may_reset_park
            && !explicit_park_requested
            && (active_unpark
                || explicit_remove_circuit
                || explicit_remove_park
                || explicit_park_reason_clear);

        let clearing_superseded_tag = effective_resolution != Some(TaskResolution::Superseded)
            && effective_superseded_by.is_none()
            && (matches!(superseded_by_update, Some(None))
                || (prev_resolution == Some(TaskResolution::Superseded)
                    && (req.resolution.is_some() || req.clear_resolution == Some(true))));
        if terminal_done_close
            || clearing_superseded_tag
            || clear_park
            || clear_circuit
            || reset_retry_requested
        {
            let pinned = pinned_tags_for_caller(
                store,
                &cur.id,
                caller.principal.as_str(),
                &cur.tags,
                &[TAG_PARKED, TAG_CIRCUIT_OPEN, TAG_SUPERSEDED],
            );
            if terminal_done_close {
                if req.parked_reason.is_some() {
                    obj.remove("parked_stage");
                    obj.remove("parked");
                } else if !pinned.contains(TAG_PARKED) {
                    new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
                    obj.remove("parked");
                    obj.remove("parked_reason");
                    obj.remove("parked_stage");
                }
                if !pinned.contains(TAG_CIRCUIT_OPEN) {
                    new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_CIRCUIT_OPEN));
                    obj.remove("circuit_open");
                }
                obj.remove("needs_redispatch");
                obj.remove("active_form_at_ms");
            } else {
                if clear_park && !pinned.contains(TAG_PARKED) {
                    new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
                    obj.remove("parked");
                    obj.remove("parked_reason");
                    obj.remove("parked_stage");
                    if req.blocked_kind.is_none()
                        && obj.get("blocked_kind").and_then(Value::as_str)
                            == Some(BlockedKind::Parked.as_str())
                    {
                        obj.remove("blocked_kind");
                    }
                }
                if clear_circuit && !pinned.contains(TAG_CIRCUIT_OPEN) {
                    new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_CIRCUIT_OPEN));
                    obj.remove("circuit_open");
                }
                if reset_retry_requested
                    && !next_status.is_terminal()
                    && next_status != TaskStatus::Blocked
                    && !has_tag(&new_tags, TAG_PARKED)
                    && !has_tag(&new_tags, TAG_CIRCUIT_OPEN)
                {
                    for key in [
                        "parked",
                        "circuit_open",
                        "circuit_opened_at_ms",
                        "parked_stage",
                        "parked_reason",
                        "consecutive_failures",
                        "submit_consecutive_failures",
                        "submit_next_retry_at_ms",
                        "canary_failures",
                        "next_canary_retry_at_ms",
                        "last_dispatch_deferred",
                        "last_canary_deferred",
                        "dispatch_attempts",
                        "needs_redispatch",
                    ] {
                        obj.remove(key);
                    }
                    let prev_reset = cur
                        .body
                        .get("circuit_reset_at_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let next_reset = now_ms.max(prev_reset.saturating_add(1)).max(1);
                    obj.insert("circuit_reset_at_ms".into(), json!(next_reset));
                }
            }
            if clearing_superseded_tag && !pinned.contains(TAG_SUPERSEDED) {
                new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_SUPERSEDED));
            }
        }
        if next_status.is_terminal()
            && (effective_resolution == Some(TaskResolution::Superseded)
                || effective_superseded_by.is_some())
            && !has_tag(&new_tags, TAG_SUPERSEDED)
        {
            new_tags.push(TAG_SUPERSEDED.to_string());
        }
        new_tags.sort();
        new_tags.dedup();
        obj.insert("status".into(), json!(next_status.as_str()));
        obj.insert("updated_at_ms".into(), json!(now_ms));
        if prev_status != next_status {
            obj.insert("stage_entered_ms".into(), json!(now_ms));
            if next_status == TaskStatus::Done {
                obj.insert("completed_at_ms".into(), json!(now_ms));
            } else if prev_status == TaskStatus::Done {
                obj.remove("completed_at_ms");
            }
        }

        let prev_blocked_reason = cur
            .body
            .get("blocked_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let prev_blocked_kind = blocked_kind_of(&cur);
        let embedded_inbox_id = obj
            .get("decision")
            .and_then(|d| d.get("inbox_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let explicit_decision_id =
            req.decision_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let mut linked_decision: Option<lifecycle::LinkedOpenDecision> = None;
        let mut new_or_changed_blocked_reason: Option<String> = None;
        if next_status == TaskStatus::Blocked {
            if let Some(bk) = req.blocked_kind {
                if bk == BlockedKind::Owner {
                    linked_decision = Some(lifecycle::resolve_open_canonical_decision(
                        store,
                        &cur.id,
                        embedded_inbox_id.as_deref(),
                        explicit_decision_id,
                    )?);
                }
                obj.insert("blocked_kind".into(), json!(bk));
            } else if !obj.contains_key("blocked_kind") {
                let default_bk = if obj.get("external_hold").is_some_and(|v| !v.is_null()) {
                    BlockedKind::External
                } else if req
                    .depends_on
                    .as_ref()
                    .is_some_and(|d| d.iter().any(|s| !s.trim().is_empty()))
                {
                    BlockedKind::Dependency
                } else if has_tag(&new_tags, TAG_PARKED) {
                    BlockedKind::Parked
                } else if explicit_decision_id.is_some() {
                    linked_decision = Some(lifecycle::resolve_open_canonical_decision(
                        store,
                        &cur.id,
                        embedded_inbox_id.as_deref(),
                        explicit_decision_id,
                    )?);
                    BlockedKind::Owner
                } else if let Some((id, version)) = lifecycle::find_linked_open_canonical_decision(
                    store,
                    &cur.id,
                    embedded_inbox_id.as_deref(),
                    None,
                )? {
                    linked_decision =
                        Some(lifecycle::LinkedOpenDecision { id, version, add_edge: false });
                    BlockedKind::Owner
                } else {
                    BlockedKind::External
                };
                obj.insert("blocked_kind".into(), json!(default_bk));
            } else if prev_status != TaskStatus::Blocked
                && prev_blocked_kind == Some(BlockedKind::Owner)
            {
                linked_decision = Some(lifecycle::resolve_open_canonical_decision(
                    store,
                    &cur.id,
                    embedded_inbox_id.as_deref(),
                    explicit_decision_id,
                )?);
            }
            if let Some(ref br) = req.blocked_reason {
                let trimmed = br.trim();
                if trimmed.is_empty() {
                    obj.remove("blocked_reason");
                } else {
                    let clean_br = clean_single_line("blocked_reason", trimmed, MAX_TASK_SUMMARY_CHARS)?;
                    if prev_blocked_reason.as_deref() != Some(clean_br.as_str()) {
                        new_or_changed_blocked_reason = Some(clean_br.clone());
                    }
                    obj.insert("blocked_reason".into(), json!(clean_br));
                }
            }
        } else {
            obj.remove("blocked_kind");
            obj.remove("blocked_reason");
        }
        if linked_decision.is_none() && explicit_decision_id.is_some() {
            linked_decision = Some(lifecycle::resolve_open_canonical_decision(
                store,
                &cur.id,
                embedded_inbox_id.as_deref(),
                explicit_decision_id,
            )?);
        }

        // Compute `depends_on` edge delta when `req.depends_on` is supplied, and enforce fail-closed
        // rejection of prose-only `task-*` refs in `parked_reason` / `blocked_reason` (`post-133833`).
        let mut added_deps: Vec<String> = Vec::new();
        let mut removed_deps: BTreeSet<String> = BTreeSet::new();
        let existing_direct_deps: BTreeSet<String> = store
            .edge_list_kind(Some(&cur.id), None, Some(EDGE_KIND_DEPENDS_ON))?
            .into_iter()
            .filter_map(|e| parse_node_handle(&e.dst).map(str::to_string))
            .collect();
        if let Some(ref raw_deps) = req.depends_on {
            let next_deps = clean_depends_on_list(raw_deps)?;
            let next_set: BTreeSet<String> = next_deps.iter().cloned().collect();
            for old in &existing_direct_deps {
                if !next_set.contains(old) {
                    removed_deps.insert(old.clone());
                }
            }
            for nd in next_deps {
                if !existing_direct_deps.contains(&nd) {
                    added_deps.push(nd);
                }
            }
            if !added_deps.is_empty() {
                validate_added_depends_on_in_store(store, &cur.id, &added_deps, &removed_deps)?;
            }
        }

        let active_parked_after = obj
            .get("parked_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let active_blocked_after = obj
            .get("blocked_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let need_reason_check = new_or_changed_parked_reason.is_some()
            || new_or_changed_blocked_reason.is_some()
            || (!removed_deps.is_empty()
                && (active_parked_after.is_some() || active_blocked_after.is_some()));
        if need_reason_check {
            let mut effective_prereqs = direct_prereqs_in_store(store, &cur.id)?;
            for rem in &removed_deps {
                effective_prereqs.remove(rem);
            }
            effective_prereqs.extend(added_deps.iter().cloned());
            let direct_parent = store
                .edge_list_kind(Some(&cur.id), None, Some(EDGE_KIND_SUBTASK_OF))?
                .into_iter()
                .find_map(|e| parse_node_handle(&e.dst).map(str::to_string));
            effective_prereqs.extend(ancestor_prereqs_in_store(store, direct_parent.as_deref())?);
            if let Some(ref pr) = new_or_changed_parked_reason {
                validate_reason_task_deps(&cur.id, "parked_reason", pr, &effective_prereqs)?;
            } else if !removed_deps.is_empty() {
                if let Some(ref pr) = active_parked_after {
                    validate_reason_task_deps(&cur.id, "parked_reason", pr, &effective_prereqs)?;
                }
            }
            if let Some(ref br) = new_or_changed_blocked_reason {
                validate_reason_task_deps(&cur.id, "blocked_reason", br, &effective_prereqs)?;
            } else if !removed_deps.is_empty() {
                if let Some(ref br) = active_blocked_after {
                    validate_reason_task_deps(&cur.id, "blocked_reason", br, &effective_prereqs)?;
                }
            }
            if next_status == TaskStatus::Blocked
                && !effective_prereqs.is_empty()
                && !explicit_add_park
                && !explicit_add_circuit
                && matches!(req.blocked_kind, None | Some(BlockedKind::Dependency))
                && !has_tag(&new_tags, TAG_CIRCUIT_OPEN)
                && !has_tag(&new_tags, crate::types::TAG_MANUAL)
                && obj.get("circuit_open").and_then(Value::as_bool) != Some(true)
                && obj
                    .get("parked_stage")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                && new_or_changed_parked_reason
                    .as_deref()
                    .is_some_and(crate::types::is_pure_dependency_sequencing_reason)
            {
                let may_demote_park = (!has_tag(&cur.tags, TAG_PARKED) && prev_parked_reason.is_none())
                    || (can_reset_park()?
                        && pinned_tags_for_caller(
                            store,
                            &cur.id,
                            caller.principal.as_str(),
                            &cur.tags,
                            &[TAG_PARKED],
                        )
                        .is_empty());
                if may_demote_park {
                    if let Some(pr) = new_or_changed_parked_reason.take() {
                        obj.remove("parked_reason");
                        obj.remove("parked");
                        new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
                        if active_blocked_after.is_none() {
                            obj.insert("blocked_reason".into(), json!(pr));
                        }
                        if req.blocked_kind.is_none() {
                            obj.insert("blocked_kind".into(), json!(BlockedKind::Dependency));
                        }
                    }
                }
            }
        }

        let next_owner = obj
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let owner_mutated = claimed || req.owner.is_some();

        let quiet_step_update = req.title.is_none()
            && req.summary.is_none()
            && req.description.is_none()
            && req.status.is_none()
            && !claimed
            && req.priority.is_none()
            && req.owner.is_none()
            && req.channel.is_none()
            && req.thread_id.is_none()
            && req.model.is_none()
            && req.tags.is_none()
            && req.add_tags.is_empty()
            && req.remove_tags.is_empty()
            && req.depends_on.is_none()
            && req.acceptance.is_none()
            && req.checks.is_none()
            && req.blocked_kind.is_none()
            && req.blocked_reason.is_none()
            && req.decision_id.is_none()
            && req.parked_reason.is_none()
            && req.external_hold.is_none()
            && req.clear_external_hold != Some(true)
            && req.resolution.is_none()
            && req.clear_resolution != Some(true)
            && req.superseded_by.is_none()
            && req.origin_message_id.is_none()
            && req.add_origins.is_empty()
            && req.remove_origins.is_empty()
            && req.file_scopes.is_none()
            && req.pending_change.is_none()
            && req.submitted_change.is_none()
            && req.verified_receipt.is_none()
            && req.clear_verified_receipt != Some(true)
            && req.reviewers.is_none()
            && req.required_approvals.is_none()
            && req.deferred_until_ms.is_none()
            && req.comment.is_none()
            && (req.active_form.is_some() || req.steps.is_some());

        let actor = caller.principal.as_str();
        let mut preconditions = vec![Precondition::NodeVersion {
            id: cur.id.clone(),
            expected: expected_ver,
        }];
        let mut ops = Vec::new();
        if !added_deps.is_empty() || !removed_deps.is_empty() {
            let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
            let (ep_pre, ep_op, _) = build_dag_epoch_bump(epoch_node.as_ref(), actor, now_ms);
            preconditions.push(ep_pre);
            ops.push(ep_op);
        }
        ops.push(CommitOp::PutNode {
            id: Some(cur.id.clone()),
            tags: new_tags.clone(),
            owner: OMITTED_ACTOR.to_string(),
            body: body.clone(),
        });
        if let Some(ld) = linked_decision {
            preconditions.push(Precondition::NodeVersion {
                id: ld.id.clone(),
                expected: ld.version,
            });
            if ld.add_edge {
                ops.push(CommitOp::PutEdge {
                    actor: actor.to_string(),
                    src: ld.id,
                    dst: Handle::Node(cur.id.clone()),
                    kind: Some(lifecycle::EDGE_KIND_INBOX_FOR.into()),
                });
            }
        }

        // Sync canonical `assigned_to` and caller-owned `working_on` typed edges.
        if owner_mutated {
            let want_owner_handle = next_owner
                .as_deref()
                .map(|o| resolve_task_actor_handle(store, o))
                .transpose()?;
            let want_dst = want_owner_handle.as_ref().map(Handle::as_str);
            let existing_assigned =
                store.edge_list_kind(Some(&cur.id), None, Some(EDGE_KIND_ASSIGNED_TO))?;
            let mut already_present = false;
            for edge in existing_assigned {
                if want_dst.as_deref() == Some(edge.dst.as_str()) {
                    already_present = true;
                } else if let Ok(old_dst) = Handle::parse(&edge.dst) {
                    ops.push(CommitOp::DeleteEdge {
                        actor: actor.to_string(),
                        src: cur.id.clone(),
                        dst: old_dst,
                        kind: Some(EDGE_KIND_ASSIGNED_TO.to_string()),
                    });
                }
            }
            let rev_task_dst = Handle::Node(cur.id.clone()).as_str();
            for edge in
                store.edge_list_kind(None, Some(&rev_task_dst), Some(EDGE_KIND_ASSIGNED_TO))?
            {
                if want_dst.as_deref() == Some(edge.src.as_str()) {
                    continue;
                }
                if edge.src == actor {
                    ops.push(CommitOp::DeleteEdge {
                        actor: actor.to_string(),
                        src: edge.src,
                        dst: Handle::Node(cur.id.clone()),
                        kind: Some(EDGE_KIND_ASSIGNED_TO.to_string()),
                    });
                } else {
                    return Err(format!(
                        "PermissionDenied: caller '{actor}' cannot retract reverse assigned_to edge owned by '{}'",
                        edge.src
                    ));
                }
            }
            if let Some(oh) = want_owner_handle {
                if !already_present {
                    ops.push(CommitOp::put_typed_edge::<AssignedToEdge>(
                        actor,
                        cur.id.clone(),
                        oh,
                    )?);
                }
            }
        }
        let next_owner_is_caller = next_owner
            .as_deref()
            .and_then(|o| resolve_task_actor_handle(store, o).ok())
            .is_some_and(|h| h.as_str().eq_ignore_ascii_case(actor));
        let dispatched_worker_is_caller = next_owner.is_none()
            && !owner_mutated
            && body
                .get("dispatched_worker")
                .and_then(Value::as_str)
                .and_then(|w| resolve_task_actor_handle(store, w).ok())
                .is_some_and(|h| h.as_str().eq_ignore_ascii_case(actor));
        let task_handle = Handle::Node(cur.id.clone());
        let task_dst = task_handle.as_str();
        let caller_has_working_on = store
            .edge_list_kind(Some(actor), Some(&task_dst), Some(EDGE_KIND_WORKING_ON))?
            .into_iter()
            .next()
            .is_some();
        if matches!(next_status, TaskStatus::InProgress | TaskStatus::InReview)
            && next_owner_is_caller
        {
            if !caller_has_working_on
                && (owner_mutated
                    || !matches!(prev_status, TaskStatus::InProgress | TaskStatus::InReview)
                    || prev_status != next_status)
            {
                ops.push(CommitOp::put_typed_edge::<WorkingOnEdge>(
                    actor,
                    actor,
                    task_handle.clone(),
                )?);
            }
        } else if caller_has_working_on
            && next_status != TaskStatus::InReview
            && !(next_status == TaskStatus::InProgress && dispatched_worker_is_caller)
        {
            // Keep `working_on` across `in_review` (even if owner is cleared) so `ReviewGate` and
            // `task_review` preserve the self-approval guard, and while `in_progress` for the
            // active `dispatched_worker` when `owner` is unset and unmutated.
            ops.push(CommitOp::DeleteEdge {
                actor: actor.to_string(),
                src: actor.to_string(),
                dst: task_handle.clone(),
                kind: Some(EDGE_KIND_WORKING_ON.to_string()),
            });
        }
        // Opportunistically prune caller's own stale `working_on` edges pointing to other tasks
        // closed by third parties, preserving `in_progress`, `in_review`, and non-task targets.
        for edge in store.edge_list_kind(Some(actor), None, Some(EDGE_KIND_WORKING_ON))? {
            let Some(other_id) = parse_node_handle(&edge.dst) else {
                continue;
            };
            if other_id == cur.id {
                continue;
            }
            let prune = match store.node_get(other_id)? {
                None => true,
                Some(n) if n.deleted => true,
                Some(n) if has_tag(&n.tags, TAG_TASK) => {
                    let ost = status_of_node(&n);
                    !matches!(ost, TaskStatus::InProgress | TaskStatus::InReview)
                }
                Some(_) => false,
            };
            if prune {
                ops.push(CommitOp::DeleteEdge {
                    actor: actor.to_string(),
                    src: actor.to_string(),
                    dst: Handle::Node(other_id.to_string()),
                    kind: Some(EDGE_KIND_WORKING_ON.to_string()),
                });
            }
        }

        // Sync canonical `review_by` typed edges when `reviewers` was supplied.
        if let Some((_, want_handles)) = cleaned_reviewers {
            let want_set: BTreeSet<String> = want_handles.iter().map(Handle::as_str).collect();
            let existing_revs =
                store.edge_list_kind(Some(&cur.id), None, Some(EDGE_KIND_REVIEW_BY))?;
            let mut present_set = BTreeSet::new();
            for edge in existing_revs {
                if want_set.contains(&edge.dst) {
                    present_set.insert(edge.dst);
                } else if let Ok(old_dst) = Handle::parse(&edge.dst) {
                    ops.push(CommitOp::DeleteEdge {
                        actor: actor.to_string(),
                        src: cur.id.clone(),
                        dst: old_dst,
                        kind: Some(EDGE_KIND_REVIEW_BY.to_string()),
                    });
                }
            }
            for edge in
                store.edge_list_kind(None, Some(&task_dst), Some(EDGE_KIND_REVIEW_BY))?
            {
                if want_set.contains(&edge.src) {
                    continue;
                }
                if edge.src == actor {
                    ops.push(CommitOp::DeleteEdge {
                        actor: actor.to_string(),
                        src: edge.src,
                        dst: Handle::Node(cur.id.clone()),
                        kind: Some(EDGE_KIND_REVIEW_BY.to_string()),
                    });
                } else {
                    return Err(format!(
                        "PermissionDenied: caller '{actor}' cannot retract reverse review_by edge owned by '{}'",
                        edge.src
                    ));
                }
            }
            for rh in want_handles {
                if !present_set.contains(&rh.as_str()) {
                    ops.push(CommitOp::put_typed_edge::<ReviewByEdge>(
                        actor,
                        cur.id.clone(),
                        rh,
                    )?);
                }
            }
        }

        // Sync canonical `depends_on` typed edges when `depends_on` was supplied.
        for rem in &removed_deps {
            ops.push(CommitOp::DeleteEdge {
                actor: actor.to_string(),
                src: cur.id.clone(),
                dst: Handle::Node(rem.clone()),
                kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
            });
        }
        for add in &added_deps {
            ops.push(CommitOp::put_typed_edge::<DependsOnEdge>(
                actor,
                cur.id.clone(),
                Handle::Node(add.clone()),
            )?);
        }

        if let Some(ref om) = req.origin_message_id {
            let trimmed = om.trim();
            if !trimmed.is_empty() {
                ops.push(CommitOp::put_typed_edge::<DerivedFromEdge>(
                    actor,
                    cur.id.clone(),
                    parse_handle_or_node(trimmed)?,
                )?);
            }
        }
        for ao in &req.add_origins {
            let trimmed = ao.trim();
            if !trimmed.is_empty() {
                ops.push(CommitOp::put_typed_edge::<DerivedFromEdge>(
                    actor,
                    cur.id.clone(),
                    parse_handle_or_node(trimmed)?,
                )?);
            }
        }
        for ro in &req.remove_origins {
            let trimmed = ro.trim();
            if !trimmed.is_empty() {
                ops.push(CommitOp::DeleteEdge {
                    actor: actor.to_string(),
                    src: cur.id.clone(),
                    dst: parse_handle_or_node(trimmed)?,
                    kind: Some(EDGE_KIND_DERIVED_FROM.to_string()),
                });
            }
        }

        if let Some(ref desired) = superseded_by_update {
            let existing = store.edge_list_kind(
                Some(&cur.id),
                None,
                Some(crate::types::EDGE_KIND_SUPERSEDED_BY),
            )?;
            let mut has_desired = false;
            for edge in existing {
                if desired.is_some() && parse_node_handle(&edge.dst) == desired.as_deref() {
                    has_desired = true;
                } else {
                    ops.push(CommitOp::DeleteEdge {
                        actor: caller.principal.clone(),
                        src: cur.id.clone(),
                        dst: Handle::parse(&edge.dst)?,
                        kind: Some(crate::types::EDGE_KIND_SUPERSEDED_BY.to_string()),
                    });
                }
            }
            if let Some(target) = desired.as_ref().filter(|_| !has_desired) {
                ops.push(CommitOp::put_typed_edge::<crate::schema::SupersededByEdge>(
                    actor,
                    cur.id.clone(),
                    Handle::Node(target.clone()),
                )?);
            }
        }

        let ev_kind = if prev_status == TaskStatus::Done && next_status != TaskStatus::Done {
            EVENT_TASK_REOPENED
        } else if prev_status != TaskStatus::Done && next_status == TaskStatus::Done {
            EVENT_TASK_DONE
        } else {
            EVENT_TASK_UPDATED
        };
        if req.force == Some(true) {
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_TASK_FORCE_OVERRIDE.into(),
                target: cur.id.clone(),
                payload: json!({ "task_id": cur.id }),
                actor: caller.principal.as_str().to_string(),
            });
        }
        let mut ev_payload = json!({
            "task_id": cur.id,
            "prev_status": prev_status.as_str(),
            "status": next_status.as_str(),
            "quiet": quiet_step_update,
            "comment": req.comment,
        });
        if let Some(res) = effective_resolution {
            ev_payload["resolution"] = json!(res.as_str());
        }
        if let Some(ref target) = effective_superseded_by {
            ev_payload["superseded_by"] = json!(target);
        }
        ops.push(CommitOp::EmitEvent {
            kind: ev_kind.into(),
            target: cur.id.clone(),
            payload: ev_payload,
            actor: caller.principal.as_str().to_string(),
        });

        Ok(TaskUpdatePlan {
            task_id: cur.id.clone(),
            expected_version: expected_ver,
            prev_node: cur,
            prev_status,
            next_status,
            claimed,
            quiet_step_update,
            tags: new_tags,
            body,
            preconditions,
            ops,
        })
    }

pub fn update_task_in_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    cfg: &TasksConfig,
    req: TaskUpdateReq,
) -> Result<TaskUpdateResp, String> {
    if caller.principal == "store" {
        return Err("PermissionDenied: reserved principal 'store' cannot invoke task_update".into());
    }
    let plan = plan_update_in_store(store, caller, cfg, &req, store.now_ms())?;
    let res = store
        .commit_as(caller, &plan.preconditions, &plan.ops)
        .map_err(format_commit_err)?;
    let committed = res
        .nodes
        .into_iter()
        .find(|n| n.id == plan.task_id)
        .ok_or_else(|| "missing updated task node".to_string())?;
    let node = if plan.next_status.is_terminal() {
        store.node_get(&plan.task_id)?.unwrap_or(committed)
    } else {
        committed
    };
    let mut task = node_to_task(&node)?;
    hydrate_superseded_by_in_store(store, &mut task)?;
    Ok(TaskUpdateResp { task, node })
}

impl TaskEngine {
    pub fn new(store: Arc<dyn StoreBackend>) -> Self {
        Self { store }
    }

    pub fn get_live_task_node(&self, id: &str) -> Result<Node, String> {
        get_live_task_node_in_store(self.store.as_ref(), id)
    }

    pub fn plan_create(
        &self,
        caller: &Caller,
        req: &TaskCreateReq,
        now_ms: i64,
    ) -> Result<TaskCreatePlan, String> {
        plan_create_in_store(self.store.as_ref(), caller, req, now_ms)
    }

    pub fn create(&self, caller: &Caller, req: TaskCreateReq) -> Result<TaskCreateResp, String> {
        create_task_in_store(self.store.as_ref(), caller, req)
    }

    pub fn review(&self, caller: &Caller, req: TaskReviewReq) -> Result<TaskReviewResp, String> {
        review_task_in_store(self.store.as_ref(), caller, req)
    }

    pub fn plan_update(
        &self,
        caller: &Caller,
        cfg: &TasksConfig,
        req: &TaskUpdateReq,
        now_ms: i64,
    ) -> Result<TaskUpdatePlan, String> {
        plan_update_in_store(self.store.as_ref(), caller, cfg, req, now_ms)
    }

    pub fn update(
        &self,
        caller: &Caller,
        cfg: &TasksConfig,
        req: TaskUpdateReq,
    ) -> Result<TaskUpdateResp, String> {
        update_task_in_store(self.store.as_ref(), caller, cfg, req)
    }

    pub fn get(&self, req: TaskGetReq) -> Result<TaskGetResp, String> {
        let root = self.get_live_task_node(&req.task_id)?;
        let mut task = node_to_task(&root)?;
        hydrate_superseded_by_in_store(self.store.as_ref(), &mut task)?;

        let mut children = Vec::new();
        for e in self.store.edge_list_kind(
            None,
            Some(&Handle::Node(root.id.clone()).as_str()),
            Some(EDGE_KIND_SUBTASK_OF),
        )? {
            if let Some(cn) = self.store.node_get(&e.src)? {
                if !cn.deleted && has_tag(&cn.tags, TAG_TASK) {
                    let mut cv = node_to_task(&cn)?;
                    if cv.status.is_terminal() || has_tag(&cv.tags, TAG_SUPERSEDED) {
                        hydrate_superseded_by_in_store(self.store.as_ref(), &mut cv)?;
                    }
                    children.push(cv);
                }
            }
        }
        children.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));

        let mut ancestors = Vec::new();
        let mut cur_id = root.id.clone();
        let mut seen = BTreeSet::from([cur_id.clone()]);
        for _ in 0..=MAX_TASK_DEPTH {
            let edges =
                self.store
                    .edge_list_kind(Some(&cur_id), None, Some(EDGE_KIND_SUBTASK_OF))?;
            let Some(pe) = edges.into_iter().next() else {
                break;
            };
            let Some(pid) = parse_node_handle(&pe.dst) else {
                break;
            };
            if !seen.insert(pid.to_string()) {
                break;
            }
            if let Some(pn) = self.store.node_get(pid)? {
                if !pn.deleted && has_tag(&pn.tags, TAG_TASK) {
                    ancestors.push(node_to_task(&pn)?);
                    cur_id = pn.id;
                    continue;
                }
            }
            break;
        }

        let depends_on: Vec<String> = self
            .store
            .edge_list_kind(Some(&root.id), None, Some(EDGE_KIND_DEPENDS_ON))?
            .into_iter()
            .filter_map(|e| parse_node_handle(&e.dst).map(str::to_string))
            .collect();
        let relates_to: Vec<String> = self
            .store
            .edge_list_kind(Some(&root.id), None, Some(EDGE_KIND_RELATES_TO))?
            .into_iter()
            .map(|e| e.dst)
            .collect();
        let derived_from: Vec<String> = self
            .store
            .edge_list_kind(Some(&root.id), None, Some(EDGE_KIND_DERIVED_FROM))?
            .into_iter()
            .map(|e| e.dst)
            .collect();

        let readiness = compute_task_readiness(self.store.as_ref(), &root.id)?;
        let mut task = task;
        task.block_category = readiness.block_category;
        let timeline = if req.include_timeline.unwrap_or(false) {
            let limit = req.timeline_limit.unwrap_or(50).clamp(1, 500);
            let mut evs: Vec<StoreEvent> = self
                .store
                .events_since(0, None)?
                .into_iter()
                .filter(|ev| ev.target == root.id)
                .collect();
            if evs.len() > limit {
                evs.drain(..evs.len() - limit);
            }
            evs
        } else {
            Vec::new()
        };

        Ok(TaskGetResp {
            task,
            children,
            ancestors,
            depends_on,
            relates_to,
            derived_from,
            readiness,
            timeline,
        })
    }

    pub fn list(&self, req: TaskListReq) -> Result<TaskListResp, String> {
        let view = req.view.unwrap_or(TaskListView::Global);
        let include_archived =
            req.include_archived.unwrap_or(false) || req.status == Some(TaskStatus::Archived);
        let loaded_all = include_archived
            || matches!(req.status, Some(TaskStatus::Done | TaskStatus::Cancelled))
            || view == TaskListView::Explore;
        let raw_nodes = if loaded_all {
            load_all_tasks(self.store.as_ref())?
        } else {
            load_active_tasks(self.store.as_ref())?
        };

        let subtask_edges = edge_list_kind_or_bounded(
            self.store.as_ref(),
            Some(EDGE_KIND_SUBTASK_OF),
            false,
            || {
                if loaded_all {
                    Ok(raw_nodes.iter().map(|n| n.id.clone()).collect())
                } else {
                    Ok(load_all_tasks(self.store.as_ref())?.into_iter().map(|n| n.id).collect())
                }
            },
        )?;
        let mut parent_by_child: BTreeMap<String, String> = BTreeMap::new();
        let mut children_by_parent: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in subtask_edges {
            if let Some(pid) = parse_node_handle(&e.dst) {
                parent_by_child.insert(e.src.clone(), pid.to_string());
                children_by_parent
                    .entry(pid.to_string())
                    .or_default()
                    .push(e.src);
            }
        }

        let focus_subtree: Option<BTreeSet<String>> = if let Some(ref fid) = req.focus {
            let clean = fid.trim();
            if !clean.is_empty() {
                let mut set = BTreeSet::from([clean.to_string()]);
                let mut q = VecDeque::from([clean.to_string()]);
                while let Some(cur) = q.pop_front() {
                    if let Some(ch) = children_by_parent.get(&cur) {
                        for c in ch {
                            if set.insert(c.clone()) {
                                q.push_back(c.clone());
                            }
                        }
                    }
                }
                Some(set)
            } else {
                None
            }
        } else {
            None
        };

        let q_lower = req
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let tag_filter = req
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let owner_filter = req
            .owner
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let reviewer_filter = req
            .reviewer
            .as_deref()
            .map(str::trim)
            .map(|s| s.trim_start_matches('@').trim())
            .filter(|s| !s.is_empty());
        let reviewer_edge_tasks: Option<BTreeSet<String>> = if let Some(rf) = reviewer_filter {
            let mut ids = BTreeSet::new();
            if let Ok(handle) = resolve_task_actor_handle(self.store.as_ref(), rf) {
                for e in self
                    .store
                    .edge_list_kind(None, Some(&handle.as_str()), Some(EDGE_KIND_REVIEW_BY))?
                {
                    ids.insert(e.src);
                }
            }
            Some(ids)
        } else {
            None
        };
        let channel_filter = req
            .channel
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let parent_filter = req
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut views = Vec::new();
        for n in raw_nodes {
            if n.deleted {
                continue;
            }
            // Keep `status:done` superseded tasks visible in Done queries while continuing to hide
            // archived migration wrappers and legacy non-done superseded nodes.
            if has_tag(&n.tags, TAG_SUPERSEDED) && status_of_node(&n) != TaskStatus::Done {
                continue;
            }
            if let Some(ref sub) = focus_subtree {
                if !sub.contains(&n.id) {
                    continue;
                }
            }
            let gv = node_to_task(&n)?;
            if !include_archived && gv.status == TaskStatus::Archived {
                continue;
            }
            if let Some(st) = req.status {
                if gv.status != st {
                    continue;
                }
            }
            if let Some(tf) = tag_filter {
                if !has_tag(&gv.tags, tf) {
                    continue;
                }
            }
            if let Some(of) = owner_filter {
                let of_bare = of.trim_start_matches('@').trim();
                let matches_owner = gv.owner.as_deref().is_some_and(|o| {
                    let o_bare = o.trim().trim_start_matches('@').trim();
                    o_bare.eq_ignore_ascii_case(of_bare)
                        || o_bare
                            .split_once(':')
                            .is_some_and(|(_, tail)| tail.eq_ignore_ascii_case(of_bare))
                        || of_bare
                            .split_once(':')
                            .is_some_and(|(_, tail)| tail.eq_ignore_ascii_case(o_bare))
                });
                if !matches_owner {
                    continue;
                }
            }
            if let Some(rf) = reviewer_filter {
                let in_body = gv.reviewers.iter().any(|r| {
                    let rb = r.trim().trim_start_matches('@').trim();
                    rb.eq_ignore_ascii_case(rf)
                        || rb
                            .split_once(':')
                            .is_some_and(|(_, tail)| tail.eq_ignore_ascii_case(rf))
                        || rf
                            .split_once(':')
                            .is_some_and(|(_, tail)| tail.eq_ignore_ascii_case(rb))
                });
                let in_edges = reviewer_edge_tasks
                    .as_ref()
                    .is_some_and(|set| set.contains(&gv.id));
                if !in_body && !in_edges {
                    continue;
                }
            }
            if let Some(cf) = channel_filter {
                let ch_tag = format!("channel:{cf}");
                let matches_ch = gv
                    .channel
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(cf))
                    || has_tag(&gv.tags, &ch_tag);
                if !matches_ch {
                    continue;
                }
            }
            if let Some(pf) = parent_filter {
                if parent_by_child.get(&gv.id).map(String::as_str) != Some(pf) {
                    continue;
                }
            }
            match req.scope.as_deref() {
                Some("leaves") if gv.is_container => continue,
                Some("roots") if parent_by_child.contains_key(&gv.id) => continue,
                _ => {}
            }
            if matches!(view, TaskListView::Attention | TaskListView::NeedsYou) {
                let own_decision = gv.decision.is_some()
                    || (!gv.is_container && gv.status == TaskStatus::NeedsDecision);
                let blocked_attn = !gv.is_container
                    && gv.status == TaskStatus::Blocked
                    && gv.external_hold.is_none()
                    && !gv.resolution.is_some_and(TaskResolution::is_terminal_done)
                    && (matches!(
                        gv.blocked_kind,
                        Some(BlockedKind::Owner | BlockedKind::External)
                    ) || has_tag(&gv.tags, TAG_CIRCUIT_OPEN));
                let attn = !gv.status.is_terminal() && (own_decision || blocked_attn);
                if !attn {
                    continue;
                }
            }
            if let Some(ref ql) = q_lower {
                let hay = format!(
                    "{} {} {} {} {} {}",
                    gv.id,
                    gv.title,
                    gv.summary.as_deref().unwrap_or(""),
                    gv.description.as_deref().unwrap_or(""),
                    gv.owner.as_deref().unwrap_or(""),
                    gv.tags.join(" ")
                )
                .to_ascii_lowercase();
                if !hay.contains(ql) {
                    continue;
                }
            }
            views.push(gv);
        }

        views.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let total = views.len();

        if let (Some(cts), cid) = (req.cursor_ts, req.cursor_id.as_deref()) {
            views.retain(|g| {
                g.updated_at < cts || (g.updated_at == cts && cid.is_some_and(|c| g.id.as_str() < c))
            });
        }

        let limit = req.limit.unwrap_or(50).clamp(1, 500);
        let has_more = views.len() > limit;
        views.truncate(limit);
        if views.iter().any(|v| {
            v.superseded_by.is_none()
                && (has_tag(&v.tags, TAG_SUPERSEDED)
                    || v.resolution.is_some_and(TaskResolution::is_terminal_done))
        }) {
            let mut by_src: BTreeMap<String, String> = BTreeMap::new();
            for e in edge_list_kind_or_bounded(
                self.store.as_ref(),
                Some(crate::types::EDGE_KIND_SUPERSEDED_BY),
                false,
                || {
                    Ok(views
                        .iter()
                        .filter(|v| v.superseded_by.is_none())
                        .map(|v| v.id.clone())
                        .collect())
                },
            )?
            {
                if let Some(dst) = parse_node_handle(&e.dst) {
                    by_src
                        .entry(e.src)
                        .and_modify(|cur| {
                            if dst < cur.as_str() {
                                *cur = dst.to_string();
                            }
                        })
                        .or_insert_with(|| dst.to_string());
                }
            }
            for v in &mut views {
                if v.superseded_by.is_none() {
                    v.superseded_by = by_src.get(&v.id).cloned();
                }
            }
        }
        let (next_cursor_ts, next_cursor_id) = if has_more {
            views
                .last()
                .map(|g| (Some(g.updated_at), Some(g.id.clone())))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };

        Ok(TaskListResp {
            tasks: views,
            total,
            next_cursor_ts,
            next_cursor_id,
        })
    }

    pub fn link(&self, caller: &Caller, req: TaskLinkReq) -> Result<TaskLinkResp, String> {
        link_task_in_store(self.store.as_ref(), caller, req)
    }

    pub fn decide(&self, caller: &Caller, req: TaskDecideReq) -> Result<TaskDecideResp, String> {
        decide_task_in_store(self.store.as_ref(), caller, req)
    }

    pub fn readiness(&self, req: TaskReadinessReq) -> Result<TaskReadiness, String> {
        compute_task_readiness(self.store.as_ref(), &req.task_id)
    }
}
