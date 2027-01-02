//! Task sequence allocation, origin/channel resolution, and `task_create` planning/execution.

use super::{
    ancestor_prereqs_in_store, clean_depends_on_list, clean_reviewer_list, handle_target_str,
    node_to_task, normalize_change_value, parse_handle_or_node, MAX_CAS_RETRIES,
};
use crate::badge::{edge_list_kind_or_bounded, load_all_tasks};
use crate::dag::{format_commit_err, validate_added_depends_on_in_store};
use crate::migrate::LEGACY_EDGE_REPLY_TO;
use crate::schema::{
    resolve_task_actor_handle, AssignedToEdge, DependsOnEdge, DerivedFromEdge, RelatesToEdge,
    ReviewByEdge, SubtaskOfEdge, WorkingOnEdge,
};
use crate::types::{
    build_dag_epoch_bump, build_seq_put_op, clean_multiline, clean_single_line, has_tag,
    model_to_wl_tag, parse_node_handle, parse_task_seq, read_seq_state,
    strip_managed_caller_tags_for_store, validate_acceptance, validate_checks, validate_external_hold,
    validate_priority, validate_reason_task_deps, validate_steps, validate_task_id, BlockedKind,
    ParentLock,
    TaskCreateReq, TaskCreateResp, TaskStatus, EVENT_TASK_CREATED, MAX_ACTIVE_FORM_CHARS,
    MAX_TASK_DESCRIPTION_CHARS, MAX_TASK_SUMMARY_CHARS, MAX_TASK_TITLE_CHARS, TAG_MANUAL,
    TAG_PARKED, TAG_PREFIX_CHANNEL, TAG_PREFIX_PRIORITY, TAG_TASK, TASKS_DAG_EPOCH_NODE_ID,
    TASKS_SEQ_NODE_ID,
};
use impromptu_core::state::{
    Caller, CommitError, CommitOp, Handle, Precondition, StoreBackend, StoreBackendExt,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct TaskCreatePlan {
    pub task_id: String,
    pub explicit_id: bool,
    pub tags: Vec<String>,
    pub body: Value,
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<CommitOp>,
}

fn task_seq_occupied_in_store(store: &dyn StoreBackend, id: &str) -> Result<bool, String> {
    if store.node_get(id)?.is_some() {
        return Ok(true);
    }
    let dst = Handle::Node(id.to_string()).as_str();
    if !store.edge_list(None, Some(&dst))?.is_empty() {
        return Ok(true);
    }
    Ok(!store.edge_list(Some(id), None)?.is_empty())
}

pub fn bootstrap_legacy_seq_max_in_store(store: &dyn StoreBackend) -> Result<u64, String> {
    let mut max_seq = 0u64;
    if let Some(sw_seq) = store.node_get("swarm:task_seq")? {
        if !sw_seq.deleted {
            if let Some(n) = sw_seq.body.get("max_seq").and_then(Value::as_u64) {
                max_seq = max_seq.max(n);
            }
        }
    }
    let all_tasks = load_all_tasks(store)?;
    for n in &all_tasks {
        if let Some(num) = parse_task_seq(&n.id) {
            max_seq = max_seq.max(num);
        }
    }
    for e in edge_list_kind_or_bounded(store, None, true, || {
        Ok(all_tasks.iter().map(|n| n.id.clone()).collect())
    })? {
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
    store: &dyn StoreBackend,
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
    store: &dyn StoreBackend,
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

pub(super) fn validate_origin_message_in_store(
    store: &dyn StoreBackend,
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

fn infer_routed_plugin_channel(store: &dyn StoreBackend, about_tag: &str) -> Result<Option<String>, String> {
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

fn infer_thread_channel(store: &dyn StoreBackend, thread_id: &str) -> Result<Option<String>, String> {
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

pub(super) fn resolve_origin_thread_id(store: &dyn StoreBackend, raw_origin: &str) -> Result<Option<String>, String> {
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
                .edge_list_kind(Some(&cur), None, Some(LEGACY_EDGE_REPLY_TO))?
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

fn normalize_explicit_plugin_channel(store: &dyn StoreBackend, ch: String) -> Result<String, String> {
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

pub fn plan_create_in_store(
    store: &dyn StoreBackend,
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
    let checks = validate_checks(&req.checks)?;
    let steps = validate_steps(&req.steps)?;
    let active_form = match req.active_form.as_deref() {
        Some(s) if !s.trim().is_empty() => {
            Some(clean_single_line("active_form", s, MAX_ACTIVE_FORM_CHARS)?)
        }
        _ => None,
    };
    let user_tags = strip_managed_caller_tags_for_store(None, &req.tags)?;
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
    let mut parked_reason =
        match req.parked_reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(pr) => Some(clean_single_line("parked_reason", pr, MAX_TASK_SUMMARY_CHARS)?),
            None => None,
        };
    let mut blocked_reason =
        match req.blocked_reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(br) => Some(clean_single_line("blocked_reason", br, MAX_TASK_SUMMARY_CHARS)?),
            None => None,
        };
    let external_hold = match req.external_hold.as_ref() {
        Some(raw_hold) => {
            if status.is_terminal() {
                return Err(format!(
                    "Validation: cannot set external_hold on terminal task (status '{}')",
                    status.as_str()
                ));
            }
            Some(validate_external_hold(raw_hold, now_ms)?)
        }
        None => None,
    };
    let explicit_user_park_tag = has_tag(&user_tags, TAG_PARKED);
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
    if status == TaskStatus::Blocked
        && !effective_prereqs.is_empty()
        && !explicit_user_park_tag
        && matches!(req.blocked_kind, None | Some(BlockedKind::Dependency))
        && !has_tag(&tags, TAG_MANUAL)
        && parked_reason
            .as_deref()
            .is_some_and(crate::types::is_pure_dependency_sequencing_reason)
    {
        let seq_note = parked_reason.take();
        if blocked_reason.is_none() {
            blocked_reason = seq_note;
        }
        tags.retain(|t| !t.eq_ignore_ascii_case(TAG_PARKED));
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
    if let Some(ref eh) = external_hold {
        body_obj.insert(
            "external_hold".into(),
            serde_json::to_value(eh).map_err(|e| e.to_string())?,
        );
    }
    if !acceptance.is_empty() {
        body_obj.insert("acceptance".into(), json!(acceptance));
    }
    if !checks.is_empty() {
        body_obj.insert("checks".into(), json!(checks));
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
    let explicit_decision_id = req.decision_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut linked_decision: Option<super::lifecycle::LinkedOpenDecision> = None;
    if status == TaskStatus::Blocked {
        let bk = match req.blocked_kind {
            Some(BlockedKind::Owner) => {
                linked_decision = Some(super::lifecycle::resolve_open_canonical_decision(
                    store,
                    &task_id,
                    None,
                    explicit_decision_id,
                )?);
                BlockedKind::Owner
            }
            Some(other) => other,
            None if external_hold.is_some() => BlockedKind::External,
            None if !clean_deps.is_empty() => BlockedKind::Dependency,
            None if parked_reason.is_some() || has_tag(&tags, TAG_PARKED) => BlockedKind::Parked,
            None if explicit_decision_id.is_some() => {
                linked_decision = Some(super::lifecycle::resolve_open_canonical_decision(
                    store,
                    &task_id,
                    None,
                    explicit_decision_id,
                )?);
                BlockedKind::Owner
            }
            None => {
                if let Some((id, version)) =
                    super::lifecycle::find_linked_open_canonical_decision(
                        store, &task_id, None, None,
                    )?
                {
                    linked_decision = Some(super::lifecycle::LinkedOpenDecision {
                        id,
                        version,
                        add_edge: false,
                    });
                    BlockedKind::Owner
                } else {
                    BlockedKind::External
                }
            }
        };
        body_obj.insert("blocked_kind".into(), json!(bk));
        if let Some(ref br) = blocked_reason {
            body_obj.insert("blocked_reason".into(), json!(br));
        }
    }
    if linked_decision.is_none() && explicit_decision_id.is_some() {
        linked_decision = Some(super::lifecycle::resolve_open_canonical_decision(
            store,
            &task_id,
            None,
            explicit_decision_id,
        )?);
    }

    let actor = caller.principal.as_str();
    let body_val = Value::Object(body_obj);
    ops.push(CommitOp::PutNode {
        id: Some(task_id.clone()),
        tags: tags.clone(),
        owner: actor.to_string(),
        body: body_val.clone(),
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
                dst: Handle::Node(task_id.clone()),
                kind: Some(super::lifecycle::EDGE_KIND_INBOX_FOR.into()),
            });
        }
    }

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
    store: &dyn StoreBackend,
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
