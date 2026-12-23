//! `TaskEngine` Store CRUD/CAS operations and `TaskFreshness` (`specs/tasks.md`).

use crate::badge::{load_active_tasks, load_all_tasks};
use crate::config::{TaskFreshnessConfig, TasksConfig};
use crate::dag::{
    compute_container_status, compute_task_readiness, format_commit_err,
    validate_added_depends_on_in_store,
};
use crate::pulse::stale_pulse_signal_for_node;
use crate::review::{review_task_in_store, TaskReviewReq, TaskReviewResp};
use crate::schema::{
    resolve_task_actor_handle, AssignedToEdge, DependsOnEdge, DerivedFromEdge, RelatesToEdge,
    ReviewByEdge, SubtaskOfEdge, WorkingOnEdge,
};
use crate::types::{
    blocked_kind_of, build_dag_epoch_bump, build_seq_put_op, clean_multiline, clean_single_line,
    has_open_decision, has_tag, is_container_node, is_managed_task_tag, model_to_wl_tag,
    parse_node_handle, parse_task_seq, read_dag_epoch_state, read_seq_state, status_of_node,
    strip_managed_caller_tags, validate_acceptance, validate_priority, validate_reason_task_deps,
    validate_steps, validate_task_id, BlockedKind, DecisionKind, ParentLock, TaskCreateReq,
    TaskCreateResp,
    TaskDecideAction, TaskDecideReq, TaskDecideResp, TaskDecision, TaskDecisionRecord, TaskGetReq,
    TaskGetResp, TaskGrouping, TaskLinkReq, TaskLinkResp, TaskListReq, TaskListResp, TaskListView,
    TaskReadiness, TaskReadinessReq, TaskResolution, TaskRollup, TaskStatus, TaskUpdateReq,
    TaskUpdateResp, TaskView, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_BLOCKS, EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO, EDGE_KIND_REVIEW_BY, EDGE_KIND_SUBTASK_OF,
    EDGE_KIND_WORKING_ON, EVENT_CRON_TICK, EVENT_TASK_CREATED, EVENT_TASK_DECIDED, EVENT_TASK_DONE,
    EVENT_TASK_FORCE_OVERRIDE, EVENT_TASK_NEEDS_DECISION, EVENT_TASK_REOPENED, EVENT_TASK_UPDATED,
    EVENT_TRACE_TASK_NUDGE, MAX_ACTIVE_FORM_CHARS, MAX_DECISION_HISTORY, MAX_TASK_DEPTH,
    MAX_TASK_DESCRIPTION_CHARS, MAX_TASK_SUMMARY_CHARS, MAX_TASK_TITLE_CHARS, TAG_CIRCUIT_OPEN,
    TAG_MANUAL, TAG_PARKED, TAG_PREFIX_CHANNEL, TAG_PREFIX_GOAL, TAG_PREFIX_PRIORITY,
    TAG_PREFIX_STATUS, TAG_PREFIX_WL_MODEL, TAG_SUPERSEDED, TAG_TASK,
    TASKS_DAG_EPOCH_NODE_ID, TASKS_SEQ_NODE_ID, TASK_FRESHNESS_NAME,
};
use impromptu_core::{annotate_contract, Context, Event, Func, Input, Output, Plugin};
use impromptu_store::{
    Caller, CommitError, CommitOp, Handle, Node, Precondition, Store, StoreEvent, OMITTED_ACTOR,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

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
    let blocked_kind = blocked_kind_of(node);
    let blocked_reason = body
        .get("blocked_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let parked_reason = body
        .get("parked_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let origin_message_id = body
        .get("origin_message_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let origin_thread_id = body
        .get("origin_thread_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let resolution = body
        .get("resolution")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<TaskResolution>(v.clone()).ok());
    let acceptance: Vec<String> = body
        .get("acceptance")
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
        parked_reason,
        origin_message_id,
        origin_thread_id,
        resolution,
        acceptance,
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
pub struct TaskCreatePlan {
    pub task_id: String,
    pub explicit_id: bool,
    pub tags: Vec<String>,
    pub body: Value,
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<CommitOp>,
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
    pub store: Arc<Store>,
}

pub fn get_live_task_node_in_store(store: &Store, id: &str) -> Result<Node, String> {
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

fn ancestor_prereqs_in_store(store: &Store, start_parent: Option<&str>) -> Result<BTreeSet<String>, String> {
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

fn direct_prereqs_in_store(store: &Store, task_id: &str) -> Result<BTreeSet<String>, String> {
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

fn task_seq_occupied_in_store(store: &Store, id: &str) -> Result<bool, String> {
    if store.node_get(id)?.is_some() {
        return Ok(true);
    }
    let dst = Handle::Node(id.to_string()).as_str();
    if !store.edge_list(None, Some(&dst))?.is_empty() {
        return Ok(true);
    }
    Ok(!store.edge_list(Some(id), None)?.is_empty())
}

pub fn bootstrap_legacy_seq_max_in_store(store: &Store) -> Result<u64, String> {
    let mut max_seq = 0u64;
    if let Some(sw_seq) = store.node_get("swarm:task_seq")? {
        if !sw_seq.deleted {
            if let Some(n) = sw_seq.body.get("max_seq").and_then(Value::as_u64) {
                max_seq = max_seq.max(n);
            }
        }
    }
    for n in load_all_tasks(store)? {
        if let Some(num) = parse_task_seq(&n.id) {
            max_seq = max_seq.max(num);
        }
    }
    for e in store.edge_list(None, None)? {
        if let Some(num) = parse_task_seq(&e.src) {
            max_seq = max_seq.max(num);
        }
        if let Some(num) = parse_node_handle(&e.dst).and_then(parse_task_seq) {
            max_seq = max_seq.max(num);
        }
    }
    let mut cursor = 0u64;
    loop {
        let page = store.events_since(cursor, Some(5000))?;
        if page.is_empty() {
            break;
        }
        for ev in &page {
            cursor = cursor.max(ev.seq);
            let tgt = ev.target.trim().strip_prefix("node:").unwrap_or(ev.target.trim());
            if let Some(num) = parse_task_seq(tgt) {
                max_seq = max_seq.max(num);
            }
        }
        if page.len() < 5000 {
            break;
        }
    }
    Ok(max_seq)
}

pub fn allocate_task_id_and_seq_op_in_store(
    store: &Store,
    actor: &str,
    now_ms: i64,
) -> Result<(String, Precondition, CommitOp), String> {
    let seq_node = store.node_get(TASKS_SEQ_NODE_ID)?;
    let (mut max_seq, seq_ver, existing_owner) = read_seq_state(seq_node.as_ref());
    if seq_ver == 0 {
        max_seq = max_seq.max(bootstrap_legacy_seq_max_in_store(store)?);
    }
    let mut next_seq = max_seq + 1;
    while task_seq_occupied_in_store(store, &format!("task-{next_seq}"))? {
        next_seq += 1;
    }
    let new_id = format!("task-{next_seq}");
    let pre = Precondition::NodeVersion {
        id: TASKS_SEQ_NODE_ID.to_string(),
        expected: seq_ver,
    };
    let op = build_seq_put_op(existing_owner.as_deref(), actor, next_seq, now_ms);
    Ok((new_id, pre, op))
}

pub fn upsert_task_seq_if_higher_op_in_store(
    store: &Store,
    actor: &str,
    explicit_seq: u64,
    now_ms: i64,
) -> Result<Option<(Precondition, CommitOp)>, String> {
    let seq_node = store.node_get(TASKS_SEQ_NODE_ID)?;
    let (mut cur_max, seq_ver, existing_owner) = read_seq_state(seq_node.as_ref());
    if seq_ver == 0 {
        cur_max = cur_max.max(bootstrap_legacy_seq_max_in_store(store)?);
    }
    let next_max = cur_max.max(explicit_seq);
    if seq_ver == 0 || next_max > cur_max {
        Ok(Some((
            Precondition::NodeVersion {
                id: TASKS_SEQ_NODE_ID.to_string(),
                expected: seq_ver,
            },
            build_seq_put_op(existing_owner.as_deref(), actor, next_max, now_ms),
        )))
    } else {
        Ok(None)
    }
}

fn validate_origin_message_in_store(
    store: &Store,
    field: &str,
    raw_origin: &str,
    self_task_id: Option<&str>,
) -> Result<String, String> {
    let id = raw_origin.trim().strip_prefix("node:").unwrap_or(raw_origin.trim()).trim();
    if id.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if self_task_id.is_some_and(|sid| sid == id) {
        return Err(format!("{field} '{id}' cannot reference task itself"));
    }
    let Some(node) = store.node_get(id)? else {
        return Err(format!("{field} '{id}' does not exist"));
    };
    if node.deleted {
        return Err(format!("{field} '{id}' is deleted"));
    }
    if !has_tag(&node.tags, "message")
        && !has_tag(&node.tags, "chat_message")
        && !has_tag(&node.tags, "note")
    {
        return Err(format!("{field} '{id}' must reference a message or note node"));
    }
    Ok(id.to_string())
}

fn infer_routed_plugin_channel(store: &Store, about_tag: &str) -> Result<Option<String>, String> {
    let entries = store.tag_entries_page("plugin_channel", None, None, Some(64))?;
    let mut best: Option<(i64, String)> = None;
    for entry in entries {
        let Some(node) = store.node_get(&entry.node_id)? else {
            continue;
        };
        if node.deleted {
            continue;
        }
        if node.body.get("enabled").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let matches_tag = node
            .body
            .get("route_about_tags")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .any(|t| t.trim().eq_ignore_ascii_case(about_tag))
            });
        if !matches_tag {
            continue;
        }
        let Some(name) = node
            .body
            .get("name")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let order = node.body.get("order").and_then(Value::as_i64).unwrap_or(i64::MAX);
        if best
            .as_ref()
            .is_none_or(|(bo, bn)| (order, name.as_str()) < (*bo, bn.as_str()))
        {
            best = Some((order, name));
        }
    }
    Ok(best.map(|(_, name)| name))
}

fn infer_thread_channel(store: &Store, thread_id: &str) -> Result<Option<String>, String> {
    let root_id = resolve_origin_thread_id(store, thread_id)?.unwrap_or_else(|| thread_id.to_string());
    for candidate in [thread_id, root_id.as_str()] {
        if let Some(node) = store.node_get(candidate)? {
            if !node.deleted {
                if let Some(ch) = node
                    .tags
                    .iter()
                    .find_map(|t| t.strip_prefix(TAG_PREFIX_CHANNEL))
                    .filter(|s| !s.is_empty())
                {
                    return Ok(Some(ch.to_string()));
                }
            }
        }
    }
    Ok(None)
}

fn resolve_origin_thread_id(store: &Store, raw_origin: &str) -> Result<Option<String>, String> {
    let start = raw_origin.trim().strip_prefix("node:").unwrap_or(raw_origin.trim()).trim();
    if start.is_empty() {
        return Ok(None);
    }
    let Some(first) = store.node_get(start)? else {
        return Ok(None);
    };
    if first.deleted {
        return Ok(None);
    }
    if let Some(tid) = first
        .body
        .get("thread_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(Some(tid.to_string()));
    }
    let mut cur = start.to_string();
    let mut visited = BTreeSet::from([cur.clone()]);
    for _ in 0..32 {
        let mut parent = store
            .edge_list_kind(Some(&cur), None, Some(crate::types::EDGE_KIND_REPLIES_TO))?
            .into_iter()
            .find_map(|e| parse_node_handle(&e.dst).map(str::to_string));
        if parent.is_none() {
            // Read-compat for pre-migration legacy `reply_to` edges on existing Stores.
            parent = store
                .edge_list_kind(Some(&cur), None, Some("reply_to"))?
                .into_iter()
                .find_map(|e| parse_node_handle(&e.dst).map(str::to_string));
        }
        let Some(pid) = parent else {
            break;
        };
        if !visited.insert(pid.clone()) {
            break;
        }
        cur = pid;
    }
    Ok(Some(cur))
}

fn normalize_change_value(field: &str, raw: &Value) -> Result<Option<Value>, String> {
    match raw {
        Value::Null => Ok(None),
        Value::String(s) => {
            let clean = clean_single_line(field, s, 256)?;
            if clean.is_empty() {
                Ok(None)
            } else if clean.chars().any(char::is_whitespace) {
                Err(format!("Validation: {field} must not contain whitespace"))
            } else {
                Ok(Some(Value::String(clean)))
            }
        }
        other => Ok(Some(other.clone())),
    }
}

pub fn plan_create_in_store(
    store: &Store,
    caller: &Caller,
    req: &TaskCreateReq,
    now_ms: i64,
) -> Result<TaskCreatePlan, String> {
        let title = clean_single_line("title", &req.title, MAX_TASK_TITLE_CHARS)?;
        let summary = match req.summary.as_deref() {
            Some(s) if !s.trim().is_empty() => {
                Some(clean_multiline("summary", s, MAX_TASK_SUMMARY_CHARS)?)
            }
            _ => None,
        };
        let description = match req.description.as_deref() {
            Some(s) if !s.trim().is_empty() => {
                Some(clean_multiline("description", s, MAX_TASK_DESCRIPTION_CHARS)?)
            }
            _ => None,
        };
        let status = req.status.unwrap_or(TaskStatus::Todo);
        let priority = validate_priority(req.priority)?;
        let acceptance = validate_acceptance(&req.acceptance)?;
        let steps = validate_steps(&req.steps)?;
        let active_form = match req.active_form.as_deref() {
            Some(s) if !s.trim().is_empty() => {
                Some(clean_single_line("active_form", s, MAX_ACTIVE_FORM_CHARS)?)
            }
            _ => None,
        };
        let user_tags = strip_managed_caller_tags(&req.tags)?;
        let explicit_id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_task_id)
            .transpose()?;
        let mut parent_id = req
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let channel = req
            .channel
            .as_deref()
            .map(|s| s.trim().trim_start_matches('#').trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let owner = req
            .owner
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let thread_id = req
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_task_id)
            .transpose()?;
fn normalize_explicit_plugin_channel(store: &Store, ch: String) -> Result<String, String> {
    if !ch.starts_with("imp::") {
        return Ok(ch);
    }
    let entries = store.tag_entries_page("plugin_channel", None, None, Some(64))?;
    for entry in entries {
        let Some(node) = store.node_get(&entry.node_id)? else {
            continue;
        };
        if node.deleted {
            continue;
        }
        let name_matches = node
            .body
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.trim().eq_ignore_ascii_case(&ch));
        if name_matches {
            return if node.body.get("enabled").and_then(Value::as_bool) == Some(false) {
                Ok("main".to_string())
            } else {
                Ok(ch)
            };
        }
    }
    Ok(ch)
}

        let channel = match channel {
            Some(ch) => Some(normalize_explicit_plugin_channel(store, ch)?),
            None => match thread_id.as_deref() {
                Some(tid) => match infer_thread_channel(store, tid)? {
                    Some(ch) => Some(ch),
                    None => infer_routed_plugin_channel(store, TAG_TASK)?,
                },
                None => infer_routed_plugin_channel(store, TAG_TASK)?,
            },
        };
        let model = match req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(model_to_wl_tag(raw)?),
            None => None,
        };
        let goal_id = match req.goal_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(g) => Some(clean_single_line("goal_id", g, 128)?),
            None => None,
        };
        if parent_id.is_none() {
            if let Some(ref gid) = goal_id {
                if !matches!(gid.as_str(), "none" | "new")
                    && store.node_get(gid)?.is_some_and(|n| {
                        !n.deleted && has_tag(&n.tags, TAG_TASK) && !has_tag(&n.tags, "goal")
                    })
                {
                    parent_id = Some(gid.clone());
                }
            }
        }
        let goal_title = match req.goal_title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(gt) => Some(clean_single_line("goal_title", gt, MAX_TASK_TITLE_CHARS)?),
            None => None,
        };
        let goal_summary =
            match req.goal_summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(gs) => Some(clean_multiline("goal_summary", gs, MAX_TASK_SUMMARY_CHARS)?),
                None => None,
            };
        let parked_reason =
            match req.parked_reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(pr) => Some(clean_single_line("parked_reason", pr, MAX_TASK_SUMMARY_CHARS)?),
                None => None,
            };
        let blocked_reason =
            match req.blocked_reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(br) => Some(clean_single_line("blocked_reason", br, MAX_TASK_SUMMARY_CHARS)?),
                None => None,
            };
        let clean_deps = clean_depends_on_list(&req.depends_on)?;
        let reviewers = clean_reviewer_list(&req.reviewers);
        let owner_handle = owner
            .as_deref()
            .map(|o| resolve_task_actor_handle(store, o))
            .transpose()?;
        let owner = owner_handle.as_ref().map(Handle::as_str).or(owner);
        let reviewer_handles: Vec<Handle> = reviewers
            .iter()
            .map(|r| resolve_task_actor_handle(store, r))
            .collect::<Result<_, _>>()?;
        let reviewers: Vec<String> = reviewer_handles.iter().map(Handle::as_str).collect();

        let mut tags = vec![
            TAG_TASK.to_string(),
            status.tag().to_string(),
            format!("{TAG_PREFIX_PRIORITY}{priority}"),
        ];
        if let Some(ref ch) = channel {
            tags.push(format!("{TAG_PREFIX_CHANNEL}{}", ch.to_ascii_lowercase()));
        }
        if let Some((_, ref wl_tag)) = model {
            tags.push(wl_tag.clone());
        }
        if parked_reason.is_some() {
            tags.push(TAG_PARKED.to_string());
        }
        if req.pin_parent == Some(true) {
            tags.push(TAG_MANUAL.to_string());
        }
        for t in user_tags {
            if !tags.contains(&t) {
                tags.push(t);
            }
        }
        tags.sort();
        tags.dedup();

        let mut origins: Vec<String> = Vec::new();
        if let Some(ref om) = req.origin_message_id {
            let trimmed = om.trim();
            if !trimmed.is_empty() {
                let valid = validate_origin_message_in_store(
                    store,
                    "origin_message_id",
                    trimmed,
                    explicit_id.as_deref(),
                )?;
                origins.push(Handle::Node(valid).as_str());
            }
        }
        for o in &req.origins {
            let trimmed = o.trim();
            if !trimmed.is_empty() {
                if !trimmed.contains(':') || trimmed.starts_with("node:") {
                    let valid = validate_origin_message_in_store(
                        store,
                        "origins",
                        trimmed,
                        explicit_id.as_deref(),
                    )?;
                    let h = Handle::Node(valid).as_str();
                    if !origins.contains(&h) {
                        origins.push(h);
                    }
                } else {
                    let h = handle_target_str(trimmed)?;
                    if !origins.contains(&h) {
                        origins.push(h);
                    }
                }
            }
        }

        let has_dag_edges = parent_id.is_some() || !clean_deps.is_empty();
        let mut preconditions = Vec::new();
        let mut ops = Vec::new();

        let task_id = if let Some(ref eid) = explicit_id {
            preconditions.push(Precondition::NodeVersion {
                id: eid.clone(),
                expected: 0,
            });
            if let Some(n) = parse_task_seq(eid) {
                if let Some((seq_pre, seq_op)) =
                    upsert_task_seq_if_higher_op_in_store(store, caller.principal.as_str(), n, now_ms)?
                {
                    preconditions.push(seq_pre);
                    ops.push(seq_op);
                }
            }
            eid.clone()
        } else {
            let (gid, seq_pre, seq_op) =
                allocate_task_id_and_seq_op_in_store(store, caller.principal.as_str(), now_ms)?;
            preconditions.push(seq_pre);
            ops.push(seq_op);
            gid
        };

        // Fail-closed DAG self-loop/cycle check and prose-only `parked_reason`/`blocked_reason`
        // task-ref guard (`post-133833`), even on bare stores without `TaskDag` hook installed.
        if !clean_deps.is_empty() {
            validate_added_depends_on_in_store(
                store,
                &task_id,
                &clean_deps,
                &BTreeSet::new(),
            )?;
        }
        let mut effective_prereqs: BTreeSet<String> = clean_deps.iter().cloned().collect();
        if parent_id.is_some() {
            effective_prereqs.extend(ancestor_prereqs_in_store(store, parent_id.as_deref())?);
        }
        if let Some(ref pr) = parked_reason {
            validate_reason_task_deps(&task_id, "parked_reason", pr, &effective_prereqs)?;
        }
        if let Some(ref br) = blocked_reason {
            validate_reason_task_deps(&task_id, "blocked_reason", br, &effective_prereqs)?;
        }

        if has_dag_edges {
            let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
            let (ep_pre, ep_op, _) =
                build_dag_epoch_bump(epoch_node.as_ref(), caller.principal.as_str(), now_ms);
            preconditions.push(ep_pre);
            ops.push(ep_op);
        }

        let mut body_obj = serde_json::Map::new();
        body_obj.insert("title".into(), json!(title));
        if let Some(ref s) = summary {
            body_obj.insert("summary".into(), json!(s));
        }
        if let Some(ref d) = description {
            body_obj.insert("description".into(), json!(d));
        }
        body_obj.insert("status".into(), json!(status.as_str()));
        if status == TaskStatus::InProgress {
            body_obj.insert("in_progress_at_ms".into(), json!(now_ms));
        }
        body_obj.insert("priority".into(), json!(priority));
        if let Some(ref o) = owner {
            body_obj.insert("owner".into(), json!(o));
        }
        if let Some(ref ch) = channel {
            body_obj.insert("channel".into(), json!(ch));
        }
        if let Some(ref tid) = thread_id {
            body_obj.insert("thread_id".into(), json!(tid));
        }
        if let Some((ref clean_model, _)) = model {
            body_obj.insert("model".into(), json!(clean_model));
        }
        if let Some(ref gid) = goal_id {
            body_obj.insert("goal_id".into(), json!(gid));
        }
        if req.allow_unbound == Some(true) {
            body_obj.insert("allow_unbound".into(), json!(true));
        }
        if let Some(ref gt) = goal_title {
            body_obj.insert("goal_title".into(), json!(gt));
        }
        if let Some(ref gs) = goal_summary {
            body_obj.insert("goal_summary".into(), json!(gs));
        }
        if let Some(om) = req.origin_message_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let clean_om = om.strip_prefix("node:").unwrap_or(om).trim();
            body_obj.insert("origin_message_id".into(), json!(clean_om));
            if let Some(otid) = resolve_origin_thread_id(store, clean_om)? {
                body_obj.insert("origin_thread_id".into(), json!(otid));
            }
        } else if let Some(first_orig) = origins.first() {
            let clean_om = first_orig.strip_prefix("node:").unwrap_or(first_orig).trim();
            body_obj.insert("origin_message_id".into(), json!(clean_om));
            if let Some(otid) = resolve_origin_thread_id(store, clean_om)? {
                body_obj.insert("origin_thread_id".into(), json!(otid));
            }
        }
        if !origins.is_empty() {
            let clean_origs: Vec<String> = origins
                .iter()
                .map(|o| o.strip_prefix("node:").unwrap_or(o).trim().to_string())
                .collect();
            body_obj.insert("origins".into(), json!(clean_origs));
        }
        if let Some(ref af) = active_form {
            if !status.is_terminal() {
                body_obj.insert("active_form".into(), json!(af));
            }
        }
        if let Some(ref pr) = parked_reason {
            body_obj.insert("parked_reason".into(), json!(pr));
        }
        if !acceptance.is_empty() {
            body_obj.insert("acceptance".into(), json!(acceptance));
        }
        if !steps.is_empty() {
            body_obj.insert("steps".into(), json!(steps));
        }
        if !req.file_scopes.is_empty() {
            body_obj.insert("file_scopes".into(), json!(req.file_scopes));
        }
        if let Some(ref pc) = req.pending_change {
            if let Some(v) = normalize_change_value("pending_change", pc)? {
                body_obj.insert("pending_change".into(), v);
            }
        }
        if let Some(ref sc) = req.submitted_change {
            if let Some(v) = normalize_change_value("submitted_change", sc)? {
                body_obj.insert("submitted_change".into(), v);
            }
        }
        if let Some(ra) = req.required_approvals {
            body_obj.insert("required_approvals".into(), json!(ra));
        } else if !reviewers.is_empty() {
            body_obj.insert("required_approvals".into(), json!(reviewers.len() as u32));
        }
        if !reviewers.is_empty() {
            body_obj.insert("reviewers".into(), json!(reviewers));
        }
        if req.pin_parent == Some(true) {
            body_obj.insert(
                "parent_lock".into(),
                serde_json::to_value(&ParentLock {
                    locked_by: caller.principal.as_str().to_string(),
                    locked_at_ms: now_ms,
                    parent_id: parent_id.clone(),
                })
                .map_err(|e| e.to_string())?,
            );
        }
        if status == TaskStatus::Blocked {
            let bk = req.blocked_kind.unwrap_or(if !clean_deps.is_empty() {
                BlockedKind::Dependency
            } else if parked_reason.is_some() {
                BlockedKind::Parked
            } else {
                BlockedKind::Owner
            });
            body_obj.insert("blocked_kind".into(), json!(bk));
            if let Some(ref br) = blocked_reason {
                body_obj.insert("blocked_reason".into(), json!(br));
            }
        }

        let actor = caller.principal.as_str();
        let body_val = Value::Object(body_obj);
        ops.push(CommitOp::PutNode {
            id: Some(task_id.clone()),
            tags: tags.clone(),
            owner: actor.to_string(),
            body: body_val.clone(),
        });

        if let Some(oh) = owner_handle {
            let is_self = oh.as_str().eq_ignore_ascii_case(actor);
            ops.push(CommitOp::put_typed_edge::<AssignedToEdge>(
                actor,
                task_id.clone(),
                oh,
            )?);
            if matches!(status, TaskStatus::InProgress | TaskStatus::InReview) && is_self {
                ops.push(CommitOp::put_typed_edge::<WorkingOnEdge>(
                    actor,
                    actor,
                    Handle::Node(task_id.clone()),
                )?);
            }
        }
        for rh in reviewer_handles {
            ops.push(CommitOp::put_typed_edge::<ReviewByEdge>(
                actor,
                task_id.clone(),
                rh,
            )?);
        }
        if let Some(ref pid) = parent_id {
            ops.push(CommitOp::put_typed_edge::<SubtaskOfEdge>(
                actor,
                task_id.clone(),
                Handle::Node(pid.clone()),
            )?);
        }
        for clean_dep in &clean_deps {
            ops.push(CommitOp::put_typed_edge::<DependsOnEdge>(
                actor,
                task_id.clone(),
                Handle::Node(clean_dep.clone()),
            )?);
        }
        for rel in &req.relates_to {
            let clean_rel = rel.trim();
            if !clean_rel.is_empty() {
                ops.push(CommitOp::put_typed_edge::<RelatesToEdge>(
                    actor,
                    task_id.clone(),
                    parse_handle_or_node(clean_rel)?,
                )?);
            }
        }
        for orig in &origins {
            ops.push(CommitOp::put_typed_edge::<DerivedFromEdge>(
                actor,
                task_id.clone(),
                Handle::parse(orig)?,
            )?);
        }
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_TASK_CREATED.into(),
            target: task_id.clone(),
            payload: json!({
                "task_id": task_id,
                "title": title,
                "status": status.as_str(),
                "parent_id": parent_id,
            }),
            actor: caller.principal.as_str().to_string(),
        });

        Ok(TaskCreatePlan {
            task_id,
            explicit_id: explicit_id.is_some(),
            tags,
            body: body_val,
            preconditions,
            ops,
        })
    }

