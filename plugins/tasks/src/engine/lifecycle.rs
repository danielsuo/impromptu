//! Task DAG/provenance linking (`task_link`) and decision transitions (`task_decide`).

use super::{
    get_live_task_node_in_store, node_to_task, now_unix_ms, parse_handle_or_node, MAX_CAS_RETRIES,
};
use crate::badge::load_active_tasks;
use crate::dag::{compute_container_status, compute_task_readiness, format_commit_err};
use crate::projection::last_progress_ms_of;
use crate::query::{
    last_nudged_at_ms_of, resolve_live_activity_target, resolve_safe_activity_root,
    task_nudge_cooldown_until_ms, TASK_NUDGE_COOLDOWN_MS, TASK_NUDGE_MAX_SKEW_MS,
    TASK_NUDGE_TARGET,
};
use crate::types::{
    build_dag_epoch_bump, clean_multiline, has_open_decision, has_tag, parse_node_handle,
    read_dag_epoch_state, status_of_node, BlockedKind, DecisionKind, ParentLock, TaskDecideAction,
    TaskDecideReq, TaskDecideResp, TaskDecision, TaskDecisionRecord, TaskLinkReq, TaskLinkResp,
    TaskStatus, EDGE_KIND_DEPENDS_ON, EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO,
    EDGE_KIND_REPLIES_TO, EDGE_KIND_SUBTASK_OF, EVENT_TASK_DECIDED, EVENT_TASK_NEEDS_DECISION,
    EVENT_TASK_UPDATED, MAX_DECISION_HISTORY, MAX_TASK_SUMMARY_CHARS, TAG_MANUAL, TAG_PREFIX_STATUS,
    TAG_SUPERSEDED, TAG_TASK, TASKS_DAG_EPOCH_NODE_ID,
};
use impromptu_store::backend::validate_id;
use impromptu_store::{
    Caller, CommitError, CommitOp, Handle, Node, Precondition, Store, OMITTED_ACTOR,
};
use serde_json::{json, Value};

fn clean_opt_multiline(label: &str, raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(s) = raw else { return Ok(None) };
    let cleaned = clean_multiline(label, s, MAX_TASK_SUMMARY_CHARS)?;
    Ok((!cleaned.is_empty()).then_some(cleaned))
}

fn clean_human_decider(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = trimmed.to_ascii_lowercase();
    let Some(id) = lower.strip_prefix("human:") else {
        return Err(format!("decider must be a 'human:<id>' principal, got '{trimmed}'"));
    };
    if id.is_empty()
        || id.len() > 128
        || id.starts_with('.')
        || id.ends_with('.')
        || id.contains("..")
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("invalid decider human id '{trimmed}'"));
    }
    Ok(Some(format!("human:{id}")))
}

/// CAS-binds `body.discussion_thread_id` on a live task when unset (or pointing at a
/// missing/deleted node), returning the canonical winning thread ID without clobbering
/// a concurrent live binding or sibling tags/fields.
pub fn bind_discussion_thread_in_store(
    store: &Store,
    caller: &Caller,
    task_id: &str,
    candidate_thread_id: &str,
) -> Result<String, String> {
    let candidate = validate_id("discussion_thread_id", candidate_thread_id)?.to_string();
    for attempt in 0..MAX_CAS_RETRIES {
        let cur = get_live_task_node_in_store(store, task_id)?;
        if let Some(existing) = cur
            .body
            .get("discussion_thread_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if existing == candidate
                || store.node_get(existing)?.is_some_and(|n| !n.deleted)
            {
                return Ok(existing.to_string());
            }
        }
        match store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: cur.id.clone(),
                expected: cur.version,
            }],
            &[CommitOp::PatchNode {
                id: cur.id.clone(),
                patch: json!({ "discussion_thread_id": candidate }),
                actor: caller.principal.as_str().to_string(),
            }],
        ) {
            Ok(_) => return Ok(candidate),
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_CAS_RETRIES => continue,
            Err(e) => return Err(format_commit_err(e)),
        }
    }
    Err("bind_discussion_thread exceeded CAS retry budget".into())
}

