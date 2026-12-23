//! Migrated `goal_upsert` container projection onto canonical `plugins/tasks` `task` nodes and
//! `tasks:seq` (no secondary `swarm:task_seq` counter, no duplicate `task_create`/`task_update`).

use crate::edges::{
    append_origin_edge_ops, apply_origin_plan_to_body, plan_origin_mutation,
    EDGE_KIND_DERIVED_FROM, TAG_TASK,
};
use crate::goal_sync::{
    goal_steps, goal_timeline, map_goal_sync_commit_error, GoalOutcome, GoalStatus, GoalUpsertReq,
    TAG_GOAL,
};
use crate::process::now_epoch_ms;
use crate::store_util::{has_tag, status_tags};
use impromptu_store::backend::normalize_tag;
use impromptu_store::{Caller, CommitError, CommitOp, Handle, Node, Precondition, Store};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(crate) const EDGE_KIND_SUBTASK_OF: &str = "subtask_of";
pub(crate) const TASKS_MIGRATION_V1_NODE_ID: &str = "tasks:migration_v1";
pub(crate) const TASKS_SEQ_NODE_ID: &str = "tasks:seq";
pub(crate) const TASKS_DAG_EPOCH_NODE_ID: &str = "tasks:dag_epoch";
pub(crate) const TAG_TASK_CONTAINER: &str = "task:container";
const TAG_MANUAL: &str = "manual";
const TAG_STATE: &str = "state";
const TAG_PREFIX_PRIORITY: &str = "priority:";
const TAG_PREFIX_CHANNEL: &str = "channel:";
const TAG_PREFIX_STATUS: &str = "status:";

const EVENT_TASK_CREATED: &str = "task.created";
const EVENT_TASK_UPDATED: &str = "task.updated";
const EVENT_TASK_DONE: &str = "task.done";
const EVENT_TASK_REOPENED: &str = "task.reopened";
const EVENT_TASK_NEEDS_DECISION: &str = "task.needs_decision";
const EVENT_TASK_DECIDED: &str = "task.decided";

const MAX_CAS_RETRIES: usize = 8;
const MAX_DECISION_HISTORY: usize = 50;

fn parse_task_seq_id(id: &str) -> Option<u64> {
    let suffix = id.strip_prefix("task-")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u64>().ok()
}

fn read_seq_state(node: Option<&Node>) -> (u64, u64, Option<String>) {
    match node.filter(|n| !n.deleted) {
        Some(n) => {
            let max_seq = n.body.get("max_seq").and_then(Value::as_u64).unwrap_or(0);
            (max_seq, n.version, Some(n.owner.clone()))
        }
        None => (0, 0, None),
    }
}

fn bootstrap_legacy_seq_max_in_store(store: &Store) -> Result<u64, String> {
    let mut max_seq = 0u64;
    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    loop {
        let entries = store
            .tag_entries_page(TAG_TASK, before_ts, before_id.as_deref(), Some(5000))
            .map_err(|e| e.to_string())?;
        if entries.is_empty() {
            break;
        }
        let n = entries.len();
        for ent in &entries {
            if let Some(num) = parse_task_seq_id(&ent.node_id) {
                max_seq = max_seq.max(num);
            }
        }
        if n < 5000 {
            break;
        }
        let last = &entries[n - 1];
        before_ts = Some(last.created_at);
        before_id = Some(last.node_id.clone());
    }
    Ok(max_seq)
}

fn build_seq_put_op(existing_owner: Option<&str>, actor: &str, max_seq: u64, now_ms: i64) -> CommitOp {
    CommitOp::PutNode {
        id: Some(TASKS_SEQ_NODE_ID.to_string()),
        tags: vec![TAG_STATE.to_string()],
        owner: existing_owner.unwrap_or(actor).to_string(),
        body: json!({ "max_seq": max_seq, "updated_at_ms": now_ms }),
    }
}

fn task_seq_occupied_in_store(store: &Store, id: &str) -> Result<bool, String> {
    if store.node_get(id).map_err(|e| e.to_string())?.is_some() {
        return Ok(true);
    }
    let dst = Handle::Node(id.to_string()).as_str();
    if !store.edge_list(None, Some(&dst)).map_err(|e| e.to_string())?.is_empty() {
        return Ok(true);
    }
    Ok(!store.edge_list(Some(id), None).map_err(|e| e.to_string())?.is_empty())
}