pub fn create_task_in_store(
    store: &Store,
    caller: &Caller,
    req: TaskCreateReq,
) -> Result<TaskCreateResp, String> {
    if caller.principal == "store" {
        return Err("PermissionDenied: reserved principal 'store' cannot invoke task_create".into());
    }
    let now_ms = store.now_ms();
    for attempt in 0..MAX_CAS_RETRIES {
        let plan = plan_create_in_store(store, caller, &req, now_ms)?;
        match store.commit_as(caller, &plan.preconditions, &plan.ops) {
            Ok(res) => {
                let node = res
                    .nodes
                    .into_iter()
                    .find(|n| n.id == plan.task_id)
                    .ok_or_else(|| "missing created task node".to_string())?;
                return Ok(TaskCreateResp {
                    task: node_to_task(&node)?,
                    node,
                });
            }
            Err(CommitError::PreconditionFailed(_))
                if !plan.explicit_id && attempt + 1 < MAX_CAS_RETRIES =>
            {
                continue;
            }
            Err(e) => return Err(format_commit_err(e)),
        }
    }
    Err("task_create exceeded CAS retry budget".into())
}

fn task_is_parked(node: &Node) -> bool {
    has_tag(&node.tags, TAG_PARKED)
        || has_tag(&node.tags, TAG_CIRCUIT_OPEN)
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
    store: &Store,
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
    let active = store.node_query(impromptu_store::NodeQuery {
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
    store: &Store,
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

        let next_status = match req.status {
            Some(st) => st,
            None if claimed && prev_status == TaskStatus::Todo => TaskStatus::InProgress,
            None => prev_status,
        };

        if has_open_decision(&cur.body) {
            if next_status == TaskStatus::Archived {
                obj.remove("decision");
            } else if next_status != TaskStatus::NeedsDecision {
                return Err(format!(
                    "task '{}' has an open decision; call task_decide(action='resolve') before transitioning to '{}'",
                    cur.id,
                    next_status.as_str()
                ));
            }
        }

        let mut new_tags = if let Some(ref raw_tags) = req.tags {
            let owned_prefixes = &store.protected_writes().mutable_tag_prefixes;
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
            for ut in strip_managed_caller_tags(raw_tags)? {
                if !base.contains(&ut) {
                    base.push(ut);
                }
            }
            base
        } else {
            cur.tags.clone()
        };
        for at in strip_managed_caller_tags(&req.add_tags)? {
            if !new_tags.contains(&at) {
                new_tags.push(at);
            }
        }
        for rt in strip_managed_caller_tags(&req.remove_tags)? {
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
        let submitted_set = req.submitted_change.as_ref().is_some_and(|v| !v.is_null());
        if let Some(ref raw_pr) = req.parked_reason {
            let trimmed = raw_pr.trim();
            if trimmed.is_empty() {
                obj.remove("parked_reason");
                new_tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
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
            } else {
                obj.insert(
                    "active_form".into(),
                    json!(clean_single_line("active_form", trimmed, MAX_ACTIVE_FORM_CHARS)?),
                );
            }
        }
        if next_status.is_terminal() {
            obj.remove("active_form");
        }
        if let Some(ref fs) = req.file_scopes {
            if fs.is_empty() {
                obj.remove("file_scopes");
            } else {
                obj.insert("file_scopes".into(), json!(fs));
            }
        }
        if let Some(ref pc) = req.pending_change {
            obj.remove("pending_cl");
            match normalize_change_value("pending_change", pc)? {
                None => {
                    obj.remove("pending_change");
                }
                Some(v) => {
                    obj.insert("pending_change".into(), v);
                }
            }
        }
        if let Some(ref sc) = req.submitted_change {
            obj.remove("submitted_cl");
            match normalize_change_value("submitted_change", sc)? {
                None => {
                    obj.remove("submitted_change");
                }
                Some(v) => {
                    obj.insert("submitted_change".into(), v);
                }
            }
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
        obj.insert("status".into(), json!(next_status.as_str()));

        let prev_blocked_reason = cur
            .body
            .get("blocked_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut new_or_changed_blocked_reason: Option<String> = None;
        if next_status == TaskStatus::Blocked {
            if let Some(bk) = req.blocked_kind {
                obj.insert("blocked_kind".into(), json!(bk));
            } else if !obj.contains_key("blocked_kind") {
                let default_bk = if req.depends_on.as_ref().is_some_and(|d| d.iter().any(|s| !s.trim().is_empty())) {
                    BlockedKind::Dependency
                } else if has_tag(&new_tags, TAG_PARKED) {
                    BlockedKind::Parked
                } else {
                    BlockedKind::Owner
                };
                obj.insert("blocked_kind".into(), json!(default_bk));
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
            && req.blocked_kind.is_none()
            && req.blocked_reason.is_none()
            && req.parked_reason.is_none()
            && req.resolution.is_none()
            && req.clear_resolution != Some(true)
            && req.origin_message_id.is_none()
            && req.add_origins.is_empty()
            && req.remove_origins.is_empty()
            && req.file_scopes.is_none()
            && req.pending_change.is_none()
            && req.submitted_change.is_none()
            && req.reviewers.is_none()
            && req.required_approvals.is_none()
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
        } else if caller_has_working_on && next_status != TaskStatus::InReview {
            // Keep `working_on` across `in_review` (even if owner is cleared) so `ReviewGate` and
            // `task_review` preserve the self-approval guard on reviewed work.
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
        ops.push(CommitOp::EmitEvent {
            kind: ev_kind.into(),
            target: cur.id.clone(),
            payload: json!({
                "task_id": cur.id,
                "prev_status": prev_status.as_str(),
                "status": next_status.as_str(),
                "quiet": quiet_step_update,
                "comment": req.comment,
            }),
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
    store: &Store,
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
    let node = res
        .nodes
        .into_iter()
        .find(|n| n.id == plan.task_id)
        .ok_or_else(|| "missing updated task node".to_string())?;
    Ok(TaskUpdateResp {
        task: node_to_task(&node)?,
        node,
    })
}

pub fn link_task_in_store(
    store: &Store,
    caller: &Caller,
    req: TaskLinkReq,
) -> Result<TaskLinkResp, String> {
    let cur = get_live_task_node_in_store(store, &req.task_id)?;
    let now_ms = now_unix_ms();

    let mutates_dag = req.parent_id.is_some()
        || !req.add_depends_on.is_empty()
        || !req.remove_depends_on.is_empty();

    for attempt in 0..MAX_CAS_RETRIES {
        let latest = get_live_task_node_in_store(store, &req.task_id)?;
        let expected_ver = req.expected_version.unwrap_or(latest.version);
        let mut preconditions = vec![Precondition::NodeVersion {
            id: latest.id.clone(),
            expected: expected_ver,
        }];
        let mut ops = Vec::new();
        let dag_epoch = if mutates_dag {
            let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
            let (ep_pre, ep_op, next_ep) =
                build_dag_epoch_bump(epoch_node.as_ref(), caller.principal.as_str(), now_ms);
            preconditions.push(ep_pre);
            ops.push(ep_op);
            next_ep
        } else {
            let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
            read_dag_epoch_state(epoch_node.as_ref()).0
        };

        let mut body = latest.body.clone();
        let mut new_tags = latest.tags.clone();
        let mut node_dirty = false;

        if let Some(ref pid_raw) = req.parent_id {
            let pid_clean = pid_raw.trim();
            for old_e in store.edge_list_kind(
                Some(&latest.id),
                None,
                Some(EDGE_KIND_SUBTASK_OF),
            )? {
                if let Some(old_pid) = parse_node_handle(&old_e.dst) {
                    if old_pid != pid_clean {
                        ops.push(CommitOp::DeleteEdge {
                            actor: caller.principal.clone(),
                            src: latest.id.clone(),
                            dst: Handle::Node(old_pid.to_string()),
                            kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
                        });
                    }
                }
            }
            if !pid_clean.is_empty() {
                ops.push(CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: latest.id.clone(),
                    dst: Handle::Node(pid_clean.to_string()),
                    kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
                });
            }

            let lock_parent = if pid_clean.is_empty() {
                None
            } else {
                Some(pid_clean.to_string())
            };
            if req.pin_parent == Some(true)
                || (pid_clean.is_empty() && req.pin_parent != Some(false))
            {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert(
                        "parent_lock".into(),
                        serde_json::to_value(&ParentLock {
                            locked_by: caller.principal.as_str().to_string(),
                            locked_at_ms: now_ms,
                            parent_id: lock_parent,
                        })
                        .map_err(|e| e.to_string())?,
                    );
                }
                if !has_tag(&new_tags, TAG_MANUAL) {
                    new_tags.push(TAG_MANUAL.to_string());
                }
                node_dirty = true;
            } else if req.pin_parent == Some(false) {
                if let Some(obj) = body.as_object_mut() {
                    obj.remove("parent_lock");
                }
                node_dirty = true;
            }
        }

        if node_dirty {
            ops.push(CommitOp::PutNode {
                id: Some(latest.id.clone()),
                tags: new_tags,
                owner: OMITTED_ACTOR.to_string(),
                body,
            });
        }

        for d in &req.add_depends_on {
            let c = d.trim();
            if !c.is_empty() {
                ops.push(CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: latest.id.clone(),
                    dst: Handle::Node(c.to_string()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
                });
            }
        }
        for d in &req.remove_depends_on {
            let c = d.trim();
            if !c.is_empty() {
                ops.push(CommitOp::DeleteEdge {
                    actor: caller.principal.clone(),
                    src: latest.id.clone(),
                    dst: Handle::Node(c.to_string()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
                });
            }
        }
        for o in &req.add_origins {
            let c = o.trim();
            if !c.is_empty() {
                ops.push(CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: latest.id.clone(),
                    dst: parse_handle_or_node(c)?,
                    kind: Some(EDGE_KIND_DERIVED_FROM.to_string()),
                });
            }
        }
        for o in &req.remove_origins {
            let c = o.trim();
            if !c.is_empty() {
                ops.push(CommitOp::DeleteEdge {
                    actor: caller.principal.clone(),
                    src: latest.id.clone(),
                    dst: parse_handle_or_node(c)?,
                    kind: Some(EDGE_KIND_DERIVED_FROM.to_string()),
                });
            }
        }
        for r in &req.add_relates_to {
            let c = r.trim();
            if !c.is_empty() {
                ops.push(CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: latest.id.clone(),
                    dst: parse_handle_or_node(c)?,
                    kind: Some(EDGE_KIND_RELATES_TO.to_string()),
                });
            }
        }
        for r in &req.remove_relates_to {
            let c = r.trim();
            if !c.is_empty() {
                ops.push(CommitOp::DeleteEdge {
                    actor: caller.principal.clone(),
                    src: latest.id.clone(),
                    dst: parse_handle_or_node(c)?,
                    kind: Some(EDGE_KIND_RELATES_TO.to_string()),
                });
            }
        }

        ops.push(CommitOp::EmitEvent {
            kind: EVENT_TASK_UPDATED.into(),
            target: latest.id.clone(),
            payload: json!({ "task_id": latest.id, "dag_epoch": dag_epoch }),
            actor: caller.principal.as_str().to_string(),
        });

        match store.commit_as(caller, &preconditions, &ops) {
            Ok(_) => {
                let refreshed = get_live_task_node_in_store(store, &cur.id)?;
                return Ok(TaskLinkResp {
                    task: node_to_task(&refreshed)?,
                    dag_epoch,
                });
            }
            Err(CommitError::PreconditionFailed(_))
                if req.expected_version.is_none() && mutates_dag && attempt + 1 < MAX_CAS_RETRIES =>
            {
                continue;
            }
            Err(e) => return Err(format_commit_err(e)),
        }
    }
    Err("task_link exceeded CAS retry budget".into())
}

impl TaskEngine {
    pub fn new(store: Arc<Store>) -> Self {
        let _ = crate::schema::register_tasks_schemas_on_store(&store);
        Self { store }
    }

    pub fn get_live_task_node(&self, id: &str) -> Result<Node, String> {
        get_live_task_node_in_store(&self.store, id)
    }

    pub fn plan_create(
        &self,
        caller: &Caller,
        req: &TaskCreateReq,
        now_ms: i64,
    ) -> Result<TaskCreatePlan, String> {
        plan_create_in_store(&self.store, caller, req, now_ms)
    }

    pub fn create(&self, caller: &Caller, req: TaskCreateReq) -> Result<TaskCreateResp, String> {
        create_task_in_store(&self.store, caller, req)
    }

    pub fn review(&self, caller: &Caller, req: TaskReviewReq) -> Result<TaskReviewResp, String> {
        review_task_in_store(&self.store, caller, req)
    }

    pub fn plan_update(
        &self,
        caller: &Caller,
        cfg: &TasksConfig,
        req: &TaskUpdateReq,
        now_ms: i64,
    ) -> Result<TaskUpdatePlan, String> {
        plan_update_in_store(&self.store, caller, cfg, req, now_ms)
    }

    pub fn update(
        &self,
        caller: &Caller,
        cfg: &TasksConfig,
        req: TaskUpdateReq,
    ) -> Result<TaskUpdateResp, String> {
        update_task_in_store(&self.store, caller, cfg, req)
    }

    pub fn get(&self, req: TaskGetReq) -> Result<TaskGetResp, String> {
        let root = self.get_live_task_node(&req.task_id)?;
        let task = node_to_task(&root)?;

        let mut children = Vec::new();
        for e in self.store.edge_list_kind(
            None,
            Some(&Handle::Node(root.id.clone()).as_str()),
            Some(EDGE_KIND_SUBTASK_OF),
        )? {
            if let Some(cn) = self.store.node_get(&e.src)? {
                if !cn.deleted && has_tag(&cn.tags, TAG_TASK) {
                    children.push(node_to_task(&cn)?);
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

        let readiness = compute_task_readiness(&self.store, &root.id)?;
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
        let include_archived =
            req.include_archived.unwrap_or(false) || req.status == Some(TaskStatus::Archived);
        let raw_nodes = if include_archived || req.status == Some(TaskStatus::Done) {
            load_all_tasks(&self.store)?
        } else {
            load_active_tasks(&self.store)?
        };

        let subtask_edges =
            self.store
                .edge_list_kind(None, None, Some(EDGE_KIND_SUBTASK_OF))?;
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

        let view = req.view.unwrap_or(TaskListView::Global);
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
            if let Ok(handle) = resolve_task_actor_handle(&self.store, rf) {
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
            if n.deleted || has_tag(&n.tags, TAG_SUPERSEDED) {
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
            if view == TaskListView::Attention {
                let own_decision = gv.decision.is_some()
                    || (!gv.is_container && gv.status == TaskStatus::NeedsDecision);
                let blocked_attn = !gv.is_container
                    && gv.status == TaskStatus::Blocked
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
        let cur = self.get_live_task_node(&req.task_id)?;
        let now_ms = now_unix_ms();

        let mutates_dag = req.parent_id.is_some()
            || !req.add_depends_on.is_empty()
            || !req.remove_depends_on.is_empty();

        for attempt in 0..MAX_CAS_RETRIES {
            let latest = self.get_live_task_node(&req.task_id)?;
            let expected_ver = req.expected_version.unwrap_or(latest.version);
            let mut preconditions = vec![Precondition::NodeVersion {
                id: latest.id.clone(),
                expected: expected_ver,
            }];
            let mut ops = Vec::new();
            let dag_epoch = if mutates_dag {
                let epoch_node = self.store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
                let (ep_pre, ep_op, next_ep) =
                    build_dag_epoch_bump(epoch_node.as_ref(), caller.principal.as_str(), now_ms);
                preconditions.push(ep_pre);
                ops.push(ep_op);
                next_ep
            } else {
                let epoch_node = self.store.node_get(TASKS_DAG_EPOCH_NODE_ID)?;
                read_dag_epoch_state(epoch_node.as_ref()).0
            };

            let mut body = latest.body.clone();
            let mut new_tags = latest.tags.clone();
            let mut node_dirty = false;

            if let Some(ref pid_raw) = req.parent_id {
                let pid_clean = pid_raw.trim();
                for old_e in self.store.edge_list_kind(
                    Some(&latest.id),
                    None,
                    Some(EDGE_KIND_SUBTASK_OF),
                )? {
                    if let Some(old_pid) = parse_node_handle(&old_e.dst) {
                        if old_pid != pid_clean {
                            ops.push(CommitOp::DeleteEdge {
                                actor: caller.principal.clone(),
                                src: latest.id.clone(),
                                dst: Handle::Node(old_pid.to_string()),
                                kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
                            });
                        }
                    }
                }
                if !pid_clean.is_empty() {
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: latest.id.clone(),
                        dst: Handle::Node(pid_clean.to_string()),
                        kind: Some(EDGE_KIND_SUBTASK_OF.to_string()),
                    });
                }

                let lock_parent = if pid_clean.is_empty() {
                    None
                } else {
                    Some(pid_clean.to_string())
                };
                if req.pin_parent == Some(true)
                    || (pid_clean.is_empty() && req.pin_parent != Some(false))
                {
                    if let Some(obj) = body.as_object_mut() {
                        obj.insert(
                            "parent_lock".into(),
                            serde_json::to_value(&ParentLock {
                                locked_by: caller.principal.as_str().to_string(),
                                locked_at_ms: now_ms,
                                parent_id: lock_parent,
                            })
                            .map_err(|e| e.to_string())?,
                        );
                    }
                    if !has_tag(&new_tags, TAG_MANUAL) {
                        new_tags.push(TAG_MANUAL.to_string());
                    }
                    node_dirty = true;
                } else if req.pin_parent == Some(false) {
                    if let Some(obj) = body.as_object_mut() {
                        obj.remove("parent_lock");
                    }
                    node_dirty = true;
                }
            }

            if node_dirty {
                ops.push(CommitOp::PutNode {
                    id: Some(latest.id.clone()),
                    tags: new_tags,
                    owner: OMITTED_ACTOR.to_string(),
                    body,
                });
            }

            for d in &req.add_depends_on {
                let c = d.trim();
                if !c.is_empty() {
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: latest.id.clone(),
                        dst: Handle::Node(c.to_string()),
                        kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
                    });
                }
            }
            for d in &req.remove_depends_on {
                let c = d.trim();
                if !c.is_empty() {
                    ops.push(CommitOp::DeleteEdge {
                        actor: caller.principal.clone(),
                        src: latest.id.clone(),
                        dst: Handle::Node(c.to_string()),
                        kind: Some(EDGE_KIND_DEPENDS_ON.to_string()),
                    });
                }
            }
            for o in &req.add_origins {
                let c = o.trim();
                if !c.is_empty() {
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: latest.id.clone(),
                        dst: parse_handle_or_node(c)?,
                        kind: Some(EDGE_KIND_DERIVED_FROM.to_string()),
                    });
                }
            }
            for o in &req.remove_origins {
                let c = o.trim();
                if !c.is_empty() {
                    ops.push(CommitOp::DeleteEdge {
                        actor: caller.principal.clone(),
                        src: latest.id.clone(),
                        dst: parse_handle_or_node(c)?,
                        kind: Some(EDGE_KIND_DERIVED_FROM.to_string()),
                    });
                }
            }
            for r in &req.add_relates_to {
                let c = r.trim();
                if !c.is_empty() {
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: latest.id.clone(),
                        dst: parse_handle_or_node(c)?,
                        kind: Some(EDGE_KIND_RELATES_TO.to_string()),
                    });
                }
            }
            for r in &req.remove_relates_to {
                let c = r.trim();
                if !c.is_empty() {
                    ops.push(CommitOp::DeleteEdge {
                        actor: caller.principal.clone(),
                        src: latest.id.clone(),
                        dst: parse_handle_or_node(c)?,
                        kind: Some(EDGE_KIND_RELATES_TO.to_string()),
                    });
                }
            }

            ops.push(CommitOp::EmitEvent {
                kind: EVENT_TASK_UPDATED.into(),
                target: latest.id.clone(),
                payload: json!({ "task_id": latest.id, "dag_epoch": dag_epoch }),
                actor: caller.principal.as_str().to_string(),
            });

            match self.store.commit_as(caller, &preconditions, &ops) {
                Ok(_) => {
                    let refreshed = self.get_live_task_node(&cur.id)?;
                    return Ok(TaskLinkResp {
                        task: node_to_task(&refreshed)?,
                        dag_epoch,
                    });
                }
                Err(CommitError::PreconditionFailed(_))
                    if req.expected_version.is_none() && mutates_dag && attempt + 1 < MAX_CAS_RETRIES =>
                {
                    continue;
                }
                Err(e) => return Err(format_commit_err(e)),
            }
        }
        Err("task_link exceeded CAS retry budget".into())
    }

    pub fn decide(&self, caller: &Caller, req: TaskDecideReq) -> Result<TaskDecideResp, String> {
        decide_task_in_store(&self.store, caller, req)
    }

    pub fn readiness(&self, req: TaskReadinessReq) -> Result<TaskReadiness, String> {
        compute_task_readiness(&self.store, &req.task_id)
    }
}

pub fn decide_task_in_store(
    store: &Store,
    caller: &Caller,
    req: TaskDecideReq,
) -> Result<TaskDecideResp, String> {
    let cur = get_live_task_node_in_store(store, &req.task_id)?;
    let expected_ver = req.expected_version.unwrap_or(cur.version);
    let prev_status = status_of_node(&cur);
    let now_ms = now_unix_ms();

    let mut body = cur.body.clone();
    let Some(obj) = body.as_object_mut() else {
        return Err("task body is not an object".into());
    };
    let mut new_tags = cur.tags.clone();
    let (ev_kind, ev_payload): (&str, Value);

    match req.action {
        TaskDecideAction::Open => {
            if has_open_decision(&cur.body) {
                return Err(format!("task '{}' already has an open decision", cur.id));
            }
            let question = clean_multiline(
                "question",
                req.question.as_deref().unwrap_or(""),
                MAX_TASK_SUMMARY_CHARS,
            )?;
            if question.is_empty() {
                return Err("question must not be empty when action='open'".into());
            }
            let dec_id = req
                .decision_id
                .as_deref()
                .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("dec-{}-{}", cur.version, now_ms));
                let resume = req.resume_status.unwrap_or(if prev_status == TaskStatus::NeedsDecision {
                    TaskStatus::Todo
                } else {
                    prev_status
                });
                let dec = TaskDecision {
                    id: dec_id.clone(),
                    kind: req.kind.unwrap_or(DecisionKind::Question),
                    question: question.clone(),
                    options: req
                        .options
                        .into_iter()
                        .map(|o| o.trim().to_string())
                        .filter(|o| !o.is_empty())
                        .collect(),
                    requested_by: caller.principal.as_str().to_string(),
                    requested_at_ms: now_ms,
                    resume_status: resume,
                    message_id: None,
                    inbox_id: req.inbox_id.clone(),
                };
                obj.insert(
                    "decision".into(),
                    serde_json::to_value(&dec).map_err(|e| e.to_string())?,
                );
                obj.insert("status".into(), json!(TaskStatus::NeedsDecision.as_str()));
                new_tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS));
                new_tags.push(TaskStatus::NeedsDecision.tag().to_string());
                ev_kind = EVENT_TASK_NEEDS_DECISION;
                ev_payload = json!({
                    "task_id": cur.id,
                    "decision_id": dec_id,
                    "question": question,
                });
            }
            TaskDecideAction::Resolve => {
                let open_val = obj
                    .get("decision")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .ok_or_else(|| format!("task '{}' has no open decision to resolve", cur.id))?;
                let open_dec: TaskDecision = serde_json::from_value(open_val)
                    .map_err(|e| format!("corrupt open decision on '{}': {e}", cur.id))?;
                if let Some(ref want_id) = req.decision_id {
                    if want_id.trim() != open_dec.id {
                        return Err(format!(
                            "PreconditionFailed: open decision id is '{}', not '{}'",
                            open_dec.id,
                            want_id.trim()
                        ));
                    }
                }
                let answer = clean_multiline(
                    "answer",
                    req.answer.as_deref().unwrap_or(""),
                    MAX_TASK_SUMMARY_CHARS,
                )?;
                if answer.is_empty() {
                    return Err("answer must not be empty when action='resolve'".into());
                }

                let mut hist: Vec<TaskDecisionRecord> = obj
                    .get("decision_history")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                hist.push(TaskDecisionRecord {
                    id: open_dec.id.clone(),
                    kind: open_dec.kind,
                    question: open_dec.question,
                    answer: answer.clone(),
                    resolved_by: caller.principal.as_str().to_string(),
                    resolved_at_ms: now_ms,
                    message_id: open_dec.message_id,
                    inbox_id: req.inbox_id.or(open_dec.inbox_id),
                });
                if hist.len() > MAX_DECISION_HISTORY {
                    let drop_n = hist.len() - MAX_DECISION_HISTORY;
                    hist.drain(..drop_n);
                }
                obj.remove("decision");
                obj.insert(
                    "decision_history".into(),
                    serde_json::to_value(&hist).map_err(|e| e.to_string())?,
                );

                let child_edges = store.edge_list_kind(
                    None,
                    Some(&Handle::Node(cur.id.clone()).as_str()),
                    Some(EDGE_KIND_SUBTASK_OF),
                )?;
                let mut has_live_children = false;
                let mut active_child_statuses = Vec::new();
                for ce in child_edges {
                    if let Some(cn) = store.node_get(&ce.src)? {
                        if !cn.deleted && has_tag(&cn.tags, TAG_TASK) {
                            has_live_children = true;
                            let cs = status_of_node(&cn);
                            if cs != TaskStatus::Archived {
                                active_child_statuses.push(cs);
                            }
                        }
                    }
                }
                let next_status = if has_live_children {
                    obj.remove("blocked_kind");
                    obj.remove("blocked_reason");
                    compute_container_status(false, &active_child_statuses)
                } else {
                    let desired = req.resume_status.unwrap_or(open_dec.resume_status);
                    if desired.requires_prerequisites_done()
                        && !compute_task_readiness(store, &cur.id)?.ready
                    {
                        obj.insert("blocked_kind".into(), json!(BlockedKind::Dependency));
                        TaskStatus::Blocked
                    } else {
                        if desired == TaskStatus::Blocked {
                            if !obj.contains_key("blocked_kind") {
                                obj.insert("blocked_kind".into(), json!(BlockedKind::Owner));
                            }
                        } else {
                            obj.remove("blocked_kind");
                            obj.remove("blocked_reason");
                        }
                        desired
                    }
                };

                obj.insert("status".into(), json!(next_status.as_str()));
                new_tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS));
                new_tags.push(next_status.tag().to_string());
                ev_kind = EVENT_TASK_DECIDED;
                ev_payload = json!({
                    "task_id": cur.id,
                    "decision_id": open_dec.id,
                    "answer": answer,
                    "status": next_status.as_str(),
                });
            }
        }

        new_tags.sort();
        new_tags.dedup();

        let res = store
            .commit_as(
                caller,
                &[Precondition::NodeVersion {
                    id: cur.id.clone(),
                    expected: expected_ver,
                }],
                &[
                    CommitOp::PutNode {
                        id: Some(cur.id.clone()),
                        tags: new_tags,
                        owner: OMITTED_ACTOR.to_string(),
                        body,
                    },
                    CommitOp::EmitEvent {
                        kind: ev_kind.into(),
                        target: cur.id.clone(),
                        payload: ev_payload,
                        actor: caller.principal.as_str().to_string(),
                    },
                ],
            )
            .map_err(format_commit_err)?;
        let node = res
            .nodes
            .into_iter()
            .find(|n| n.id == cur.id)
            .ok_or_else(|| "missing task node after decide".to_string())?;
        Ok(TaskDecideResp {
            task: node_to_task(&node)?,
        })
    }