/// Binds a task's `discussion_thread_id` after posting a reply message, skipping the
/// write when already bound to the candidate thread and re-parenting a concurrent lazy
/// `0:1` CAS-loser reply onto the winning thread with a typed `replies_to` edge.
pub fn bind_reply_discussion_thread_in_store(
    store: &Store,
    caller: &Caller,
    task: &Node,
    live_thread_id: Option<&str>,
    reply_msg: &Node,
) -> Result<String, String> {
    let candidate_tid = live_thread_id.unwrap_or(reply_msg.id.as_str());
    let already_bound = task
        .body
        .get("discussion_thread_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        == Some(candidate_tid);
    if already_bound {
        return Ok(candidate_tid.to_string());
    }
    let winner = bind_discussion_thread_in_store(store, caller, &task.id, candidate_tid)?;
    if live_thread_id.is_none() && winner != reply_msg.id {
        let actor = caller.principal.as_str().to_string();
        let _ = store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: reply_msg.id.clone(),
                expected: reply_msg.version,
            }],
            &[
                CommitOp::PatchNode {
                    id: reply_msg.id.clone(),
                    patch: json!({ "thread_id": winner }),
                    actor: actor.clone(),
                },
                CommitOp::PutEdge {
                    actor,
                    src: reply_msg.id.clone(),
                    dst: Handle::Node(winner.clone()),
                    kind: Some(EDGE_KIND_REPLIES_TO.into()),
                },
            ],
        );
    }
    Ok(winner)
}

const PROGRESS_TIMESTAMP_KEYS: &[&str] =
    &["updated_at_ms", "active_form_at_ms", "stage_entered_ms", "submitted_at_ms"];

/// Inputs for recording an unblock nudge timestamp and canonical `activity_thread_id`.
pub struct RecordTaskNudge<'a> {
    pub task_id: &'a str,
    pub live_thread_id: Option<&'a str>,
    pub reply_msg: &'a Node,
    pub nudged_at_ms: i64,
    pub prev_progress_ms: i64,
}

