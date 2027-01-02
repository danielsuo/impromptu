//! `agent_command` handlers for `packages/tasks` (`tasks.organize`, `tasks.nudge`,
//! `tasks.pipeline.control`, `tasks.triage`), reusing existing `packages/tasks` engines and
//! enforcing `DoorClass::OneWay` human approval (`op` + `params_sha256` pinned) on destructive
//! pipeline actions.

use crate::badge::{load_active_tasks, load_pending_proposals, snapshot_nodes_map};
use crate::blocker::BlockerWaitRef;
use crate::config::{TaskOrganizeConfig, DEFAULT_SLA_DEFER_MS};
use crate::engine::{
    decide_task_in_store, get_live_task_node_in_store, now_unix_ms, prepare_task_nudge_in_store,
    TaskNudgeError, TaskNudgePreflight,
};
use crate::organize::TaskOrganizeApplier;
use crate::projection::{build_proposal_row, project_task_change, TaskEdgeGraph};
use crate::query::{
    build_task_unblock_nudge_body, defer_proposal_in_store, read_pending_triage_items,
    PendingTriageReadOpts, TaskNudgeBodyInput, TASK_NUDGE_TARGET,
};
use crate::types::{
    has_tag, is_container_node, is_task_node, status_of_node, validate_task_id, TaskDecideReq,
    TaskOrganizeAction, TaskOrganizeReq, TaskStatus, EDGE_KIND_ABOUT, EDGE_KIND_CHILD_OF,
    EDGE_KIND_REPLIES_TO, EDGE_KIND_SUBTASK_OF, TAG_MESSAGE, TAG_PREFIX_CHANNEL, TAG_SUPERSEDED,
    TAG_TASK, TAG_TASK_PROPOSAL,
};
use impromptu_core::state::{
    format_state_node_id, is_human_principal, normalize_tags, resolve_command_backend,
    sha256_hex_json, AgentCommandError, AgentCommandNode, AgentCommandResult, Caller,
    CommandContext, CommandHandler, CommandHandlerRegistry, CommitError, CommitOp, CommitResult,
    DefaultCommandHandlerRegistry, EventFilter, EventQuery, Handle, Node, Precondition,
    StoreBackend, StoreBackendExt, StoreEvent, StoreEventKind, E_APPROVAL_REQUIRED,
    E_HANDLER_FAILED, E_INVALID_COMMAND, OMITTED_ACTOR,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub const OP_TASKS_ORGANIZE: &str = "tasks.organize";
pub const OP_TASKS_NUDGE: &str = "tasks.nudge";
pub const OP_TASKS_PIPELINE_CONTROL: &str = "tasks.pipeline.control";
pub const OP_TASKS_TRIAGE: &str = "tasks.triage";

const POLICY_TASK_DISPATCH_PAUSE: &str = "policy:swarm.task_dispatch.pause";
const TAG_KIND_POLICY: &str = "kind:policy";
const EVENT_TASK_DISPATCH_PAUSE: &str = "task.dispatch_paused";
const EVENT_TASK_DISPATCH_RESUME: &str = "task.dispatch_resumed";
const EVENT_MESSAGE: &str = "message";
const MAX_CONTROL_REASON_CHARS: usize = 512;
const MAX_UNPARK_ALL_TASKS: usize = 100;
const UNPARK_ALL_ONE_WAY_THRESHOLD: usize = 3;
const RETRY_RESET_BODY_KEYS: &[&str] = &[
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
];

fn err_invalid(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_INVALID_COMMAND, msg)
}

fn err_failed(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_HANDLER_FAILED, msg)
}

fn err_approval(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, msg)
}

fn run_cmd_blocking<F>(f: F) -> RefFut<'static, AgentCommandResult>
where
    F: FnOnce() -> AgentCommandResult + Send + 'static,
{
    Box::pin(async move {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|e| err_failed(format!("tasks command worker join: {e}")))?
    })
}

fn parse_params_object(params: &Value) -> Result<&Map<String, Value>, AgentCommandError> {
    params
        .as_object()
        .ok_or_else(|| err_invalid("command params must be a JSON object"))
}

fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn query_target_events(store: &dyn StoreBackend, target_id: &str) -> Result<Vec<StoreEvent>, AgentCommandError> {
    store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                targets: vec![target_id.to_string()],
                ..Default::default()
            }],
            limit: Some(500),
            ..Default::default()
        })
        .map_err(|e| err_approval(format!("provenance event lookup failed: {e}")))
}

