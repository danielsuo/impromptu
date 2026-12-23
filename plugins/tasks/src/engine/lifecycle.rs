//! Task DAG/provenance linking (`task_link`) and decision transitions (`task_decide`).

use super::{
    get_live_task_node_in_store, node_to_task, now_unix_ms, parse_handle_or_node, MAX_CAS_RETRIES,
};
use crate::dag::{compute_container_status, compute_task_readiness, format_commit_err};
use crate::types::{
    build_dag_epoch_bump, clean_multiline, has_open_decision, has_tag, parse_node_handle,
    read_dag_epoch_state, status_of_node, BlockedKind, DecisionKind, ParentLock, TaskDecideAction,
    TaskDecideReq, TaskDecideResp, TaskDecision, TaskDecisionRecord, TaskLinkReq, TaskLinkResp,
    TaskStatus, EDGE_KIND_DEPENDS_ON, EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO,
    EDGE_KIND_SUBTASK_OF, EVENT_TASK_DECIDED, EVENT_TASK_NEEDS_DECISION, EVENT_TASK_UPDATED,
    MAX_DECISION_HISTORY, MAX_TASK_SUMMARY_CHARS, TAG_MANUAL, TAG_PREFIX_STATUS, TAG_TASK,
    TASKS_DAG_EPOCH_NODE_ID,
};
use impromptu_store::{Caller, CommitError, CommitOp, Handle, Precondition, Store, OMITTED_ACTOR};
use serde_json::{json, Value};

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