pub(crate) fn allocate_task_id_and_seq_op_in_store(
    store: &Store,
    actor: &str,
    now_ms: i64,
) -> Result<(String, Precondition, CommitOp), String> {
    let seq_node = store.node_get(TASKS_SEQ_NODE_ID).map_err(|e| e.to_string())?;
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

pub(crate) fn build_dag_epoch_bump(
    existing: Option<&Node>,
    actor: &str,
    now_ms: i64,
) -> (Precondition, CommitOp, u64) {
    let (epoch, version, existing_owner) = match existing.filter(|n| !n.deleted) {
        Some(n) => (
            n.body.get("epoch").and_then(Value::as_u64).unwrap_or(0),
            n.version,
            Some(n.owner.clone()),
        ),
        None => (0, 0, None),
    };
    let next_epoch = epoch.saturating_add(1).max(1);
    let pre = Precondition::NodeVersion {
        id: TASKS_DAG_EPOCH_NODE_ID.to_string(),
        expected: version,
    };
    let op = CommitOp::PutNode {
        id: Some(TASKS_DAG_EPOCH_NODE_ID.to_string()),
        tags: vec![TAG_STATE.to_string()],
        owner: existing_owner.as_deref().unwrap_or(actor).to_string(),
        body: json!({ "epoch": next_epoch, "updated_at_ms": now_ms }),
    };
    (pre, op, next_epoch)
}

fn task_status_of_node(node: &Node) -> &str {
    for t in &node.tags {
        if let Some(rest) = t.strip_prefix(TAG_PREFIX_STATUS) {
            return rest;
        }
    }
    node.body.get("status").and_then(Value::as_str).unwrap_or("todo")
}

fn task_status_to_goal_status(st: &str) -> GoalStatus {
    match st {
        "needs_decision" | "blocked" => GoalStatus::WaitingOnHuman,
        "done" => GoalStatus::Shipped,
        "archived" => GoalStatus::Archived,
        _ => GoalStatus::Active,
    }
}

fn goal_status_to_task_status_str(st: GoalStatus) -> &'static str {
    match st {
        GoalStatus::Active => "todo",
        GoalStatus::WaitingOnHuman => "needs_decision",
        GoalStatus::Shipped => "done",
        GoalStatus::Archived => "archived",
    }
}

fn has_open_decision(obj: &serde_json::Map<String, Value>) -> bool {
    obj.get("decision").is_some_and(|v| !v.is_null())
}

fn set_status_tag(tags: &mut Vec<String>, status: &str) {
    tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_STATUS));
    tags.push(format!("{TAG_PREFIX_STATUS}{status}"));
    tags.sort();
    tags.dedup();
}

pub(crate) struct TasksGoalUpsert<'a> {
    pub explicit_id: Option<String>,
    pub existing: Option<&'a Node>,
    pub req: &'a GoalUpsertReq,
    pub add_steps: &'a BTreeSet<String>,
    pub remove_steps: &'a BTreeSet<String>,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub owner: Option<Option<String>>,
    pub allocate_pm_owner: bool,
    pub channel: Option<String>,
    pub tags: Option<Vec<String>>,
}

fn link_step_parent(
    store: &Store,
    caller: &Caller,
    task_id: &str,
    parent_id: &str,
    now_ms: i64,
) -> Result<(), CommitError> {
    for _ in 0..MAX_CAS_RETRIES {
        let latest = store
            .node_get(task_id)
            .map_err(CommitError::Backend)?
            .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
            .ok_or_else(|| CommitError::Validation(format!("task '{task_id}' not found")))?;
        let epoch_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID).map_err(CommitError::Backend)?;
        let (ep_pre, ep_op, _) =
            build_dag_epoch_bump(epoch_node.as_ref(), caller.principal.as_str(), now_ms);
        let preconditions = vec![
            Precondition::NodeVersion {
                id: latest.id.clone(),
                expected: latest.version,
            },
            ep_pre,
        ];
        let mut ops = vec![ep_op];
        let pid_clean = parent_id.trim();
        for old_e in store
            .edge_list_kind(Some(&latest.id), None, Some(EDGE_KIND_SUBTASK_OF))
            .map_err(CommitError::Backend)?
        {
            if let Some(old_pid) = old_e.dst.strip_prefix("node:").map(str::trim) {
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
        let mut body = latest.body.clone();
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "parent_lock".into(),
                json!({
                    "locked_by": caller.principal.as_str(),
                    "locked_at_ms": now_ms,
                    "parent_id": if pid_clean.is_empty() { Value::Null } else { json!(pid_clean) },
                }),
            );
        }
        ops.push(CommitOp::PutNode {
            id: Some(latest.id.clone()),
            tags: latest.tags.clone(),
            owner: latest.owner.clone(),
            body,
        });
        match store.commit_as(caller, &preconditions, &ops) {
            Ok(_) => return Ok(()),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(map_goal_sync_commit_error(e)),
        }
    }
    Err(CommitError::PreconditionFailed(
        "link_step_parent exceeded CAS retry budget".into(),
    ))
}