fn verify_pinned_one_way_approval(
    ctx: &CommandContext,
    params: &Value,
) -> Result<String, AgentCommandError> {
    let ctx_store = resolve_command_backend(&ctx.store);
    if ctx.door != DoorClass::OneWay {
        return Err(err_approval(format!(
            "command '{}' ({}) requires DoorClass::OneWay approval",
            ctx.command_id, ctx.op
        )));
    }
    let node = ctx_store
        .node_get(&ctx.command_id)
        .map_err(|e| err_approval(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| err_approval(format!("command '{}' not found", ctx.command_id)))?;
    let cmd = AgentCommandNode::from_node_and_edges(&node, &[]).map_err(err_approval)?;

    let appr = cmd
        .approval
        .as_ref()
        .ok_or_else(|| err_approval("missing verified human approval"))?;
    let approved_by = appr.approved_by.trim();
    if !is_human_principal(approved_by) {
        return Err(err_approval(format!(
            "one_way command '{}' approved_by '{approved_by}' must be human:*",
            ctx.command_id
        )));
    }
    let ref_id = appr.approval_ref.trim();
    if ref_id.is_empty() || ref_id.chars().any(char::is_control) {
        return Err(err_approval(format!(
            "one_way command '{}' has invalid approval_ref",
            ctx.command_id
        )));
    }

    let cmd_events = query_target_events(ctx_store.as_ref(), &cmd.id)?;
    let cmd_mut: Vec<&StoreEvent> = cmd_events
        .iter()
        .filter(|ev| is_mutating_node_event(ev))
        .collect();
    if cmd_mut.is_empty() {
        return Err(err_approval(format!(
            "one_way command '{}' lacks server-stamped commit provenance",
            cmd.id
        )));
    }
    if cmd_mut.iter().any(|ev| {
        ev.actor != cmd.owner && ev.actor != ctx.agent_principal && !is_human_principal(&ev.actor)
    }) {
        return Err(err_approval(format!(
            "one_way command '{}' was mutated by third-party agent",
            cmd.id
        )));
    }
    if is_human_principal(&cmd.owner) {
        let has_put = cmd_mut.iter().any(|ev| {
            ev.kind == StoreEventKind::NodePut.as_str()
                && ev.actor == cmd.owner
                && ev.payload.get("version").and_then(Value::as_u64) == Some(1)
        });
        if !has_put {
            return Err(err_approval(format!(
                "human-owned one_way command '{}' lacks version-1 NodePut by '{}'",
                cmd.id, cmd.owner
            )));
        }
    }

    let ref_is_store_node = ref_id.starts_with("inbox:")
        || ref_id.starts_with("approval:")
        || ref_id.starts_with("node:");
    let lookup_id = ref_id.strip_prefix("node:").unwrap_or(ref_id);
    let anode = ctx_store
        .node_get(lookup_id)
        .map_err(|e| err_approval(format!("approval node lookup failed: {e}")))?
        .filter(|n| !n.deleted);

    let Some(anode) = anode else {
        if ref_is_store_node || !is_human_principal(&cmd.owner) || cmd.owner != approved_by {
            return Err(err_approval(format!(
                "one_way command '{}' missing referenced approval node '{lookup_id}'",
                ctx.command_id
            )));
        }
        return Ok(approved_by.to_string());
    };

    for bad_tag in [
        "status:rejected",
        "status:denied",
        "status:cancelled",
        "status:expired",
        "status:pending",
    ] {
        if anode.has_tag(bad_tag) {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' is '{bad_tag}'"
            )));
        }
    }
    let verdict = anode
        .body
        .get("verdict")
        .or_else(|| anode.body.get("decision"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if let Some(ref v) = verdict {
        if matches!(v.as_str(), "deny" | "denied" | "reject" | "rejected" | "cancel") {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' has negative verdict '{v}'"
            )));
        }
    }
    let is_approval_node = anode.has_tag("approval") && anode.has_tag("status:approved");
    let has_positive_verdict = verdict
        .as_deref()
        .is_some_and(|v| matches!(v, "approve" | "approved" | "allow" | "allowed"));
    let is_resolved_inbox =
        anode.has_tag("inbox") && anode.has_tag("status:resolved") && has_positive_verdict;
    if !is_approval_node && !is_resolved_inbox {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' lacks positive approval tags/verdict"
        )));
    }
    if is_approval_node && anode.owner != approved_by {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' owner '{}' != approved_by '{approved_by}'",
            anode.owner
        )));
    }
    let target_cmd = anode
        .body
        .get("command_id")
        .or_else(|| anode.body.get("cmd_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err_approval(format!(
                "approval node '{lookup_id}' is missing mandatory command_id"
            ))
        })?;
    if target_cmd != cmd.id {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' targets '{target_cmd}', not '{}'",
            cmd.id
        )));
    }
    let op_pinned = anode
        .body
        .get("op")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if op_pinned != Some(ctx.op.as_str()) {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' must pin op '{}'",
            ctx.op
        )));
    }
    if let Some(exp_ms) = anode.body.get("expires_at_ms").and_then(Value::as_i64) {
        if exp_ms <= ctx.now_ms {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' expired ({exp_ms} <= {})",
                ctx.now_ms
            )));
        }
    }
    let expected_sha = sha256_hex_json(params);
    let psha = anode
        .body
        .get("params_sha256")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            err_approval(format!(
                "approval node '{lookup_id}' missing mandatory params_sha256 pin"
            ))
        })?;
    if !psha.eq_ignore_ascii_case(&expected_sha) {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' params_sha256 mismatch"
        )));
    }

    let appr_events = query_target_events(ctx_store.as_ref(), lookup_id)?;
    let appr_mut: Vec<&StoreEvent> = appr_events
        .iter()
        .filter(|ev| is_mutating_node_event(ev))
        .collect();
    let Some(last_human_seq) = appr_mut
        .iter()
        .filter(|ev| ev.actor == approved_by)
        .map(|ev| ev.seq)
        .max()
    else {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' has no server-stamped event authored by '{approved_by}'"
        )));
    };
    if is_approval_node && appr_mut.iter().any(|ev| !is_human_principal(&ev.actor)) {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' has non-human mutation event"
        )));
    }
    if appr_mut
        .iter()
        .any(|ev| ev.seq > last_human_seq && !is_human_principal(&ev.actor))
    {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' was mutated by non-human actor after human approval"
        )));
    }

    Ok(approved_by.to_string())
}

fn execute_organize_or_proposal(
    store: &dyn StoreBackend,
    store_id: &str,
    caller: &Caller,
    obj: &Map<String, Value>,
) -> Result<Value, AgentCommandError> {
    let org_cfg: TaskOrganizeConfig = match obj.get("config") {
        None | Some(Value::Null) => TaskOrganizeConfig::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| err_invalid(format!("invalid tasks.organize config: {e}")))?,
    };
    let action_raw = obj
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let proposal_id = match obj.get("proposal_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| err_invalid("proposal_id must be a string"))?;
            Some(validate_task_id(s).map_err(err_invalid)?)
        }
    };
    let expected_version = match obj.get("expected_version") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| err_invalid("expected_version must be a non-negative integer"))?,
        ),
    };
    let deferred_until_ms = match obj.get("deferred_until_ms") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_i64()
                .ok_or_else(|| err_invalid("deferred_until_ms must be an integer"))?,
        ),
    };

    if action_raw.as_deref() == Some("defer") {
        let pid = proposal_id
            .ok_or_else(|| err_invalid("proposal_id is required for action='defer'"))?;
        let node = store
            .node_get(&pid)
            .map_err(|e| err_failed(e.to_string()))?
            .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK_PROPOSAL))
            .ok_or_else(|| err_failed(format!("proposal '{pid}' not found")))?;
        let default_defer = obj
            .get("default_defer_ms")
            .and_then(Value::as_i64)
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_SLA_DEFER_MS);
        let until = defer_proposal_in_store(
            store,
            caller,
            &node,
            expected_version,
            deferred_until_ms,
            default_defer,
        )
        .map_err(err_failed)?;
        return Ok(json!({
            "ok": true,
            "store_id": store_id,
            "action": "defer",
            "proposal_id": pid,
            "deferred_until_ms": until,
        }));
    }

    let action = match action_raw.as_deref() {
        None | Some("run") => Some(TaskOrganizeAction::Run),
        Some("accept") => Some(TaskOrganizeAction::Accept),
        Some("dismiss") | Some("reject") => Some(TaskOrganizeAction::Dismiss),
        Some(other) => {
            return Err(err_invalid(format!(
                "invalid tasks.organize action '{other}': expected 'run', 'accept', 'dismiss', or 'defer'"
            )));
        }
    };
    let title = match obj.get("title") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| err_invalid("title must be a string"))?
                .to_string(),
        ),
    };
    let dry_run = match obj.get("dry_run") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_bool()
                .ok_or_else(|| err_invalid("dry_run must be a boolean"))?,
        ),
    };
    let store_arg = match obj.get("store") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| err_invalid("store must be a string"))?
                .to_string(),
        ),
    };
    for k in obj.keys() {
        if !matches!(
            k.as_str(),
            "action"
                | "proposal_id"
                | "title"
                | "dry_run"
                | "expected_version"
                | "deferred_until_ms"
                | "default_defer_ms"
                | "store"
                | "config"
        ) {
            return Err(err_invalid(format!("unknown tasks.organize field '{k}'")));
        }
    }

    if let (Some(pid), Some(exp)) = (proposal_id.as_deref(), expected_version) {
        let node = store
            .node_get(pid)
            .map_err(|e| err_failed(e.to_string()))?
            .filter(|n| !n.deleted)
            .ok_or_else(|| err_failed(format!("proposal '{pid}' not found")))?;
        if node.version != exp {
            return Err(err_failed(format!(
                "CAS version conflict on proposal '{pid}': expected {exp}, got {}",
                node.version
            )));
        }
    }

    let req = TaskOrganizeReq {
        store: store_arg,
        action,
        dry_run,
        proposal_id: proposal_id.clone(),
        title,
    };
    let resp = TaskOrganizeApplier::handle_tool(store, caller, &org_cfg, req).map_err(err_failed)?;
    let mut out = serde_json::to_value(&resp).map_err(|e| err_failed(e.to_string()))?;
    if let Some(m) = out.as_object_mut() {
        m.insert("ok".into(), json!(true));
        m.insert("store_id".into(), json!(store_id));
        if let Some(pid) = proposal_id {
            m.insert("proposal_id".into(), json!(pid));
        }
    }
    Ok(out)
}