/// Optional `task_freshness` policy (`cron.tick` sweep emitting bounded `trace.task_nudge`).
#[derive(Clone)]
pub struct TaskFreshness {
    pub config: TaskFreshnessConfig,
    pub store: Option<Arc<Store>>,
    last_nudged_ms: Arc<Mutex<BTreeMap<String, i64>>>,
}

impl TaskFreshness {
    pub fn new(config: TaskFreshnessConfig, store: Option<Arc<Store>>) -> Self {
        Self {
            config,
            store,
            last_nudged_ms: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn sweep_with_now(&self, store: &Store, now_ms: i64) -> Result<Vec<Event>, String> {
        if !self.config.enabled {
            return Ok(Vec::new());
        }
        let tasks = load_active_tasks(store)?;
        let mut guard = self
            .last_nudged_ms
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut events = Vec::new();
        let mut nudged = 0usize;
        for n in tasks {
            if is_container_node(&n) {
                continue;
            }
            let st = status_of_node(&n);
            if !st.is_active() {
                continue;
            }
            let updated_ms = n.updated_at;
            if now_ms.saturating_sub(updated_ms) < self.config.stale_after_ms {
                continue;
            }
            if let Some(&prev_ms) = guard.get(&n.id) {
                if now_ms.saturating_sub(prev_ms) < self.config.cooldown_ms {
                    continue;
                }
            }
            guard.insert(n.id.clone(), now_ms);
            let age_ms = now_ms.saturating_sub(updated_ms);
            events.push(Event::new(
                EVENT_TRACE_TASK_NUDGE,
                json!({
                    "task_id": n.id,
                    "status": st.as_str(),
                    "age_ms": age_ms,
                }),
            ));
            events.push(stale_pulse_signal_for_node(&n, age_ms, now_ms));
            nudged += 1;
            if nudged >= self.config.max_nudges_per_sweep {
                break;
            }
        }
        Ok(events)
    }
}

impl Plugin for TaskFreshness {
    fn name(&self) -> &str {
        TASK_FRESHNESS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.config.enabled {
            return Ok(());
        }
        let freshness = self.clone();
        ctx.func(annotate_contract(
            Func::on(TASK_FRESHNESS_NAME, [EVENT_CRON_TICK], move |_inp: Input, _sf| {
                let freshness = freshness.clone();
                async move {
                    let Some(ref st) = freshness.store else {
                        return Ok(Output::default());
                    };
                    let evs = freshness.sweep_with_now(st, now_unix_ms())?;
                    let mut out = Output::default();
                    for ev in evs {
                        out = out.with_emit(ev);
                    }
                    Ok(out)
                }
            }),
            "Optional bounded trace.task_nudge fallback on cron.tick when pulse is absent.",
            &[EVENT_TRACE_TASK_NUDGE],
            &["node:*", "nodes?*", "edges?*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}