pub(crate) fn goal_upsert_via_tasks(
    store: &Store,
    actor: &str,
    args: TasksGoalUpsert<'_>,
) -> Result<GoalOutcome, CommitError> {
    let TasksGoalUpsert {
        explicit_id,
        existing,
        req,
        add_steps,
        remove_steps,
        title: title_arg,
        summary: summary_arg,
        owner: owner_arg,
        allocate_pm_owner,
        channel: channel_arg,
        tags: tags_arg,
    } = args;
    let commit_caller = Caller::new(actor);
    let created = existing.is_none();
    let now_ms = now_epoch_ms();

    let mut node = match existing {
        None => {
            let title = title_arg.ok_or_else(|| {
                CommitError::Validation("title is required when creating a goal".into())
            })?;
            let wants_decision = req.status == Some(GoalStatus::WaitingOnHuman);
            let status_str = match req.status {
                Some(GoalStatus::WaitingOnHuman) => "needs_decision",
                Some(GoalStatus::Shipped) if !add_steps.is_empty() => "todo",
                Some(other) => goal_status_to_task_status_str(other),
                None => "todo",
            };
            let priority = 2u8;
            let mut tags = vec![
                TAG_TASK.to_string(),
                format!("{TAG_PREFIX_STATUS}{status_str}"),
                format!("{TAG_PREFIX_PRIORITY}{priority}"),
            ];
            if let Some(ref ch) = channel_arg {
                tags.push(format!("{TAG_PREFIX_CHANNEL}{}", ch.to_ascii_lowercase()));
            }
            if add_steps.is_empty() {
                tags.push(TAG_MANUAL.to_string());
            }
            if let Some(extra_tags) = tags_arg {
                for raw in extra_tags {
                    if let Ok(nt) = normalize_tag(&raw) {
                        if nt != TAG_GOAL
                            && !nt.starts_with(TAG_PREFIX_STATUS)
                            && !nt.starts_with(TAG_PREFIX_PRIORITY)
                            && !nt.starts_with(TAG_PREFIX_CHANNEL)
                            && nt != TAG_TASK_CONTAINER
                            && !tags.contains(&nt)
                        {
                            tags.push(nt);
                        }
                    }
                }
            }
            tags.sort();
            tags.dedup();

            let mut body_obj = serde_json::Map::new();
            body_obj.insert("title".into(), json!(title));
            if let Some(ref s) = summary_arg.as_deref().filter(|s| !s.is_empty()) {
                body_obj.insert("summary".into(), json!(s));
            }
            body_obj.insert("status".into(), json!(status_str));
            body_obj.insert("priority".into(), json!(priority));
            if let Some(Some(ref o)) = owner_arg {
                body_obj.insert("owner".into(), json!(o));
            }
            if let Some(ref ch) = channel_arg {
                body_obj.insert("channel".into(), json!(ch));
            }
            let dec_id_opt = if wants_decision {
                let dec_id = format!("dec-0-{now_ms}");
                body_obj.insert(
                    "decision".into(),
                    json!({
                        "id": dec_id,
                        "kind": "question",
                        "question": title,
                        "options": [],
                        "requested_by": actor,
                        "requested_at_ms": now_ms,
                        "resume_status": "todo",
                        "message_id": Value::Null,
                        "inbox_id": Value::Null,
                    }),
                );
                Some(dec_id)
            } else {
                None
            };

            let mut created_node = None;
            for _ in 0..MAX_CAS_RETRIES {
                let mut pre = Vec::new();
                let mut ops = Vec::new();
                let id = if let Some(ref eid) = explicit_id {
                    pre.push(Precondition::NodeVersion {
                        id: eid.clone(),
                        expected: 0,
                    });
                    if let Some(seq_n) = parse_task_seq_id(eid) {
                        let seq_node = store
                            .node_get(TASKS_SEQ_NODE_ID)
                            .map_err(|e| CommitError::Backend(e.to_string()))?;
                        let (mut cur_max, seq_ver, existing_owner) =
                            read_seq_state(seq_node.as_ref());
                        if seq_ver == 0 {
                            cur_max = cur_max.max(
                                bootstrap_legacy_seq_max_in_store(store)
                                    .map_err(CommitError::Backend)?,
                            );
                        }
                        let next_max = cur_max.max(seq_n);
                        if seq_ver == 0 || next_max > cur_max {
                            pre.push(Precondition::NodeVersion {
                                id: TASKS_SEQ_NODE_ID.to_string(),
                                expected: seq_ver,
                            });
                            ops.push(build_seq_put_op(
                                existing_owner.as_deref(),
                                actor,
                                next_max,
                                now_ms,
                            ));
                        }
                    }
                    eid.clone()
                } else {
                    let (nid, sp, so) = allocate_task_id_and_seq_op_in_store(store, actor, now_ms)
                        .map_err(CommitError::Backend)?;
                    pre.push(sp);
                    ops.push(so);
                    nid
                };
                let origin_plan = plan_origin_mutation(
                    store,
                    Some(&id),
                    None,
                    req.origin_message_id.as_deref(),
                    &req.add_origins,
                    &req.remove_origins,
                )?;
                let mut final_body = Value::Object(body_obj.clone());
                if let Some(obj) = final_body.as_object_mut() {
                    if allocate_pm_owner {
                        let pm_owner = crate::goal_pm::allocate_pm_actor_id(store, &id)
                            .map_err(CommitError::Backend)?;
                        obj.insert("owner".into(), json!(pm_owner));
                    }
                    apply_origin_plan_to_body(obj, &origin_plan);
                }
                ops.push(CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: tags.clone(),
                    owner: actor.to_string(),
                    body: final_body,
                });
                append_origin_edge_ops(&mut ops, actor, &id, &origin_plan);
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_CREATED.into(),
                    target: id.clone(),
                    payload: json!({
                        "task_id": id,
                        "title": title,
                        "status": status_str,
                        "parent_id": Value::Null,
                    }),
                    actor: actor.to_string(),
                });
                if let Some(ref dec_id) = dec_id_opt {
                    ops.push(CommitOp::EmitEvent {
                        kind: EVENT_TASK_NEEDS_DECISION.into(),
                        target: id.clone(),
                        payload: json!({
                            "task_id": id,
                            "decision_id": dec_id,
                            "question": title,
                        }),
                        actor: actor.to_string(),
                    });
                }
                match store.commit_as(&commit_caller, &pre, &ops) {
                    Ok(res) => {
                        created_node = res.nodes.into_iter().find(|n| n.id == id);
                        break;
                    }
                    Err(CommitError::PreconditionFailed(_)) if explicit_id.is_none() => continue,
                    Err(e) => return Err(map_goal_sync_commit_error(e)),
                }
            }
            created_node.ok_or_else(|| {
                CommitError::PreconditionFailed("goal_upsert create exceeded CAS retry budget".into())
            })?
        }
        Some(cur) => {
            let cur_status = task_status_of_node(cur).to_string();
            let existing_steps = goal_steps(store, &cur.id).map_err(CommitError::Backend)?;
            let is_container = has_tag(&cur.tags, TAG_TASK_CONTAINER)
                || !add_steps.is_empty()
                || !existing_steps.is_empty();
            let mut body = cur.body.clone();
            let obj = body.as_object_mut().ok_or_else(|| {
                CommitError::Validation(format!("task '{}' body is not an object", cur.id))
            })?;
            let mut new_tags = cur.tags.clone();
            let mut ops = Vec::new();
            let expected_ver = req.expected_version.unwrap_or(cur.version);
            let pre = vec![Precondition::NodeVersion {
                id: cur.id.clone(),
                expected: expected_ver,
            }];

            if let Some(ref t) = title_arg {
                obj.insert("title".into(), json!(t));
            }
            if let Some(ref s) = summary_arg {
                if s.is_empty() {
                    obj.remove("summary");
                } else {
                    obj.insert("summary".into(), json!(s));
                }
            }
            if allocate_pm_owner {
                // Preserve an already-assigned distinct `pm-<id>` shepherd idempotently.
                let pm_owner = match crate::goal_pm::node_declared_pm_owner(cur) {
                    Some(existing_pm) => existing_pm,
                    None => crate::goal_pm::allocate_pm_actor_id(store, &cur.id)
                        .map_err(CommitError::Backend)?,
                };
                obj.insert("owner".into(), json!(pm_owner));
            } else if let Some(ref owner_opt) = owner_arg {
                match owner_opt {
                    Some(o) => {
                        obj.insert("owner".into(), json!(o));
                    }
                    None => {
                        obj.remove("owner");
                    }
                }
            }
            if let Some(ref ch) = channel_arg {
                obj.insert("channel".into(), json!(ch));
                new_tags.retain(|t| !t.to_ascii_lowercase().starts_with(TAG_PREFIX_CHANNEL));
                new_tags.push(format!("{TAG_PREFIX_CHANNEL}{}", ch.to_ascii_lowercase()));
            }
            if let Some(ref extra_tags) = tags_arg {
                let mut preserved: Vec<String> = new_tags
                    .iter()
                    .filter(|t| {
                        let low = t.to_ascii_lowercase();
                        low == TAG_TASK
                            || low == TAG_TASK_CONTAINER
                            || low == TAG_MANUAL
                            || low.starts_with(TAG_PREFIX_STATUS)
                            || low.starts_with(TAG_PREFIX_PRIORITY)
                            || low.starts_with(TAG_PREFIX_CHANNEL)
                            || crate::waiting::is_waiting_tag(&low)
                            || low.starts_with("wl:")
                    })
                    .cloned()
                    .collect();
                for raw in extra_tags {
                    if let Ok(nt) = normalize_tag(raw) {
                        if nt != TAG_GOAL && !preserved.contains(&nt) {
                            preserved.push(nt);
                        }
                    }
                }
                new_tags = preserved;
            }

            let origin_plan = plan_origin_mutation(
                store,
                Some(&cur.id),
                Some(obj),
                req.origin_message_id.as_deref(),
                &req.add_origins,
                &req.remove_origins,
            )?;
            apply_origin_plan_to_body(obj, &origin_plan);
            append_origin_edge_ops(&mut ops, actor, &cur.id, &origin_plan);

            let mut next_status = cur_status.clone();
            if req.status.is_some_and(|s| s != GoalStatus::WaitingOnHuman) && has_open_decision(obj)
            {
                let open_val = obj.remove("decision").unwrap();
                let mut hist: Vec<Value> = obj
                    .get("decision_history")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let dec_id = open_val
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("dec")
                    .to_string();
                let resume = match req.status {
                    Some(GoalStatus::Shipped) => "done".to_string(),
                    Some(GoalStatus::Active) => "todo".to_string(),
                    _ => open_val
                        .get("resume_status")
                        .and_then(Value::as_str)
                        .unwrap_or("todo")
                        .to_string(),
                };
                hist.push(json!({
                    "id": dec_id,
                    "kind": open_val.get("kind").cloned().unwrap_or_else(|| json!("question")),
                    "question": open_val.get("question").cloned().unwrap_or_else(|| json!("")),
                    "answer": "resolved",
                    "resolved_by": actor,
                    "resolved_at_ms": now_ms,
                    "message_id": open_val.get("message_id").cloned().unwrap_or(Value::Null),
                    "inbox_id": open_val.get("inbox_id").cloned().unwrap_or(Value::Null),
                }));
                if hist.len() > MAX_DECISION_HISTORY {
                    let drop_n = hist.len() - MAX_DECISION_HISTORY;
                    hist.drain(..drop_n);
                }
                obj.insert("decision_history".into(), Value::Array(hist));
                next_status = if is_container && req.status == Some(GoalStatus::Active) {
                    "todo".to_string()
                } else {
                    resume
                };
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_DECIDED.into(),
                    target: cur.id.clone(),
                    payload: json!({ "task_id": cur.id, "decision_id": dec_id, "answer": "resolved" }),
                    actor: actor.to_string(),
                });
            } else if req.status == Some(GoalStatus::WaitingOnHuman) && !has_open_decision(obj) {
                let q = title_arg
                    .clone()
                    .filter(|s| !s.is_empty())
                    .or_else(|| obj.get("title").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| cur.id.clone());
                let dec_id = format!("dec-{}-{now_ms}", cur.version);
                let resume = if cur_status == "needs_decision" { "todo" } else { &cur_status };
                obj.insert(
                    "decision".into(),
                    json!({
                        "id": dec_id,
                        "kind": "question",
                        "question": q,
                        "options": [],
                        "requested_by": actor,
                        "requested_at_ms": now_ms,
                        "resume_status": resume,
                        "message_id": Value::Null,
                        "inbox_id": Value::Null,
                    }),
                );
                next_status = "needs_decision".to_string();
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TASK_NEEDS_DECISION.into(),
                    target: cur.id.clone(),
                    payload: json!({ "task_id": cur.id, "decision_id": dec_id, "question": q }),
                    actor: actor.to_string(),
                });
            } else if let Some(st) = req.status {
                if !(is_container && matches!(st, GoalStatus::Active | GoalStatus::Shipped)) {
                    next_status = goal_status_to_task_status_str(st).to_string();
                }
            }

            if next_status != cur_status || !status_tags(&new_tags).iter().any(|s| s == &next_status) {
                obj.insert("status".into(), json!(next_status));
                set_status_tag(&mut new_tags, &next_status);
            }
            new_tags.sort();
            new_tags.dedup();
            ops.push(CommitOp::PutNode {
                id: Some(cur.id.clone()),
                tags: new_tags,
                owner: cur.owner.clone(),
                body,
            });
            let ev_kind = if cur_status == "done" && next_status != "done" {
                EVENT_TASK_REOPENED
            } else if cur_status != "done" && next_status == "done" {
                EVENT_TASK_DONE
            } else {
                EVENT_TASK_UPDATED
            };
            ops.push(CommitOp::EmitEvent {
                kind: ev_kind.into(),
                target: cur.id.clone(),
                payload: json!({
                    "task_id": cur.id,
                    "prev_status": cur_status,
                    "status": next_status,
                }),
                actor: actor.to_string(),
            });
            let res = store
                .commit_as(&commit_caller, &pre, &ops)
                .map_err(map_goal_sync_commit_error)?;
            res.nodes
                .into_iter()
                .find(|n| n.id == cur.id)
                .ok_or_else(|| CommitError::Validation("missing updated task node".into()))?
        }
    };

    for tid in add_steps {
        link_step_parent(store, &commit_caller, tid, &node.id, now_ms)?;
    }
    let expected_parent_dst = Handle::Node(node.id.clone()).as_str();
    for tid in remove_steps {
        let attached_to_this = !store
            .edge_list_kind(
                Some(tid),
                Some(&expected_parent_dst),
                Some(EDGE_KIND_SUBTASK_OF),
            )
            .map_err(CommitError::Backend)?
            .is_empty();
        if attached_to_this {
            link_step_parent(store, &commit_caller, tid, "", now_ms)?;
        }
    }
    if !add_steps.is_empty() || !remove_steps.is_empty() {
        if let Some(refreshed) = store.node_get(&node.id).map_err(CommitError::Backend)? {
            node = refreshed;
        }
    }

    let status = task_status_to_goal_status(task_status_of_node(&node));
    let owner = node
        .body
        .get("owner")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let channel = node
        .body
        .get("channel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let dst = Handle::Node(node.id.clone()).as_str();
    let mut step_ids: BTreeSet<String> = store
        .edge_list_kind(None, Some(&dst), Some(EDGE_KIND_SUBTASK_OF))
        .map_err(CommitError::Backend)?
        .into_iter()
        .map(|e| e.src)
        .collect();
    for s in goal_steps(store, &node.id).map_err(CommitError::Backend)? {
        step_ids.insert(s);
    }
    let origins: Vec<String> = store
        .edge_list_kind(Some(&node.id), None, Some(EDGE_KIND_DERIVED_FROM))
        .map_err(CommitError::Backend)?
        .into_iter()
        .map(|e| e.dst.strip_prefix("node:").unwrap_or(&e.dst).to_string())
        .collect();
    let primary_msg = node
        .body
        .get("origin_message_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| origins.first().cloned());
    let primary_thread = node
        .body
        .get("origin_thread_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let timeline = if req.include_timeline {
        Some(goal_timeline(store, &node.id, 0, None).map_err(CommitError::Backend)?)
    } else {
        None
    };

    Ok(GoalOutcome {
        goal: node,
        status,
        created,
        owner,
        channel,
        steps: step_ids.into_iter().collect(),
        origin_message_id: primary_msg,
        origin_thread_id: primary_thread,
        origins,
        timeline,
    })
}