/// `tasks.organize` command handler (`TaskOrganizeApplier` + proposal `defer`).
pub struct TasksOrganizeHandler;

impl CommandHandler for TasksOrganizeHandler {
    fn op(&self) -> &str {
        OP_TASKS_ORGANIZE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        let ctx = ctx.clone();
        run_cmd_blocking(move || {
            let ctx_store = resolve_command_backend(&ctx.store);
            let obj = parse_params_object(&params)?;
            let caller = Caller::new(&ctx.agent_principal);
            execute_organize_or_proposal(ctx_store.as_ref(), &ctx.store_id, &caller, obj)
        })
    }
}

fn collect_waiting_refs_from_node(store: &dyn StoreBackend, task: &Node) -> Vec<(String, String, String)> {
    let mut seen = std::collections::BTreeSet::new();
    let mut push_target = |raw: &str, out: &mut Vec<(String, String, String)>| {
        let rest = raw.trim().strip_prefix("node:").unwrap_or(raw.trim());
        if rest.is_empty() || !seen.insert(rest.to_string()) {
            return;
        }
        let kind = if rest.starts_with("human:") || rest == "role:owner" || rest == "role:admin" {
            "human"
        } else {
            "peer"
        };
        out.push((kind.to_string(), rest.to_string(), rest.to_string()));
    };
    let mut out = Vec::new();
    if let Some(arr) = task.body.get("waiting_on").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_target(s, &mut out);
            }
        }
    }
    if let Ok(edges) = store.edge_list_kind(Some(&task.id), None, Some("awaits")) {
        for edge in edges {
            push_target(&edge.dst, &mut out);
        }
    }
    out
}

fn build_nudge_message_id(command_id: &str) -> String {
    let clean: String = command_id
        .strip_prefix("cmd:")
        .unwrap_or(command_id)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("msg:nudge:{clean}")
}

fn post_nudge_reply_message(
    store: &dyn StoreBackend,
    caller: &Caller,
    task_id: &str,
    thread_id: Option<&str>,
    channel: Option<&str>,
    msg_id: &str,
    body_text: &str,
) -> Result<Node, String> {
    let actor = caller.principal.as_str().to_string();
    let mut tags = vec![TAG_MESSAGE.to_string()];
    if let Some(ch) = channel.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(format!("{TAG_PREFIX_CHANNEL}{ch}"));
    }
    tags = normalize_tags(&tags)?;
    let mut body = json!({
        "body": body_text,
        "node_id": task_id,
        "to": [TASK_NUDGE_TARGET],
    });
    if let Some(tid) = thread_id {
        body["thread_id"] = json!(tid);
    }
    if let Some(ch) = channel.map(str::trim).filter(|s| !s.is_empty()) {
        body["channel"] = json!(ch);
    }

    let mut ops = vec![CommitOp::PutNode {
        id: Some(msg_id.to_string()),
        tags: tags.clone(),
        owner: actor.clone(),
        body,
    }];
    let mut handles = Vec::new();
    if let Some(tid) = thread_id {
        let th = Handle::Node(tid.to_string());
        handles.push(th.as_str());
        ops.push(CommitOp::PutEdge {
            actor: actor.clone(),
            src: msg_id.to_string(),
            dst: th,
            kind: Some(EDGE_KIND_REPLIES_TO.to_string()),
        });
    }
    let nh = Handle::Node(task_id.to_string());
    if thread_id != Some(task_id) {
        handles.push(nh.as_str());
    }
    ops.push(CommitOp::PutEdge {
        actor: actor.clone(),
        src: msg_id.to_string(),
        dst: nh,
        kind: Some(EDGE_KIND_ABOUT.to_string()),
    });
    let mut payload = json!({
        "tags": tags,
        "message_id": msg_id,
        "author": actor,
        "body": body_text,
        "node_id": task_id,
        "to": [TASK_NUDGE_TARGET],
        "handles": handles,
    });
    if let Some(tid) = thread_id {
        payload["thread_id"] = json!(tid);
    }
    if let Some(ch) = channel.map(str::trim).filter(|s| !s.is_empty()) {
        payload["channel"] = json!(ch);
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_MESSAGE.to_string(),
        actor: actor.clone(),
        target: Handle::Node(thread_id.unwrap_or(task_id).to_string()).as_str(),
        payload,
    });

    store
        .commit_as(
            caller,
            &[Precondition::NodeVersion {
                id: msg_id.to_string(),
                expected: 0,
            }],
            &ops,
        )
        .map_err(|e| e.to_string())?;
    store
        .node_get(msg_id)?
        .ok_or_else(|| format!("nudge reply node '{msg_id}' missing after commit"))
}