/// CAS-records `body.last_nudged_at_ms` and binds a safe `body.activity_thread_id` after
/// posting an unblock nudge, preserving `last_progress_ms_of` so nudging never masks stall age.
/// Returns `(activity_thread_id, updated_task_version)`.
pub fn record_task_nudge_in_store(
    store: &Store,
    caller: &Caller,
    spec: &RecordTaskNudge<'_>,
) -> Result<(String, u64), String> {
    let actor = caller.principal.as_str().to_string();
    let candidate = validate_id(
        "activity_thread_id",
        spec.live_thread_id.unwrap_or(spec.reply_msg.id.as_str()),
    )?
    .to_string();
    let mut reply_ver = spec.reply_msg.version;
    if spec.live_thread_id.is_none() {
        // Mark a newly created root before binding so concurrent readers recognize it as a
        // dedicated activity root rather than a human-authored origin thread.
        for attempt in 0..MAX_CAS_RETRIES {
            match store.commit_as(
                caller,
                &[Precondition::NodeVersion {
                    id: spec.reply_msg.id.clone(),
                    expected: reply_ver,
                }],
                &[CommitOp::PatchNode {
                    id: spec.reply_msg.id.clone(),
                    patch: json!({
                        "task_activity_root": true,
                        "task_id": spec.task_id,
                        "thread_id": spec.reply_msg.id,
                    }),
                    actor: actor.clone(),
                }],
            ) {
                Ok(res) => {
                    if let Some(n) = res.nodes.iter().find(|n| n.id == spec.reply_msg.id) {
                        reply_ver = n.version;
                    }
                    break;
                }
                Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_CAS_RETRIES => {
                    let Some(fresh) = store.node_get(&spec.reply_msg.id)?.filter(|n| !n.deleted)
                    else {
                        break;
                    };
                    reply_ver = fresh.version;
                }
                Err(e) => return Err(format_commit_err(e)),
            }
        }
    }

    let mut committed: Option<(String, u64)> = None;
    for attempt in 0..MAX_CAS_RETRIES {
        let cur = get_live_task_node_in_store(store, spec.task_id)?;
        let existing_raw = cur
            .body
            .get("activity_thread_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let winner = match existing_raw {
            Some(ex) if ex == candidate => candidate.clone(),
            Some(ex) => resolve_safe_activity_root(store, &cur, ex, false)?
                .map_or_else(|| candidate.clone(), |n| n.id),
            None => candidate.clone(),
        };
        let next_nudged = match last_nudged_at_ms_of(&cur) {
            Some(prev) if prev <= spec.nudged_at_ms.saturating_add(TASK_NUDGE_MAX_SKEW_MS) => {
                prev.max(spec.nudged_at_ms)
            }
            _ => spec.nudged_at_ms,
        };
        let mut patch = serde_json::Map::new();
        patch.insert("last_nudged_at_ms".into(), json!(next_nudged));
        if existing_raw != Some(winner.as_str()) {
            patch.insert("activity_thread_id".into(), json!(winner));
        }
        let has_progress_key = PROGRESS_TIMESTAMP_KEYS.iter().any(|k| {
            cur.body.get(*k).and_then(Value::as_i64).is_some_and(|v| v > 0)
        });
        if !has_progress_key && spec.prev_progress_ms > 0 {
            patch.insert("updated_at_ms".into(), json!(spec.prev_progress_ms));
        }
        match store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: cur.id.clone(),
                expected: cur.version,
            }],
            &[CommitOp::PatchNode {
                id: cur.id.clone(),
                patch: Value::Object(patch),
                actor: actor.clone(),
            }],
        ) {
            Ok(res) => {
                let ver = res
                    .nodes
                    .iter()
                    .find(|n| n.id == cur.id)
                    .map_or(cur.version + 1, |n| n.version);
                committed = Some((winner, ver));
                break;
            }
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_CAS_RETRIES => continue,
            Err(e) => return Err(format_commit_err(e)),
        }
    }
    let (winner, ver) =
        committed.ok_or_else(|| "record_task_nudge exceeded CAS retry budget".to_string())?;
    if spec.live_thread_id.is_none() && winner != spec.reply_msg.id {
        let _ = store.commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: spec.reply_msg.id.clone(),
                expected: reply_ver,
            }],
            &[
                CommitOp::PatchNode {
                    id: spec.reply_msg.id.clone(),
                    patch: json!({ "task_activity_root": null, "thread_id": winner }),
                    actor: actor.clone(),
                },
                CommitOp::PutEdge {
                    actor,
                    src: spec.reply_msg.id.clone(),
                    dst: Handle::Node(winner.clone()),
                    kind: Some(EDGE_KIND_REPLIES_TO.into()),
                },
            ],
        );
    }
    Ok((winner, ver))
}

/// Error returned by [`prepare_task_nudge_in_store`].
#[derive(Debug, Clone)]
pub enum TaskNudgeError {
    Closed(String),
    Store(String),
}

/// Validated, non-cooldown unblock-nudge state ready for host message delivery.
pub struct TaskNudgeReady {
    store_id: String,
    task_id: String,
    now_ms: i64,
    prev_progress_ms: i64,
    pub live_thread_id: Option<String>,
    pub channel: Option<String>,
    pub active_nodes: Vec<Node>,
}

impl TaskNudgeReady {
    /// Records `last_nudged_at_ms` + canonical `activity_thread_id` and formats the HTTP JSON reply.
    pub fn finish(
        &self,
        store: &Store,
        caller: &Caller,
        reply_msg: &Node,
    ) -> Result<Value, String> {
        let nudged_at_ms = store.now_ms().max(self.now_ms);
        let (activity_tid, node_version) = record_task_nudge_in_store(
            store,
            caller,
            &RecordTaskNudge {
                task_id: &self.task_id,
                live_thread_id: self.live_thread_id.as_deref(),
                reply_msg,
                nudged_at_ms,
                prev_progress_ms: self.prev_progress_ms,
            },
        )?;
        Ok(json!({
            "ok": true,
            "store_id": self.store_id,
            "task_id": self.task_id,
            "nudged": true,
            "cooldown": false,
            "target": TASK_NUDGE_TARGET,
            "message_id": reply_msg.id,
            "activity_thread_id": activity_tid,
            "last_nudged_at_ms": nudged_at_ms,
            "cooldown_until_ms": nudged_at_ms.saturating_add(TASK_NUDGE_COOLDOWN_MS),
            "node_version": node_version,
        }))
    }
}