/// `tasks.nudge` command handler posting a cooldown-guarded `[unblock]` nudge on a task's
/// canonical activity thread.
pub struct TasksNudgeHandler;

impl CommandHandler for TasksNudgeHandler {
    fn op(&self) -> &str {
        OP_TASKS_NUDGE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        let ctx = ctx.clone();
        run_cmd_blocking(move || {
            let ctx_store = resolve_command_backend(&ctx.store);
            let obj = parse_params_object(&params)?;
            let raw_tid = obj
                .get("task_id")
                .or_else(|| obj.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| err_invalid("tasks.nudge requires string 'task_id'"))?;
            let task_id = validate_task_id(raw_tid).map_err(err_invalid)?;
            let channel_override = obj
                .get("channel")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let task = get_live_task_node_in_store(ctx_store.as_ref(), &task_id).map_err(err_failed)?;
            let now_ms = ctx_store.now_ms().max(ctx.now_ms).max(now_unix_ms());
            let ready = match prepare_task_nudge_in_store(ctx_store.as_ref(), &ctx.store_id, &task, now_ms) {
                Ok(TaskNudgePreflight::Cooldown(body)) => return Ok(body),
                Ok(TaskNudgePreflight::Ready(r)) => r,
                Err(TaskNudgeError::Closed(msg)) => return Err(err_failed(msg)),
                Err(TaskNudgeError::Store(msg)) => return Err(err_failed(msg)),
            };

            let graph = TaskEdgeGraph::load(ctx_store.as_ref()).map_err(err_failed)?;
            let wait_tuples = collect_waiting_refs_from_node(ctx_store.as_ref(), &task);
            let wait_refs: Vec<BlockerWaitRef<'_>> = wait_tuples
                .iter()
                .map(|(k, id, _)| BlockerWaitRef {
                    kind: k.as_str(),
                    id: id.as_str(),
                })
                .collect();
            let waiting_on: Vec<String> = wait_tuples.iter().map(|(_, _, wt)| wt.clone()).collect();
            let change = project_task_change(&task, None, 0);
            let unblocks_count = graph
                .edges_for(&task.id)
                .unblocks
                .iter()
                .filter(|bid| ready.active_nodes.iter().any(|n| &n.id == *bid))
                .count();

            let body_text = build_task_unblock_nudge_body(
                ctx_store.as_ref(),
                &TaskNudgeBodyInput {
                    task: &task,
                    graph: &graph,
                    attention: None,
                    change: change.as_ref(),
                    wait_refs: &wait_refs,
                    waiting_on: &waiting_on,
                    unblocks_count,
                    requested_by: &ctx.agent_principal,
                },
            )
            .map_err(err_failed)?;

            let caller = Caller::new(&ctx.agent_principal);
            let msg_id = build_nudge_message_id(&ctx.command_id);
            let effective_channel = channel_override.as_deref().or(ready.channel.as_deref());
            let reply_msg = match ctx_store.node_get(&msg_id).map_err(|e| err_failed(e.to_string()))? {
                Some(existing) if !existing.deleted => existing,
                _ => post_nudge_reply_message(
                    ctx_store.as_ref(),
                    &caller,
                    &task.id,
                    ready.live_thread_id.as_deref(),
                    effective_channel,
                    &msg_id,
                    &body_text,
                )
                .map_err(err_failed)?,
            };
            ready
                .finish(ctx_store.as_ref(), &caller, &reply_msg)
                .map_err(err_failed)
        })
    }
}

fn task_status_lc(node: &Node) -> String {
    status_of_node(node).as_str().to_string()
}

fn is_live_container_task(store: &dyn StoreBackend, node: &Node) -> Result<bool, String> {
    if is_container_node(node) {
        return Ok(true);
    }
    let dst = format!("node:{}", node.id);
    for kind in [EDGE_KIND_SUBTASK_OF, EDGE_KIND_CHILD_OF] {
        for edge in store.edge_list_kind(None, Some(&dst), Some(kind))? {
            if edge.src != node.id
                && store.node_get(&edge.src)?.is_some_and(|c| {
                    !c.deleted && has_tag(&c.tags, TAG_TASK) && !has_tag(&c.tags, TAG_SUPERSEDED)
                })
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn is_task_hard_terminal(status: &str) -> bool {
    matches!(
        status,
        "done" | "archived" | "cancelled" | "landed" | "merged" | "resolved" | "superseded" | "wontfix" | "duplicate"
    )
}

fn has_explicit_park_marker(tags: &[String], body: &Value) -> bool {
    tags.iter().any(|t| {
        t.eq_ignore_ascii_case("parked") || t.eq_ignore_ascii_case("circuit-open")
    }) || body.get("parked").and_then(Value::as_bool) == Some(true)
        || body.get("circuit_open").and_then(Value::as_bool) == Some(true)
        || body
            .get("parked_stage")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || body
            .get("parked_reason")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
}

fn is_task_stopped_node(node: &Node, prev_status: &str) -> bool {
    prev_status == "stopped"
        || node
            .tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("stopped") || t.eq_ignore_ascii_case("user-stopped"))
        || node.body.get("stopped").and_then(Value::as_bool) == Some(true)
}

fn is_canary_parked(node: &Node) -> bool {
    if node.deleted
        || !has_tag(&node.tags, TAG_TASK)
        || has_tag(&node.tags, TAG_SUPERSEDED)
        || is_container_node(node)
    {
        return false;
    }
    let status = task_status_lc(node);
    if is_task_hard_terminal(&status) || is_task_stopped_node(node, &status) {
        return false;
    }
    let stage_canary = node
        .body
        .get("parked_stage")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("canary"));
    let canary_fails = node
        .body
        .get("canary_failures")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        > 0;
    has_explicit_park_marker(&node.tags, &node.body) && (stage_canary || canary_fails)
}

fn load_dispatch_parked_map(store: &dyn StoreBackend) -> Result<HashMap<String, Option<i64>>, String> {
    let mut map = HashMap::new();
    let Some(node) = store.node_get("flywheel:dispatch_state")? else {
        return Ok(map);
    };
    if node.deleted {
        return Ok(map);
    }
    if let Some(tasks_obj) = node.body.get("tasks").and_then(Value::as_object) {
        for (tid, entry) in tasks_obj {
            if entry.get("parked").and_then(Value::as_bool) == Some(true)
                || entry.get("circuit_open").and_then(Value::as_bool) == Some(true)
            {
                let reset_ms = entry.get("circuit_reset_at_ms").and_then(Value::as_i64);
                map.insert(tid.clone(), reset_ms);
            }
        }
    }
    Ok(map)
}

fn is_task_actively_dispatch_parked(
    node: &Node,
    ledger_parked: &HashMap<String, Option<i64>>,
) -> bool {
    let Some(ledger_reset) = ledger_parked.get(&node.id).copied() else {
        return false;
    };
    let node_reset = node
        .body
        .get("circuit_reset_at_ms")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    node_reset <= ledger_reset.unwrap_or(0)
}

struct LocalUnparkOp {
    pre: Precondition,
    op: CommitOp,
    prev_status: String,
    prev_reason: Option<String>,
}

fn build_local_unpark_op(
    node: &Node,
    actor: &str,
    reason: Option<&str>,
    now_ms: i64,
    ledger_parked: &HashMap<String, Option<i64>>,
) -> Result<LocalUnparkOp, AgentCommandError> {
    if node.deleted || !has_tag(&node.tags, TAG_TASK) {
        return Err(err_failed(format!("task '{}' not found", node.id)));
    }
    if is_container_node(node) {
        return Err(err_failed(format!(
            "cannot unpark container task '{}'",
            node.id
        )));
    }
    let prev_status = task_status_lc(node);
    if has_tag(&node.tags, TAG_SUPERSEDED) || is_task_hard_terminal(&prev_status) {
        return Err(err_failed(format!(
            "cannot unpark terminal task '{}'",
            node.id
        )));
    }
    let is_parked = has_explicit_park_marker(&node.tags, &node.body)
        || is_task_stopped_node(node, &prev_status)
        || is_task_actively_dispatch_parked(node, ledger_parked);
    if !is_parked {
        return Err(err_failed(format!("task '{}' is not parked", node.id)));
    }
    let prev_stage = node
        .body
        .get("parked_stage")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let prev_reason = node
        .body
        .get("parked_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let prev_co = node
        .tags
        .iter()
        .any(|t| t.eq_ignore_ascii_case("circuit-open"))
        || node.body.get("circuit_open").and_then(Value::as_bool) == Some(true);
    let has_sub = node
        .body
        .get("submitted_change")
        .or_else(|| node.body.get("submitted_cl"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let next_status = if prev_status == "approved"
        || (has_sub
            && prev_stage
                .as_deref()
                .is_none_or(|s| s.eq_ignore_ascii_case("canary")))
    {
        "approved"
    } else if prev_status == "in_review" {
        "in_review"
    } else {
        "todo"
    };
    let mut tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| {
            !t.starts_with("status:")
                && !matches!(
                    t.to_ascii_lowercase().as_str(),
                    "parked" | "circuit-open" | "stopped" | "user-stopped"
                )
        })
        .cloned()
        .collect();
    tags.push(format!("status:{next_status}"));
    let tags = normalize_tags(&tags).map_err(err_failed)?;
    let mut body = node.body.clone();
    let obj = body
        .as_object_mut()
        .ok_or_else(|| err_failed("task body must be an object"))?;
    for key in RETRY_RESET_BODY_KEYS {
        obj.remove(*key);
    }
    obj.remove("stopped");
    if obj
        .get("blocked_kind")
        .and_then(Value::as_str)
        .is_some_and(|k| {
            let kl = k.trim();
            kl.eq_ignore_ascii_case("parked") || kl.eq_ignore_ascii_case("stopped")
        })
    {
        obj.remove("blocked_kind");
        obj.remove("blocked_reason");
    }
    let next_epoch = obj
        .get("unpark_epoch")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(1)
        .max(1);
    let prev_reset = obj
        .get("circuit_reset_at_ms")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let ledger_reset = ledger_parked.get(&node.id).copied().flatten().unwrap_or(0);
    let next_reset = now_ms
        .max(prev_reset.saturating_add(1))
        .max(ledger_reset.saturating_add(1))
        .max(1);
    obj.insert("status".into(), Value::String(next_status.to_string()));
    obj.insert("unpark_epoch".into(), json!(next_epoch));
    obj.insert("unpark_at_ms".into(), json!(now_ms));
    obj.insert("unpark_by".into(), Value::String(actor.to_string()));
    obj.insert("circuit_reset_at_ms".into(), json!(next_reset));
    obj.insert(
        "last_unpark".into(),
        json!({
            "prev_status": prev_status,
            "parked_stage": prev_stage,
            "parked_reason": prev_reason,
            "circuit_open": prev_co,
            "unpark_by": actor,
            "unpark_at_ms": now_ms,
            "reason": reason,
        }),
    );
    obj.insert("updated_at_ms".into(), json!(now_ms));
    Ok(LocalUnparkOp {
        pre: Precondition::NodeVersion {
            id: node.id.clone(),
            expected: node.version,
        },
        op: CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags,
            owner: OMITTED_ACTOR.to_string(),
            body,
        },
        prev_status,
        prev_reason,
    })
}

/// `tasks.pipeline.control` command handler (`pause_dispatch`, `resume_dispatch`,
/// `reset_breaker`, `unpark_task`, `repark_task`, `unpark_all`), enforcing `DoorClass::OneWay`
/// human approval (`op` + `params_sha256` pinned) on `reset_breaker` and bulk `unpark_all`.
pub struct TasksPipelineControlHandler;

impl CommandHandler for TasksPipelineControlHandler {
    fn op(&self) -> &str {
        OP_TASKS_PIPELINE_CONTROL
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        let ctx = ctx.clone();
        run_cmd_blocking(move || {
            let ctx_store = resolve_command_backend(&ctx.store);
            let obj = parse_params_object(&params)?;
            let action = obj
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| err_invalid("tasks.pipeline.control requires string 'action'"))?
                .to_ascii_lowercase();
            let reason = match obj.get("reason").and_then(Value::as_str).map(str::trim) {
                Some(r) if r.chars().count() > MAX_CONTROL_REASON_CHARS => {
                    return Err(err_invalid(format!(
                        "reason exceeds {MAX_CONTROL_REASON_CHARS} characters"
                    )));
                }
                Some(r) if !r.is_empty() => Some(r.to_string()),
                _ => None,
            };
            let expected_version = match obj.get("expected_version") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_u64()
                        .ok_or_else(|| err_invalid("expected_version must be a non-negative integer"))?,
                ),
            };

            let store = ctx_store.as_ref();
            let caller = Caller::new(&ctx.agent_principal);
            let actor = ctx.agent_principal.as_str();
            let now_ms = store.now_ms().max(ctx.now_ms).max(now_unix_ms());

            match action.as_str() {
                "pause_dispatch" | "resume_dispatch" | "reset_breaker" => {
                    if action == "reset_breaker" {
                        if ctx.door != DoorClass::OneWay {
                            return Err(err_approval(
                                "tasks.pipeline.control action='reset_breaker' requires door=one_way",
                            ));
                        }
                        verify_pinned_one_way_approval(&ctx, &params)?;
                    }
                    let state_fallback_id = format_state_node_id(actor, "swarm.task_dispatch.pause")
                        .map_err(err_failed)?;
                    let existing_policy = store
                        .node_get(POLICY_TASK_DISPATCH_PAUSE)
                        .map_err(|e| err_failed(e.to_string()))?
                        .filter(|n| !n.deleted);
                    let allow_state_fallback = !is_human_principal(actor);
                    let existing_state = if allow_state_fallback {
                        store
                            .node_get(&state_fallback_id)
                            .map_err(|e| err_failed(e.to_string()))?
                            .filter(|n| !n.deleted)
                    } else {
                        None
                    };
                    let read_meta = |opt: Option<&Node>| match opt {
                        Some(n) => (
                            n.version,
                            n.body
                                .get("paused")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            n.body
                                .get("reason")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                        ),
                        None => (0, false, None),
                    };
                    let (pol_ver, pol_paused, pol_reason) = read_meta(existing_policy.as_ref());
                    let (st_ver, st_paused, st_reason) = read_meta(existing_state.as_ref());
                    let (prev_paused, prev_reason) = if existing_policy.is_some() {
                        (pol_paused, pol_reason.clone())
                    } else {
                        (st_paused, st_reason.clone())
                    };
                    let (door, next_paused, reset_circuit, ev_kind) = match action.as_str() {
                        "pause_dispatch" => ("two_way", true, false, EVENT_TASK_DISPATCH_PAUSE),
                        "resume_dispatch" => ("two_way", false, false, EVENT_TASK_DISPATCH_RESUME),
                        _ => ("one_way", false, true, EVENT_TASK_DISPATCH_RESUME),
                    };
                    let mut body = json!({
                        "paused": next_paused,
                        "updated_by": actor,
                        "updated_at_ms": now_ms,
                    });
                    if let Some(b) = body.as_object_mut() {
                        if let Some(ref r) = reason {
                            b.insert("reason".into(), Value::String(r.clone()));
                        }
                        if next_paused {
                            b.insert("paused_by".into(), Value::String(actor.to_string()));
                            b.insert("paused_at_ms".into(), json!(now_ms));
                        } else {
                            b.insert("resumed_by".into(), Value::String(actor.to_string()));
                            b.insert("resumed_at_ms".into(), json!(now_ms));
                        }
                        if reset_circuit {
                            b.insert("reset_circuit".into(), Value::Bool(true));
                            b.insert("reset_by".into(), Value::String(actor.to_string()));
                        }
                    }

                    let unpark_canary = action == "reset_breaker"
                        && obj
                            .get("unpark_canary_tasks")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                    let mut unparked_canary_ids = Vec::new();
                    if unpark_canary {
                        let active = load_active_tasks(store).map_err(err_failed)?;
                        let ledger_parked = load_dispatch_parked_map(store).map_err(err_failed)?;
                        let mut t_pre = Vec::new();
                        let mut t_ops = Vec::new();
                        for node in &active {
                            if is_canary_parked(node)
                                && !is_live_container_task(store, node).map_err(err_failed)?
                            {
                                if let Ok(unpark) = build_local_unpark_op(
                                    node,
                                    actor,
                                    reason.as_deref(),
                                    now_ms,
                                    &ledger_parked,
                                ) {
                                    t_pre.push(unpark.pre);
                                    t_ops.push(unpark.op);
                                    unparked_canary_ids.push(node.id.clone());
                                }
                            }
                        }
                        if !t_ops.is_empty() {
                            store
                                .commit_as(&caller, &t_pre, &t_ops)
                                .map_err(|e| err_failed(e.to_string()))?;
                        }
                    }

                    let commit_ctrl = |target_id: &str,
                                       tag: &str,
                                       ver: u64|
                     -> Result<CommitResult, CommitError> {
                        store.commit_as(
                            &caller,
                            &[Precondition::NodeVersion {
                                id: target_id.to_string(),
                                expected: ver,
                            }],
                            &[
                                CommitOp::PutNode {
                                    id: Some(target_id.to_string()),
                                    tags: vec![tag.to_string()],
                                    owner: OMITTED_ACTOR.to_string(),
                                    body: body.clone(),
                                },
                                CommitOp::EmitEvent {
                                    kind: ev_kind.to_string(),
                                    actor: actor.to_string(),
                                    target: target_id.to_string(),
                                    payload: json!({
                                        "action": action,
                                        "paused": next_paused,
                                        "reset_circuit": reset_circuit,
                                        "reason": reason,
                                        "actor": actor,
                                        "at_ms": now_ms,
                                    }),
                                },
                            ],
                        )
                    };

                    if let Some(exp) = expected_version {
                        let check_ver = if existing_policy.is_some() { pol_ver } else { st_ver };
                        if check_ver != exp {
                            return Err(err_failed(format!(
                                "dispatch pause version conflict: expected {exp}, current {check_ver}"
                            )));
                        }
                    }

                    let (effective_id, prev_ver_used, committed) = match commit_ctrl(
                        POLICY_TASK_DISPATCH_PAUSE,
                        TAG_KIND_POLICY,
                        pol_ver,
                    ) {
                        Ok(c) => (POLICY_TASK_DISPATCH_PAUSE.to_string(), pol_ver, c),
                        Err(CommitError::PermissionDenied(_))
                        | Err(CommitError::Vetoed { .. })
                        | Err(CommitError::Validation(_))
                            if allow_state_fallback => {
                            if let Some(exp) = expected_version {
                                if st_ver != exp {
                                    return Err(err_failed(format!(
                                        "dispatch pause version conflict: expected {exp}, current {st_ver}"
                                    )));
                                }
                            }
                            let c = commit_ctrl(&state_fallback_id, "state", st_ver)
                                .map_err(|e| err_failed(e.to_string()))?;
                            (state_fallback_id, st_ver, c)
                        }
                        Err(other) => return Err(err_failed(other.to_string())),
                    };

                    let mut touched = vec![effective_id.clone()];
                    touched.extend(unparked_canary_ids.iter().cloned());
                    let new_ver = committed
                        .nodes
                        .iter()
                        .find(|n| n.id == effective_id)
                        .map_or(prev_ver_used + 1, |n| n.version);
                    let changed = reset_circuit
                        || prev_paused != next_paused
                        || (next_paused && prev_reason != reason)
                        || !unparked_canary_ids.is_empty();
                    Ok(json!({
                        "ok": true,
                        "action": action,
                        "changed": changed,
                        "receipt": {
                            "op_id": ctx.client_op_id.clone().unwrap_or_else(|| format!("ctrl-{}", committed.head_seq)),
                            "store_seq": committed.head_seq,
                            "door": door,
                            "actor": actor,
                            "touched_ids": touched,
                        },
                        "detail": {
                            "state_id": effective_id,
                            "paused": next_paused,
                            "reset_circuit": reset_circuit,
                            "reason": reason,
                            "updated_by": actor,
                            "updated_at_ms": now_ms,
                            "version": new_ver,
                            "unparked_canary_task_ids": unparked_canary_ids,
                        },
                    }))
                }
                "unpark_task" => {
                    let raw_tid = obj
                        .get("task_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err_invalid("task_id is required for unpark_task"))?;
                    let tid = validate_task_id(raw_tid).map_err(err_invalid)?;
                    let node = store
                        .node_get(&tid)
                        .map_err(|e| err_failed(e.to_string()))?
                        .ok_or_else(|| err_failed(format!("task '{tid}' not found")))?;
                    if let Some(exp) = expected_version {
                        if node.version != exp {
                            return Err(err_failed(format!(
                                "task '{tid}' version conflict: expected {exp}, got {}",
                                node.version
                            )));
                        }
                    }
                    if is_live_container_task(store, &node).map_err(err_failed)? {
                        return Err(err_failed(format!("cannot unpark container task '{tid}'")));
                    }
                    let ledger_parked = load_dispatch_parked_map(store).map_err(err_failed)?;
                    let LocalUnparkOp {
                        pre,
                        op,
                        prev_status,
                        prev_reason,
                    } = build_local_unpark_op(&node, actor, reason.as_deref(), now_ms, &ledger_parked)?;
                    let committed = store
                        .commit_as(&caller, &[pre], &[op])
                        .map_err(|e| err_failed(e.to_string()))?;
                    let new_ver = committed
                        .nodes
                        .iter()
                        .find(|n| n.id == tid)
                        .map_or(node.version + 1, |n| n.version);
                    Ok(json!({
                        "ok": true,
                        "action": "unpark_task",
                        "changed": true,
                        "receipt": {
                            "op_id": ctx.client_op_id.clone().unwrap_or_else(|| format!("ctrl-{}", committed.head_seq)),
                            "store_seq": committed.head_seq,
                            "door": "two_way",
                            "actor": actor,
                            "touched_ids": [tid],
                        },
                        "detail": {
                            "task_id": tid,
                            "prev_status": prev_status,
                            "prev_reason": prev_reason,
                            "version": new_ver,
                        },
                    }))
                }
                "repark_task" => {
                    let raw_tid = obj
                        .get("task_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err_invalid("task_id is required for repark_task"))?;
                    let tid = validate_task_id(raw_tid).map_err(err_invalid)?;
                    let node = store
                        .node_get(&tid)
                        .map_err(|e| err_failed(e.to_string()))?
                        .filter(|n| !n.deleted && is_task_node(n))
                        .ok_or_else(|| err_failed(format!("task '{tid}' not found")))?;
                    if is_live_container_task(store, &node).map_err(err_failed)? {
                        return Err(err_failed(format!("cannot repark container task '{tid}'")));
                    }
                    if has_tag(&node.tags, TAG_SUPERSEDED)
                        || is_task_hard_terminal(&task_status_lc(&node))
                    {
                        return Err(err_failed(format!("cannot repark terminal task '{tid}'")));
                    }
                    if let Some(exp) = expected_version {
                        if node.version != exp {
                            return Err(err_failed(format!(
                                "task '{tid}' version conflict: expected {exp}, got {}",
                                node.version
                            )));
                        }
                    }
                    let mut tags: Vec<String> = node
                        .tags
                        .iter()
                        .filter(|t| !t.starts_with("status:"))
                        .cloned()
                        .collect();
                    tags.push(TaskStatus::Blocked.tag().to_string());
                    tags.push("parked".to_string());
                    let tags = normalize_tags(&tags).map_err(err_failed)?;
                    let mut body = node.body.clone();
                    if let Some(b) = body.as_object_mut() {
                        let pr = reason
                            .clone()
                            .unwrap_or_else(|| "Re-parked by operator".to_string());
                        b.insert("status".into(), Value::String("blocked".to_string()));
                        b.insert("parked".into(), Value::Bool(true));
                        b.insert("blocked_kind".into(), Value::String("parked".to_string()));
                        b.insert("parked_reason".into(), Value::String(pr.clone()));
                        b.insert("blocked_reason".into(), Value::String(pr));
                        b.insert("updated_at_ms".into(), json!(now_ms));
                    }
                    let committed = store
                        .commit_as(
                            &caller,
                            &[Precondition::NodeVersion {
                                id: node.id.clone(),
                                expected: node.version,
                            }],
                            &[CommitOp::PutNode {
                                id: Some(node.id.clone()),
                                tags,
                                owner: OMITTED_ACTOR.to_string(),
                                body,
                            }],
                        )
                        .map_err(|e| err_failed(e.to_string()))?;
                    Ok(json!({
                        "ok": true,
                        "action": "repark_task",
                        "changed": true,
                        "receipt": {
                            "op_id": ctx.client_op_id.clone().unwrap_or_else(|| format!("ctrl-{}", committed.head_seq)),
                            "store_seq": committed.head_seq,
                            "door": "two_way",
                            "actor": actor,
                            "touched_ids": [tid],
                        },
                        "detail": { "task_id": tid },
                    }))
                }
                "unpark_all" => {
                    let raw_ids = obj
                        .get("task_ids")
                        .and_then(Value::as_array)
                        .ok_or_else(|| err_invalid("task_ids array is required for unpark_all"))?;
                    let mut ids = Vec::new();
                    let mut seen = BTreeSet::new();
                    for v in raw_ids {
                        let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                            continue;
                        };
                        let tid = validate_task_id(s).map_err(err_invalid)?;
                        if seen.insert(tid.clone()) {
                            ids.push(tid);
                            if ids.len() >= MAX_UNPARK_ALL_TASKS {
                                break;
                            }
                        }
                    }
                    if ids.is_empty() {
                        return Err(err_invalid("task_ids must be non-empty"));
                    }
                    let door = if ids.len() > UNPARK_ALL_ONE_WAY_THRESHOLD {
                        if ctx.door != DoorClass::OneWay {
                            return Err(err_approval(format!(
                                "unpark_all across {} tasks (> {UNPARK_ALL_ONE_WAY_THRESHOLD}) requires door=one_way",
                                ids.len()
                            )));
                        }
                        verify_pinned_one_way_approval(&ctx, &params)?;
                        "one_way"
                    } else {
                        "two_way"
                    };
                    let ledger_parked = load_dispatch_parked_map(store).map_err(err_failed)?;
                    let mut pres = Vec::new();
                    let mut ops = Vec::new();
                    let mut touched = Vec::new();
                    for tid in &ids {
                        let Some(node) = store.node_get(tid).map_err(|e| err_failed(e.to_string()))?
                        else {
                            continue;
                        };
                        if is_live_container_task(store, &node).map_err(err_failed)? {
                            continue;
                        }
                        if let Ok(unpark) =
                            build_local_unpark_op(&node, actor, reason.as_deref(), now_ms, &ledger_parked)
                        {
                            pres.push(unpark.pre);
                            ops.push(unpark.op);
                            touched.push(tid.clone());
                        }
                    }
                    let head_seq = if ops.is_empty() {
                        store.head_seq().map_err(|e| err_failed(e.to_string()))?
                    } else {
                        store
                            .commit_as(&caller, &pres, &ops)
                            .map_err(|e| err_failed(e.to_string()))?
                            .head_seq
                    };
                    Ok(json!({
                        "ok": true,
                        "action": "unpark_all",
                        "changed": !touched.is_empty(),
                        "receipt": {
                            "op_id": ctx.client_op_id.clone().unwrap_or_else(|| format!("ctrl-{head_seq}")),
                            "store_seq": head_seq,
                            "door": door,
                            "actor": actor,
                            "touched_ids": touched,
                        },
                        "detail": {
                            "unparked_task_ids": touched,
                            "unparked_count": touched.len(),
                        },
                    }))
                }
                other => Err(err_invalid(format!(
                    "unsupported tasks.pipeline.control action '{other}'"
                ))),
            }
        })
    }
}