/// Outcome of [`prepare_task_nudge_in_store`].
pub enum TaskNudgePreflight {
    Cooldown(Value),
    Ready(TaskNudgeReady),
}

/// Rejects terminal/superseded tasks, resolves the safe canonical activity target, enforces the
/// 5-minute cooldown, and loads active tasks plus `prev_progress_ms` when ready to nudge.
pub fn prepare_task_nudge_in_store(
    store: &Store,
    store_id: &str,
    task: &Node,
    now_ms: i64,
) -> Result<TaskNudgePreflight, TaskNudgeError> {
    let status = status_of_node(task);
    if status.is_terminal() || has_tag(&task.tags, TAG_SUPERSEDED) {
        return Err(TaskNudgeError::Closed(format!(
            "cannot nudge closed task '{}' (status: {})",
            task.id,
            status.as_str()
        )));
    }
    let (live_thread_id, channel) =
        resolve_live_activity_target(store, task).map_err(TaskNudgeError::Store)?;
    if let Some(until_ms) = task_nudge_cooldown_until_ms(task, now_ms) {
        return Ok(TaskNudgePreflight::Cooldown(json!({
            "ok": true,
            "store_id": store_id,
            "task_id": task.id,
            "nudged": false,
            "cooldown": true,
            "target": TASK_NUDGE_TARGET,
            "activity_thread_id": live_thread_id,
            "last_nudged_at_ms": last_nudged_at_ms_of(task),
            "cooldown_until_ms": until_ms,
            "node_version": task.version,
        })));
    }
    let mut active_nodes = load_active_tasks(store).map_err(TaskNudgeError::Store)?;
    if !active_nodes.iter().any(|n| n.id == task.id) {
        active_nodes.push(task.clone());
    }
    Ok(TaskNudgePreflight::Ready(TaskNudgeReady {
        store_id: store_id.to_string(),
        task_id: task.id.clone(),
        now_ms,
        prev_progress_ms: last_progress_ms_of(task),
        live_thread_id,
        channel,
        active_nodes,
    }))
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
            let raw_question = clean_multiline(
                "question",
                req.question.as_deref().unwrap_or(""),
                MAX_TASK_SUMMARY_CHARS,
            )?;
            let why_blocked = clean_opt_multiline("why_blocked", req.why_blocked.as_deref())?;
            let recommendation =
                clean_opt_multiline("recommendation", req.recommendation.as_deref())?;
            let decider = clean_human_decider(req.decider.as_deref())?;
            let question = if !raw_question.is_empty() {
                raw_question
            } else if let Some(ref wb) = why_blocked {
                wb.clone()
            } else {
                return Err(
                    "question or why_blocked must not be empty when action='open'".into(),
                );
            };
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
            let options: Vec<String> = req
                .options
                .into_iter()
                .map(|o| o.trim().to_string())
                .filter(|o| !o.is_empty())
                .collect();
            let dec = TaskDecision {
                id: dec_id.clone(),
                kind: req.kind.unwrap_or(DecisionKind::Question),
                question: question.clone(),
                why_blocked: why_blocked.clone(),
                options: options.clone(),
                recommendation: recommendation.clone(),
                decider: decider.clone(),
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
            let mut pl = serde_json::Map::new();
            pl.insert("task_id".into(), json!(cur.id));
            pl.insert("decision_id".into(), json!(dec_id));
            pl.insert("question".into(), json!(question));
            if let Some(wb) = why_blocked {
                pl.insert("why_blocked".into(), json!(wb));
            }
            if !options.is_empty() {
                pl.insert("options".into(), json!(options));
            }
            if let Some(rec) = recommendation {
                pl.insert("recommendation".into(), json!(rec));
            }
            if let Some(d) = decider {
                pl.insert("decider".into(), json!(d));
            }
            ev_payload = Value::Object(pl);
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
                why_blocked: open_dec.why_blocked,
                recommendation: open_dec.recommendation,
                decider: open_dec.decider,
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