/// `tasks.triage` command handler (`list`, `accept`, `dismiss`, `defer`, `decide`).
pub struct TasksTriageHandler;

impl CommandHandler for TasksTriageHandler {
    fn op(&self) -> &str {
        OP_TASKS_TRIAGE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        let ctx = ctx.clone();
        run_cmd_blocking(move || {
            let ctx_store = resolve_command_backend(&ctx.store);
            let obj = parse_params_object(&params)?;
            let action = obj
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("list")
                .to_ascii_lowercase();
            let caller = Caller::new(&ctx.agent_principal);

            match action.as_str() {
                "list" | "read" => {
                    let proposals = load_pending_proposals(ctx_store.as_ref()).map_err(err_failed)?;
                    let mut ref_ids = Vec::new();
                    for p in &proposals {
                        if let Some(arr) = p.body.get("member_ids").and_then(Value::as_array) {
                            for id in arr.iter().filter_map(Value::as_str) {
                                ref_ids.push(id.to_string());
                            }
                        }
                    }
                    let nodes_map = snapshot_nodes_map(ctx_store.as_ref(), &ref_ids).map_err(err_failed)?;
                    let proposal_rows: Vec<Value> = proposals
                        .iter()
                        .map(|p| build_proposal_row(p, &nodes_map))
                        .collect();

                    let mut triage_items = Vec::new();
                    let mut next_expiry_ms = None;
                    if let Some(tag) = obj
                        .get("binding_tag")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let limit = obj
                            .get("limit")
                            .and_then(Value::as_u64)
                            .unwrap_or(50)
                            .clamp(1, 100) as usize;
                        let now_ms = ctx_store.now_ms().max(ctx.now_ms).max(now_unix_ms());
                        let (items, exp) = read_pending_triage_items(
                            ctx_store.as_ref(),
                            PendingTriageReadOpts {
                                binding_tag: tag,
                                limit,
                                now_ms,
                            },
                            |_| {},
                            |id| format!("triage:{id}"),
                            |u| u.map(str::to_string),
                        )
                        .map_err(err_failed)?;
                        triage_items = items;
                        next_expiry_ms = exp;
                    }

                    Ok(json!({
                        "ok": true,
                        "store_id": ctx.store_id,
                        "proposals": proposal_rows,
                        "triage_items": triage_items,
                        "next_expiry_ms": next_expiry_ms,
                    }))
                }
                "accept" | "dismiss" | "reject" | "defer" => {
                    execute_organize_or_proposal(ctx_store.as_ref(), &ctx.store_id, &caller, obj)
                }
                "decide" => {
                    let mut decide_obj = obj.clone();
                    decide_obj.remove("action");
                    if decide_obj.get("decision").is_none() {
                        if let Some(v) = decide_obj.remove("decide_action") {
                            decide_obj.insert("action".into(), v);
                        }
                    } else if let Some(v) = decide_obj.remove("decision") {
                        decide_obj.insert("action".into(), v);
                    }
                    let req: TaskDecideReq = serde_json::from_value(Value::Object(decide_obj))
                        .map_err(|e| err_invalid(format!("invalid tasks.triage decide params: {e}")))?;
                    let resp = decide_task_in_store(ctx_store.as_ref(), &caller, req).map_err(err_failed)?;
                    let mut out = serde_json::to_value(&resp).map_err(|e| err_failed(e.to_string()))?;
                    if let Some(m) = out.as_object_mut() {
                        m.insert("ok".into(), json!(true));
                        m.insert("store_id".into(), json!(ctx.store_id));
                    }
                    Ok(out)
                }
                other => Err(err_invalid(format!(
                    "unsupported tasks.triage action '{other}': expected 'list', 'accept', 'dismiss', 'defer', or 'decide'"
                ))),
            }
        })
    }
}

/// Registers all `tasks.*` `CommandHandler`s (`tasks.organize`, `tasks.nudge`,
/// `tasks.pipeline.control`, `tasks.triage`) on `registry`.
pub fn register_tasks_command_handlers(
    registry: &mut DefaultCommandHandlerRegistry,
) -> Result<(), String> {
    registry.register(Arc::new(TasksOrganizeHandler))?;
    registry.register(Arc::new(TasksNudgeHandler))?;
    registry.register(Arc::new(TasksPipelineControlHandler))?;
    registry.register(Arc::new(TasksTriageHandler))?;
    Ok(())
}
