//! Lead-coordination MCP tools (`task_*`, `store_reply`, `store_conversation`,
//! `set_waiting_on`, `swarm_*`) split from `mcp_tools.rs` to keep modules <= 2,500 LOC.

use super::*;

pub(crate) const MAIN_CHANNEL: &str = "main";
pub(crate) const CHANNEL_TAG_PREFIX: &str = "channel:";
const TASKS_DAG_EPOCH_NODE_ID: &str = "tasks:dag_epoch";
const MAX_TASK_DEPTH: usize = 8;
const MAX_MCP_CAS_RETRIES: usize = 8;
pub(crate) const MAX_THREAD_SCAN_NODES: usize = 1024;

static MCP_MSG_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn clean_node_id(label: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    validate_id(label, s).map(str::to_string)
}

fn dedup_preserve(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    items.into_iter().filter(|s| seen.insert(s.clone())).collect()
}

fn require_live_task(store: &dyn StoreBackend, label: &str, raw: &str) -> Result<String, String> {
    let id = clean_node_id(label, raw)?;
    store
        .node_get(&id)?
        .filter(|n| !n.deleted && n.has_tag(NODE_KIND_TASK))
        .ok_or_else(|| format!("{label}: unknown task '{id}'"))?;
    Ok(id)
}

fn task_edge_targets(store: &dyn StoreBackend, task_id: &str, kind: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = store
        .edge_list_kind(Some(task_id), None, Some(kind))?
        .into_iter()
        .filter_map(|e| e.dst.trim().strip_prefix("node:").map(str::to_string))
        .collect();
    out.sort();
    out.dedup();
    Ok(out)
}

fn validate_subtask_parent(store: &dyn StoreBackend, task_id: &str, parent_id: &str) -> Result<BTreeSet<String>, String> {
    if parent_id == task_id {
        return Err(format!("subtask_of cycle detected: '{task_id}' cannot be its own parent"));
    }
    let mut ancestors = BTreeSet::new();
    let mut cur = parent_id.to_string();
    let mut depth = 1usize;
    loop {
        if cur == task_id || !ancestors.insert(cur.clone()) {
            return Err(format!("subtask_of cycle detected involving '{cur}'"));
        }
        if depth > MAX_TASK_DEPTH {
            return Err(format!("subtask_of depth exceeds maximum ({MAX_TASK_DEPTH})"));
        }
        let parents = task_edge_targets(store, &cur, EDGE_SUBTASK_OF)?;
        match parents.into_iter().next() {
            Some(next) => {
                cur = next;
                depth += 1;
            }
            None => break,
        }
    }
    Ok(ancestors)
}

fn validate_depends_on_acyclic(
    store: &dyn StoreBackend,
    task_id: &str,
    deps: &[String],
    ancestors: &BTreeSet<String>,
) -> Result<(), String> {
    let mut queue = std::collections::VecDeque::new();
    let mut seen = BTreeSet::new();
    for dep in deps {
        if dep == task_id {
            return Err(format!("depends_on cycle detected: '{task_id}' cannot depend on itself"));
        }
        if ancestors.contains(dep) {
            return Err(format!("task '{task_id}' cannot depend on ancestor '{dep}'"));
        }
        if seen.insert(dep.clone()) {
            queue.push_back(dep.clone());
        }
    }
    while let Some(cur) = queue.pop_front() {
        for next in task_edge_targets(store, &cur, EDGE_DEPENDS_ON)? {
            if next == task_id {
                return Err(format!("depends_on cycle detected involving '{task_id}' and '{cur}'"));
            }
            if seen.insert(next.clone()) {
                queue.push_back(next);
            }
        }
        for anc in task_edge_targets(store, &cur, EDGE_SUBTASK_OF)? {
            if anc == task_id {
                return Err(format!("task '{task_id}' cannot depend on descendant '{cur}'"));
            }
            if seen.insert(anc.clone()) {
                queue.push_back(anc);
            }
        }
    }
    Ok(())
}

fn dag_epoch_bump(store: &dyn StoreBackend, actor: &str, now_ms: i64) -> Result<(Precondition, CommitOp), String> {
    let cur = store.node_get(TASKS_DAG_EPOCH_NODE_ID)?.filter(|n| !n.deleted);
    let (epoch, version, owner) = match cur {
        Some(n) => (
            n.body.get("epoch").and_then(Value::as_u64).unwrap_or(0),
            n.version,
            n.owner,
        ),
        None => (0, 0, actor.to_string()),
    };
    let next_epoch = epoch.saturating_add(1).max(1);
    Ok((
        Precondition::NodeVersion {
            id: TASKS_DAG_EPOCH_NODE_ID.to_string(),
            expected: version,
        },
        CommitOp::PutNode {
            id: Some(TASKS_DAG_EPOCH_NODE_ID.to_string()),
            tags: vec!["state".into(), "task_dag_epoch".into()],
            owner,
            body: json!({ "epoch": next_epoch, "updated_at_ms": now_ms }),
        },
    ))
}

fn resolve_origin_message(store: &dyn StoreBackend, raw: &str) -> Result<(String, Option<String>), String> {
    let id = clean_node_id("origin_message_id", raw)?;
    store
        .node_get(&id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("origin_message_id: unknown node '{id}'"))?;
    let root = crate::standing::resolve_thread_root(store, &id);
    Ok((id, root))
}

pub(crate) type TaskRelations = (Option<String>, Vec<String>, Vec<String>);

pub(crate) fn task_relations(store: &dyn StoreBackend, id: &str) -> Result<TaskRelations, String> {
    let parent_id = task_edge_targets(store, id, EDGE_SUBTASK_OF)?.into_iter().next();
    let depends_on = task_edge_targets(store, id, EDGE_DEPENDS_ON)?;
    let mut derived_from: Vec<String> = store
        .edge_list_kind(Some(id), None, Some(EDGE_DERIVED_FROM))?
        .into_iter()
        .map(|e| e.dst)
        .collect();
    derived_from.sort();
    derived_from.dedup();
    Ok((parent_id, depends_on, derived_from))
}

pub(crate) fn exec_task_create(ctx: &McpCallContext, args: &Value) -> Result<Value, String> {
    let title = req_arg_str(args, "title")?;
    let status = opt_non_empty_str(args.get("status")).unwrap_or_else(|| "todo".into());
    if !ALLOWED_TASK_STATUSES.contains(&status.as_str()) {
        return Err(format!("invalid task status '{status}'"));
    }
    let priority = args.get("priority").and_then(Value::as_i64).unwrap_or(2);
    let owner_actor = opt_non_empty_str(args.get("owner"))
        .map(|raw| parse_actor_handle(&raw))
        .transpose()?;
    let channel = opt_non_empty_str(args.get("channel"))
        .map(|raw| normalize_channel_slug(&raw))
        .transpose()?;
    let origin = opt_non_empty_str(args.get("origin_message_id"))
        .map(|raw| resolve_origin_message(ctx.store.as_ref(), &raw))
        .transpose()?;
    let parent_id = opt_non_empty_str(args.get("parent_id"))
        .map(|raw| require_live_task(ctx.store.as_ref(), "parent_id", &raw))
        .transpose()?;
    let mut depends_on = Vec::new();
    for raw in dedup_preserve(opt_str_vec(args.get("depends_on"))) {
        let dep = require_live_task(ctx.store.as_ref(), "depends_on", &raw)?;
        if !depends_on.contains(&dep) {
            depends_on.push(dep);
        }
    }
    let acceptance = opt_str_vec(args.get("acceptance"));
    let checks = dedup_preserve(opt_str_vec(args.get("checks")));
    let file_scopes = dedup_preserve(opt_str_vec(args.get("file_scopes")));
    let id = format!("task-{}", &generate_store_uid()?[..12]);
    let mut tags = vec![
        NODE_KIND_TASK.into(),
        format!("status:{status}"),
        format!("priority:{priority}"),
    ];
    if let Some(ref ch) = channel {
        tags.push(format!("{CHANNEL_TAG_PREFIX}{ch}"));
    }
    let user_tags = opt_str_vec(args.get("tags"));
    check_not_reserved_node(&user_tags, None)?;
    for raw in user_tags {
        let norm = impromptu_core::state::normalize_tag(&raw)?;
        if !norm.starts_with("status:")
            && !norm.starts_with("priority:")
            && (channel.is_none() || !norm.starts_with(CHANNEL_TAG_PREFIX))
        {
            tags.push(norm);
        }
    }
    let mut body = serde_json::Map::new();
    body.insert("title".into(), json!(title));
    body.insert(
        "description".into(),
        json!(opt_non_empty_str(args.get("description")).unwrap_or_default()),
    );
    body.insert("status".into(), json!(status));
    body.insert("priority".into(), json!(priority));
    if let Some(ref actor) = owner_actor {
        body.insert("owner".into(), json!(actor.as_str()));
    }
    if let Some(ref ch) = channel {
        body.insert("channel".into(), json!(ch));
    }
    if let Some((ref om, ref otid)) = origin {
        body.insert("origin_message_id".into(), json!(om));
        body.insert("origins".into(), json!([om]));
        if let Some(root) = otid {
            body.insert("origin_thread_id".into(), json!(root));
        }
    }
    if !acceptance.is_empty() {
        body.insert("acceptance".into(), json!(acceptance));
    }
    if !checks.is_empty() {
        body.insert("checks".into(), json!(checks));
    }
    if !file_scopes.is_empty() {
        body.insert("file_scopes".into(), json!(file_scopes));
    }
    let has_dag = parent_id.is_some() || !depends_on.is_empty();
    let actor_p = ctx.caller.principal.clone();
    let mut committed = false;
    for _ in 0..MAX_MCP_CAS_RETRIES {
        let ancestors = match parent_id.as_deref() {
            Some(pid) => validate_subtask_parent(ctx.store.as_ref(), &id, pid)?,
            None => BTreeSet::new(),
        };
        if !depends_on.is_empty() {
            validate_depends_on_acyclic(ctx.store.as_ref(), &id, &depends_on, &ancestors)?;
        }
        let mut pre = vec![Precondition::NodeVersion {
            id: id.clone(),
            expected: 0,
        }];
        let mut ops = Vec::new();
        if has_dag {
            let (ep_pre, ep_op) =
                dag_epoch_bump(ctx.store.as_ref(), &actor_p, ctx.store.now_ms())?;
            pre.push(ep_pre);
            ops.push(ep_op);
        }
        ops.push(CommitOp::PutNode {
            id: Some(id.clone()),
            tags: tags.clone(),
            owner: actor_p.clone(),
            body: Value::Object(body.clone()),
        });
        if let Some(ref actor) = owner_actor {
            ops.push(CommitOp::PutEdge {
                actor: actor_p.clone(),
                src: id.clone(),
                dst: actor.clone(),
                kind: Some(EDGE_ASSIGNED_TO.into()),
            });
        }
        if let Some(ref pid) = parent_id {
            ops.push(CommitOp::PutEdge {
                actor: actor_p.clone(),
                src: id.clone(),
                dst: Handle::Node(pid.clone()),
                kind: Some(EDGE_SUBTASK_OF.into()),
            });
        }
        for dep in &depends_on {
            ops.push(CommitOp::PutEdge {
                actor: actor_p.clone(),
                src: id.clone(),
                dst: Handle::Node(dep.clone()),
                kind: Some(EDGE_DEPENDS_ON.into()),
            });
        }
        if let Some((ref om, _)) = origin {
            ops.push(CommitOp::PutEdge {
                actor: actor_p.clone(),
                src: id.clone(),
                dst: Handle::Node(om.clone()),
                kind: Some(EDGE_DERIVED_FROM.into()),
            });
        }
        ops.push(CommitOp::EmitEvent {
            kind: "task.created".into(),
            actor: actor_p.clone(),
            target: id.clone(),
            payload: json!({
                "task_id": id,
                "title": title,
                "status": status,
                "parent_id": parent_id,
            }),
        });
        match ctx.store.commit_as(&ctx.caller, &pre, &ops) {
            Ok(_) => {
                committed = true;
                break;
            }
            Err(CommitError::PreconditionFailed(_)) if has_dag => continue,
            Err(e) => return Err(format!("task_create: {e}")),
        }
    }
    if !committed {
        return Err(format!("task_create: CAS contention creating '{id}'"));
    }
    let task = ctx.store.node_get(&id)?;
    let derived_from: Vec<String> = origin
        .map(|(om, _)| vec![format!("node:{om}")])
        .unwrap_or_default();
    Ok(json!({
        "task_id": id,
        "task": task,
        "parent_id": parent_id,
        "depends_on": depends_on,
        "derived_from": derived_from,
    }))
}

pub(crate) fn query_tasks(
    store: &dyn StoreBackend,
    args: &Value,
    scan_limit: usize,
) -> Result<Vec<Node>, String> {
    let status = opt_non_empty_str(args.get("status"));
    let channel = opt_non_empty_str(args.get("channel"))
        .map(|raw| normalize_channel_slug(&raw))
        .transpose()?;
    let parent_id = opt_non_empty_str(args.get("parent_id"))
        .map(|raw| clean_node_id("parent_id", &raw))
        .transpose()?;
    let dep_id = opt_non_empty_str(args.get("depends_on"))
        .map(|raw| clean_node_id("depends_on", &raw))
        .transpose()?;
    let origin_id = opt_non_empty_str(args.get("origin_message_id"))
        .map(|raw| clean_node_id("origin_message_id", &raw))
        .transpose()?;
    let mut tags = vec![NODE_KIND_TASK.to_string()];
    if let Some(ref s) = status {
        tags.push(format!("status:{s}"));
    }
    if let Some(ref ch) = channel {
        tags.push(format!("{CHANNEL_TAG_PREFIX}{ch}"));
    }
    let parent_set: Option<BTreeSet<String>> = parent_id
        .as_deref()
        .map(|pid| {
            Ok::<_, String>(
                store
                    .edge_list_kind(None, Some(&format!("node:{pid}")), Some(EDGE_SUBTASK_OF))?
                    .into_iter()
                    .map(|e| e.src)
                    .collect(),
            )
        })
        .transpose()?;
    let dep_set: Option<BTreeSet<String>> = dep_id
        .as_deref()
        .map(|did| {
            Ok::<_, String>(
                store
                    .edge_list_kind(None, Some(&format!("node:{did}")), Some(EDGE_DEPENDS_ON))?
                    .into_iter()
                    .map(|e| e.src)
                    .collect(),
            )
        })
        .transpose()?;
    let has_post_filter = parent_set.is_some() || dep_set.is_some() || origin_id.is_some();
    let candidates = if let Some(ids) = parent_set.as_ref().or(dep_set.as_ref()) {
        let mut out = Vec::new();
        for cid in ids {
            if let Some(n) = store.node_get(cid)?.filter(|n| !n.deleted) {
                if tags.iter().all(|t| n.has_tag(t)) {
                    out.push(n);
                }
            }
        }
        out
    } else {
        store.node_query(NodeQuery {
            tags,
            limit: Some(if has_post_filter {
                MAX_THREAD_SCAN_NODES
            } else {
                scan_limit.min(MAX_THREAD_SCAN_NODES)
            }),
            ..Default::default()
        })?
    };
    Ok(candidates
        .into_iter()
        .filter(|n| {
            parent_set.as_ref().is_none_or(|s| s.contains(&n.id))
                && dep_set.as_ref().is_none_or(|s| s.contains(&n.id))
                && origin_id.as_deref().is_none_or(|om| {
                    n.body.get("origin_message_id").and_then(Value::as_str) == Some(om)
                })
        })
        .collect())
}

pub(super) fn task_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new_blocking(
            "task_create",
            "tasks",
            "Create a Store task node with canonical tags, provenance, and DAG edges (omits human thread_id).",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["title"],
                "properties": {
                    "title": { "type": "string", "minLength": 1, "maxLength": 512 },
                    "description": { "type": ["string", "null"] },
                    "status": { "type": ["string", "null"] },
                    "priority": { "type": ["integer", "null"], "minimum": 0, "maximum": 4 },
                    "owner": { "type": ["string", "null"] },
                    "channel": { "type": ["string", "null"] },
                    "origin_message_id": { "type": ["string", "null"] },
                    "parent_id": { "type": ["string", "null"] },
                    "acceptance": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "checks": {
                        "type": ["array", "null"],
                        "maxItems": 10,
                        "items": { "type": "string", "minLength": 1, "maxLength": 2000 },
                        "description": "Shell commands that prove the task works, such as the project's own test command. The system runs them itself in the worker's workspace after hand-off, and every one must exit 0 before review or done. Leave empty only when nothing can be run."
                    },
                    "file_scopes": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "depends_on": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "tags": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } }
                }
            }),
            |ctx, args| exec_task_create(&ctx, &args),
        )
        .expect("task_create"),
        McpToolSpec::new_blocking(
            "task_update",
            "tasks",
            "Update an existing Store task node's fields, provenance, or DAG edges (omits human thread_id).",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["task_id"],
                "properties": {
                    "task_id": { "type": "string", "minLength": 1 },
                    "title": { "type": ["string", "null"] },
                    "description": { "type": ["string", "null"] },
                    "status": { "type": ["string", "null"] },
                    "priority": { "type": ["integer", "null"], "minimum": 0, "maximum": 4 },
                    "active_form": { "type": ["string", "null"], "maxLength": 160 },
                    "channel": { "type": ["string", "null"] },
                    "origin_message_id": { "type": ["string", "null"] },
                    "parent_id": { "type": ["string", "null"] },
                    "acceptance": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "checks": {
                        "type": ["array", "null"],
                        "maxItems": 10,
                        "items": { "type": "string", "minLength": 1, "maxLength": 2000 },
                        "description": "Shell commands that prove the task works, such as the project's own test command. The system runs them itself in the worker's workspace after hand-off, and every one must exit 0 before review or done. Leave empty only when nothing can be run."
                    },
                    "file_scopes": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "depends_on": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "expected_version": { "type": ["integer", "null"], "minimum": 0 }
                }
            }),
            |ctx, args| {
                let id = clean_node_id("task_id", req_arg_str(&args, "task_id")?)?;
                let explicit_ver = args.get("expected_version").and_then(Value::as_u64);
                let new_status = opt_non_empty_str(args.get("status"));
                if let Some(ref s) = new_status {
                    if !ALLOWED_TASK_STATUSES.contains(&s.as_str()) {
                        return Err(format!("invalid task status '{s}'"));
                    }
                }
                let new_channel = match args.get("channel").and_then(Value::as_str) {
                    Some(raw) if raw.trim().is_empty() => Some(None),
                    Some(raw) => Some(Some(normalize_channel_slug(raw)?)),
                    None => None,
                };
                let new_origin = opt_non_empty_str(args.get("origin_message_id"))
                    .map(|raw| resolve_origin_message(ctx.store.as_ref(), &raw))
                    .transpose()?;
                let new_parent = match args.get("parent_id").and_then(Value::as_str) {
                    Some(raw) if raw.trim().is_empty() => Some(None),
                    Some(raw) => Some(Some(require_live_task(ctx.store.as_ref(), "parent_id", raw)?)),
                    None => None,
                };
                let new_deps = match args.get("depends_on") {
                    Some(Value::Array(_)) => {
                        let mut out = Vec::new();
                        for raw in dedup_preserve(opt_str_vec(args.get("depends_on"))) {
                            let dep = require_live_task(ctx.store.as_ref(), "depends_on", &raw)?;
                            if !out.contains(&dep) {
                                out.push(dep);
                            }
                        }
                        Some(out)
                    }
                    _ => None,
                };
                let actor_p = ctx.caller.principal.clone();
                let mut committed = false;
                for _ in 0..MAX_MCP_CAS_RETRIES {
                    let cur = ctx
                        .store
                        .node_get(&id)?
                        .filter(|n| !n.deleted && n.has_tag(NODE_KIND_TASK))
                        .ok_or_else(|| format!("unknown task '{id}'"))?;
                    let mut tags = cur.tags.clone();
                    let mut body = cur.body.clone();
                    let obj = body
                        .as_object_mut()
                        .ok_or_else(|| format!("task '{id}' body is not an object"))?;
                    if let Some(ref status) = new_status {
                        tags.retain(|t| !t.starts_with("status:"));
                        tags.push(format!("status:{status}"));
                        obj.insert("status".into(), Value::String(status.clone()));
                    }
                    if let Some(priority) = args.get("priority").and_then(Value::as_i64) {
                        tags.retain(|t| !t.starts_with("priority:"));
                        tags.push(format!("priority:{priority}"));
                        obj.insert("priority".into(), json!(priority));
                    }
                    for field in ["title", "description", "active_form"] {
                        if let Some(v) = args.get(field).and_then(Value::as_str) {
                            obj.insert(field.into(), Value::String(v.into()));
                        }
                    }
                    if let Some(ref ch_opt) = new_channel {
                        tags.retain(|t| !t.starts_with(CHANNEL_TAG_PREFIX));
                        match ch_opt {
                            Some(ch) => {
                                tags.push(format!("{CHANNEL_TAG_PREFIX}{ch}"));
                                obj.insert("channel".into(), json!(ch));
                            }
                            None => {
                                obj.remove("channel");
                            }
                        }
                    }
                    if matches!(args.get("acceptance"), Some(Value::Array(_))) {
                        obj.insert("acceptance".into(), json!(opt_str_vec(args.get("acceptance"))));
                    }
                    if matches!(args.get("checks"), Some(Value::Array(_))) {
                        let checks = dedup_preserve(opt_str_vec(args.get("checks")));
                        obj.insert("checks".into(), json!(checks));
                    }
                    if matches!(args.get("file_scopes"), Some(Value::Array(_))) {
                        obj.insert(
                            "file_scopes".into(),
                            json!(dedup_preserve(opt_str_vec(args.get("file_scopes")))),
                        );
                    }
                    if let Some((ref om, ref otid)) = new_origin {
                        obj.insert("origin_message_id".into(), json!(om));
                        if let Some(root) = otid {
                            obj.insert("origin_thread_id".into(), json!(root));
                        }
                        let mut origs = opt_str_vec(obj.get("origins"));
                        if !origs.contains(om) {
                            origs.push(om.clone());
                        }
                        obj.insert("origins".into(), json!(origs));
                    }

                    let cur_parents = task_edge_targets(ctx.store.as_ref(), &id, EDGE_SUBTASK_OF)?;
                    let cur_deps = task_edge_targets(ctx.store.as_ref(), &id, EDGE_DEPENDS_ON)?;
                    let eff_parent = match &new_parent {
                        Some(p) => p.clone(),
                        None => cur_parents.first().cloned(),
                    };
                    let eff_deps = new_deps.as_ref().unwrap_or(&cur_deps);
                    let mut edge_ops = Vec::new();
                    if let Some(ref want_p) = new_parent {
                        for old in &cur_parents {
                            if want_p.as_deref() != Some(old.as_str()) {
                                edge_ops.push(CommitOp::DeleteEdge {
                                    actor: actor_p.clone(),
                                    src: id.clone(),
                                    dst: Handle::Node(old.clone()),
                                    kind: Some(EDGE_SUBTASK_OF.into()),
                                });
                            }
                        }
                        if let Some(pid) = want_p {
                            if !cur_parents.contains(pid) {
                                edge_ops.push(CommitOp::PutEdge {
                                    actor: actor_p.clone(),
                                    src: id.clone(),
                                    dst: Handle::Node(pid.clone()),
                                    kind: Some(EDGE_SUBTASK_OF.into()),
                                });
                            }
                        }
                    }
                    if let Some(ref want_d) = new_deps {
                        for old in &cur_deps {
                            if !want_d.contains(old) {
                                edge_ops.push(CommitOp::DeleteEdge {
                                    actor: actor_p.clone(),
                                    src: id.clone(),
                                    dst: Handle::Node(old.clone()),
                                    kind: Some(EDGE_DEPENDS_ON.into()),
                                });
                            }
                        }
                        for dep in want_d {
                            if !cur_deps.contains(dep) {
                                edge_ops.push(CommitOp::PutEdge {
                                    actor: actor_p.clone(),
                                    src: id.clone(),
                                    dst: Handle::Node(dep.clone()),
                                    kind: Some(EDGE_DEPENDS_ON.into()),
                                });
                            }
                        }
                    }
                    let mutated_dag = !edge_ops.is_empty();
                    if mutated_dag {
                        let ancestors = match eff_parent.as_deref() {
                            Some(pid) => validate_subtask_parent(ctx.store.as_ref(), &id, pid)?,
                            None => BTreeSet::new(),
                        };
                        validate_depends_on_acyclic(ctx.store.as_ref(), &id, eff_deps, &ancestors)?;
                    }
                    let mut pre = vec![Precondition::NodeVersion {
                        id: id.clone(),
                        expected: explicit_ver.unwrap_or(cur.version),
                    }];
                    let mut ops = Vec::new();
                    if mutated_dag {
                        let (ep_pre, ep_op) =
                            dag_epoch_bump(ctx.store.as_ref(), &actor_p, ctx.store.now_ms())?;
                        pre.push(ep_pre);
                        ops.push(ep_op);
                    }
                    let eff_status = obj
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("todo")
                        .to_string();
                    ops.push(CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags,
                        owner: cur.owner,
                        body,
                    });
                    ops.extend(edge_ops);
                    if let Some((ref om, _)) = new_origin {
                        let dst = Handle::Node(om.clone());
                        let exists = ctx
                            .store
                            .edge_list_kind(Some(&id), Some(&dst.as_str()), Some(EDGE_DERIVED_FROM))?
                            .into_iter()
                            .next()
                            .is_some();
                        if !exists {
                            ops.push(CommitOp::PutEdge {
                                actor: actor_p.clone(),
                                src: id.clone(),
                                dst,
                                kind: Some(EDGE_DERIVED_FROM.into()),
                            });
                        }
                    }
                    ops.push(CommitOp::EmitEvent {
                        kind: "task.updated".into(),
                        actor: actor_p.clone(),
                        target: id.clone(),
                        payload: json!({ "task_id": id, "status": eff_status }),
                    });
                    match ctx.store.commit_as(&ctx.caller, &pre, &ops) {
                        Ok(_) => {
                            committed = true;
                            break;
                        }
                        Err(CommitError::PreconditionFailed(_)) if explicit_ver.is_none() => {
                            continue;
                        }
                        Err(e) => return Err(format!("task_update: {e}")),
                    }
                }
                if !committed {
                    return Err(format!("task_update: CAS contention updating '{id}'"));
                }
                let updated = ctx.store.node_get(&id)?;
                let (parent_id, depends_on, derived_from) = task_relations(ctx.store.as_ref(), &id)?;
                Ok(json!({
                    "task": updated,
                    "parent_id": parent_id,
                    "depends_on": depends_on,
                    "derived_from": derived_from,
                }))
            },
        )
        .expect("task_update"),
        McpToolSpec::new_blocking(
            "task_get",
            "tasks",
            "Fetch a single Store task node by task_id with parent_id, depends_on, and derived_from.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["task_id"],
                "properties": { "task_id": { "type": "string", "minLength": 1 } }
            }),
            |ctx, args| {
                let id = clean_node_id("task_id", req_arg_str(&args, "task_id")?)?;
                let task = ctx
                    .store
                    .node_get(&id)?
                    .filter(|n| !n.deleted && n.has_tag(NODE_KIND_TASK));
                let (parent_id, depends_on, derived_from) = if task.is_some() {
                    task_relations(ctx.store.as_ref(), &id)?
                } else {
                    (None, Vec::new(), Vec::new())
                };
                Ok(json!({
                    "found": task.is_some(),
                    "task": task,
                    "parent_id": parent_id,
                    "depends_on": depends_on,
                    "derived_from": derived_from,
                }))
            },
        )
        .expect("task_get"),
        McpToolSpec::new_blocking(
            "task_list",
            "tasks",
            "List Store task nodes filtered by status, channel, parent_id, depends_on, origin_message_id, and limit.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "status": { "type": ["string", "null"] },
                    "channel": { "type": ["string", "null"] },
                    "parent_id": { "type": ["string", "null"] },
                    "depends_on": { "type": ["string", "null"] },
                    "origin_message_id": { "type": ["string", "null"] },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| {
                let limit = clamp_limit(args.get("limit"));
                let mut tasks = query_tasks(ctx.store.as_ref(), &args, limit)?;
                tasks.truncate(limit);
                Ok(json!({ "count": tasks.len(), "tasks": tasks }))
            },
        )
        .expect("task_list"),
    ]
}

pub(crate) fn node_channel(node: &Node) -> Option<String> {
    node.tags
        .iter()
        .find_map(|t| t.strip_prefix(CHANNEL_TAG_PREFIX))
        .or_else(|| node.body.get("channel").and_then(Value::as_str))
        .or_else(|| {
            node.has_tag("branch")
                .then(|| node.body.get("origin_channel").and_then(Value::as_str))
                .flatten()
        })
        .and_then(|raw| normalize_channel_slug(raw).ok())
}

pub(crate) fn is_chat_msg(node: &Node) -> bool {
    !node.deleted
        && !node.has_tag("diff_comment")
        && !node.has_tag("diff_review")
        && (node.has_tag(NODE_KIND_MESSAGE) || node.has_tag("post"))
}

pub(crate) fn msg_sort_key(node: &Node) -> (i64, String) {
    let ts = node
        .body
        .get("created_at")
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    (ts, node.id.clone())
}

pub(crate) struct StoreMessageInput {
    pub text: String,
    pub thread_id: Option<String>,
    pub node_id: Option<String>,
    pub channel: Option<String>,
    pub to: Vec<String>,
    pub waiting_on: Vec<String>,
    pub waiting_on_explicit: bool,
    pub decision: Option<Value>,
}

pub(crate) struct CommittedStoreMessage {
    pub message_id: String,
    pub thread_id: String,
    pub channel: String,
    pub author: String,
    pub head_seq: u64,
    pub decision_id: Option<String>,
}

const EVENT_WAIT_OPENED: &str = "wait.opened";
const TAG_BRANCH: &str = "branch";

fn is_side_question_node(n: &Node) -> bool {
    !n.deleted
        && n.has_tag(TAG_BRANCH)
        && n.body.get("side_question").and_then(Value::as_bool) == Some(true)
}

fn node_human_author(n: &Node) -> Option<String> {
    let cand = n
        .body
        .get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| n.owner.trim());
    let low = cand.to_ascii_lowercase();
    impromptu_core::state::is_human_principal(&low).then_some(low)
}

fn strip_markdown_noise_for_ask(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut in_fence = false;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.starts_with('>') {
            continue;
        }
        let mut in_code = false;
        for ch in line.chars() {
            if ch == '`' {
                in_code = !in_code;
                out.push(' ');
            } else if !in_code {
                out.push(ch);
            }
        }
        out.push('\n');
    }
    out
}

/// Conservative check for an untagged human-directed question in MCP `store_reply`
/// (ignores fenced code, inline code, blockquotes, and URLs/query strings).
fn looks_like_untagged_mcp_ask(body: &str) -> bool {
    let stripped = strip_markdown_noise_for_ask(body);
    let mut words = Vec::new();
    for raw_tok in stripped.split_whitespace() {
        let low_tok = raw_tok.trim_start_matches(['(', '[', '<', '"', '\'']).to_ascii_lowercase();
        if low_tok.starts_with("http://")
            || low_tok.starts_with("https://")
            || low_tok.starts_with("aux://")
            || low_tok.starts_with("/?")
        {
            continue;
        }
        let tail = raw_tok.trim_end_matches([')', ']', '"', '\'', '!', '*', '_']);
        if tail.ends_with('?') && !tail.contains('=') {
            let stem = tail.trim_end_matches('?');
            if stem.chars().any(|c| c.is_ascii_alphanumeric()) {
                return true;
            }
        }
        words.push(raw_tok);
    }
    if words.is_empty() {
        return false;
    }
    let norm = words.join(" ").replace('\u{2019}', "'").to_ascii_lowercase();
    for phrase in [
        "please confirm",
        "say the word",
        "should i proceed",
        "need your approval",
        "need your decision",
        "need your confirmation",
        "awaiting your approval",
        "awaiting your decision",
        "waiting for your approval",
        "waiting for your decision",
    ] {
        for (pos, _) in norm.match_indices(phrase) {
            let before = norm[..pos].trim_end();
            let negated = ["don't", "do not", "no", "not", "without", "doesn't", "does not"]
                .iter()
                .any(|neg| {
                    before.strip_suffix(neg).is_some_and(|prefix| {
                        prefix.chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric())
                    })
                });
            if !negated {
                return true;
            }
        }
    }
    false
}

fn extract_human_wait_targets(planned: &PlannedWaitOps) -> Vec<String> {
    let mut out = Vec::new();
    for op in &planned.ops {
        if let CommitOp::EmitEvent { kind, payload, .. } = op {
            if kind == EVENT_WAIT_OPENED {
                if let Some(wt) = payload.get("wait_target").and_then(Value::as_str) {
                    let low = wt.trim().to_ascii_lowercase();
                    if crate::inbox_decision::is_human_wait_target(&low) && !out.contains(&low) {
                        out.push(low);
                    }
                }
            }
        }
    }
    out
}

pub(crate) async fn commit_store_message(
    ctx: &McpCallContext,
    input: StoreMessageInput,
) -> Result<CommittedStoreMessage, String> {
    let StoreMessageInput {
        text,
        thread_id,
        node_id,
        channel: explicit_channel,
        to,
        waiting_on: raw_waits,
        waiting_on_explicit,
        decision: raw_decision,
    } = input;
    let (channel, now, thread_node, thread_root_node, target_node) = {
        let st = Arc::clone(&ctx.store);
        let tid_c = thread_id.clone();
        let nid_c = node_id.clone();
        crate::run_store_blocking(move || {
            let thread_node = match tid_c.as_deref() {
                Some(tid) => st.node_get(tid)?.filter(|n| !n.deleted),
                None => None,
            };
            let thread_root_node = tid_c
                .as_deref()
                .and_then(|tid| crate::standing::resolve_thread_root(st.as_ref(), tid))
                .and_then(|rid| st.node_get(&rid).ok().flatten())
                .filter(|n| !n.deleted);
            let target_node = match nid_c.as_deref() {
                Some(nid) => Some(
                    st.node_get(nid)?
                        .filter(|n| !n.deleted)
                        .ok_or_else(|| format!("node_id: unknown node '{nid}'"))?,
                ),
                None => None,
            };
            let channel = if let Some(raw) = explicit_channel {
                normalize_channel_slug(&raw)?
            } else {
                thread_node
                    .as_ref()
                    .and_then(node_channel)
                    .or_else(|| thread_root_node.as_ref().and_then(node_channel))
                    .or_else(|| target_node.as_ref().and_then(node_channel))
                    .unwrap_or_else(|| MAIN_CHANNEL.into())
            };
            let now = st.now_ms();
            Ok((channel, now, thread_node, thread_root_node, target_node))
        })
        .await?
    };
    let in_side_question = thread_node.as_ref().is_some_and(is_side_question_node)
        || thread_root_node.as_ref().is_some_and(is_side_question_node);
    let mut to_handles = Vec::new();
    for raw in dedup_preserve(to) {
        let h = parse_actor_handle(&raw)?;
        if !to_handles.contains(&h) {
            to_handles.push(h);
        }
    }
    let to_strs: Vec<String> = to_handles.iter().map(Handle::as_str).collect();
    if let Some(ref dec_val) = raw_decision {
        if in_side_question || raw_waits.is_empty() {
            crate::inbox_decision::validate_mcp_reply_decision(dec_val, &[], in_side_question)?;
        }
    } else if !waiting_on_explicit
        && !in_side_question
        && ctx.waiting_handler.is_some()
        && !impromptu_core::state::is_human_principal(&ctx.caller.principal)
        && !impromptu_core::state::is_store_principal(&ctx.caller.principal)
    {
        let to_human = to_strs
            .iter()
            .find(|s| crate::inbox_decision::is_human_wait_target(s))
            .cloned();
        let to_only_non_human = !to_strs.is_empty() && to_human.is_none();
        let thread_human = thread_root_node
            .as_ref()
            .or(thread_node.as_ref())
            .or(target_node.as_ref())
            .and_then(node_human_author);
        let is_main_root =
            thread_node.is_none() && target_node.is_none() && channel == MAIN_CHANNEL;
        if !to_only_non_human
            && (to_human.is_some() || thread_human.is_some() || is_main_root)
            && looks_like_untagged_mcp_ask(&text)
        {
            let suggested = to_human
                .or(thread_human)
                .unwrap_or_else(|| DEFAULT_HUMAN_PRINCIPAL.to_string());
            return Err(format!(
                "store_reply not posted: this human-directed reply appears to ask a question, \
                 confirmation, or decision without an explicit `waiting_on`. If the action is safe \
                 and reversible, proceed autonomously and report back with `waiting_on: []`. If \
                 human input is genuinely required (irreversible one-way door, policy/permission \
                 gate, or high-impact ambiguity), re-call `store_reply` with \
                 `waiting_on: [\"{suggested}\"]` and a structured `decision` (`question`, \
                 `why_blocked`, `options`, `recommendation`) to render a Decision Card; or pass \
                 `waiting_on: []` if no human reply is needed."
            ));
        }
    }
    let seq = MCP_MSG_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!(
        "msg-{:013}-{seq:06}-{}",
        now.max(0),
        &generate_store_uid()?[..8]
    );
    let planned_waits = if raw_waits.is_empty() {
        PlannedWaitOps::default()
    } else {
        let handler = ctx.waiting_handler.as_ref().ok_or_else(|| {
            "store_reply waiting_on unavailable on standalone bridge".to_string()
        })?;
        handler
            .plan_initial_waits(&ctx.caller, &id, &raw_waits)
            .await?
    };
    let human_wait_targets = if raw_decision.is_some() {
        extract_human_wait_targets(&planned_waits)
    } else {
        Vec::new()
    };
    let validated_decision = raw_decision
        .as_ref()
        .map(|d| {
            crate::inbox_decision::validate_mcp_reply_decision(
                d,
                &human_wait_targets,
                in_side_question,
            )
        })
        .transpose()?;
    let eff_tid = thread_id.as_deref().unwrap_or(&id);
    let mut tags = vec![
        NODE_KIND_MESSAGE.into(),
        format!("{CHANNEL_TAG_PREFIX}{channel}"),
        format!("agent_session:{}", ctx.session_id),
        format!("thread:{eff_tid}"),
    ];
    tags.extend(planned_waits.tags);
    let actor = ctx.caller.principal.clone();
    let mut msg_body = json!({
        "text": text,
        "body": text,
        "author": actor,
        "channel": channel,
        "created_at": now,
        "to": to_strs,
    });
    if let Some(ref tid) = thread_id {
        msg_body["thread_id"] = json!(tid);
    }
    if let Some(ref nid) = node_id {
        msg_body["node_id"] = json!(nid);
    }
    let mut ops = vec![CommitOp::PutNode {
        id: Some(id.clone()),
        tags: tags.clone(),
        owner: actor.clone(),
        body: msg_body,
    }];
    let mut edge_dsts = Vec::new();
    if let Some(ref parent) = thread_id {
        let h = Handle::Node(parent.clone());
        edge_dsts.push(h.clone());
        ops.push(CommitOp::PutEdge {
            actor: actor.clone(),
            src: id.clone(),
            dst: h,
            kind: Some(EDGE_REPLIES_TO.into()),
        });
    }
    if let Some(ref nid) = node_id {
        let h = Handle::Node(nid.clone());
        if !edge_dsts.contains(&h) {
            edge_dsts.push(h.clone());
            ops.push(CommitOp::PutEdge {
                actor: actor.clone(),
                src: id.clone(),
                dst: h,
                kind: Some(EDGE_ABOUT.into()),
            });
        }
    }
    for h in &to_handles {
        if !edge_dsts.contains(h) {
            edge_dsts.push(h.clone());
            ops.push(CommitOp::PutEdge {
                actor: actor.clone(),
                src: id.clone(),
                dst: h.clone(),
                kind: Some(EDGE_ABOUT.into()),
            });
        }
    }
    ops.extend(planned_waits.ops);
    let mut ev_handles = to_strs.clone();
    for h in edge_dsts.iter().map(Handle::as_str) {
        if !ev_handles.contains(&h) {
            ev_handles.push(h);
        }
    }
    let mut pl = json!({
        "tags": tags,
        "message_id": id,
        "author": actor,
        "body": text,
        "channel": channel,
    });
    if let Some(ref tid) = thread_id {
        pl["thread_id"] = json!(tid);
    }
    if let Some(ref nid) = node_id {
        pl["node_id"] = json!(nid);
    }
    if !to_strs.is_empty() {
        pl["to"] = json!(to_strs);
    }
    if !ev_handles.is_empty() {
        pl["handles"] = json!(ev_handles);
    }
    ops.push(CommitOp::EmitEvent {
        kind: "message".into(),
        actor: actor.clone(),
        target: to_strs
            .first()
            .cloned()
            .unwrap_or_else(|| DEFAULT_HUMAN_PRINCIPAL.into()),
        payload: pl,
    });
    let eff_root_tid = thread_root_node
        .as_ref()
        .map(|n| n.id.clone())
        .or_else(|| thread_id.clone())
        .unwrap_or_else(|| id.clone());
    let (head_seq, decision_id) = {
        let st = Arc::clone(&ctx.store);
        let caller = ctx.caller.clone();
        let pre_id = id.clone();
        let actor_c = actor.clone();
        let channel_c = channel.clone();
        let body_c = text.clone();
        crate::run_store_blocking(move || {
            let max_attempts = if validated_decision.is_some() {
                MAX_MCP_CAS_RETRIES
            } else {
                1
            };
            for attempt in 0..max_attempts {
                let mut attempt_pre = vec![Precondition::NodeVersion {
                    id: pre_id.clone(),
                    expected: 0,
                }];
                let mut attempt_ops = ops.clone();
                let mut cand_inbox_id = None;
                if let Some(ref dec) = validated_decision {
                    let (inbox_id, dec_pre, dec_ops) =
                        crate::inbox_decision::plan_mcp_reply_decision_ops(
                            st.as_ref(),
                            &crate::inbox_decision::ReplyDecisionPlanSpec {
                                decision: dec,
                                actor: &actor_c,
                                msg_id: &pre_id,
                                msg_body: &body_c,
                                thread_id: &eff_root_tid,
                                channel: &channel_c,
                                target_node: target_node.as_ref(),
                                thread_node: thread_node.as_ref(),
                                human_targets: &human_wait_targets,
                                now_ms: now,
                            },
                            attempt,
                        )?;
                    if let Some(CommitOp::PutNode { body: ref mut mb, .. }) =
                        attempt_ops.first_mut()
                    {
                        mb["decision_id"] = json!(inbox_id);
                    }
                    if let Some(CommitOp::EmitEvent {
                        payload: ref mut ep,
                        ..
                    }) = attempt_ops.last_mut()
                    {
                        ep["decision_id"] = json!(inbox_id);
                    }
                    attempt_pre.push(dec_pre);
                    attempt_ops.extend(dec_ops);
                    cand_inbox_id = Some(inbox_id);
                }
                match st.commit_as(&caller, &attempt_pre, &attempt_ops) {
                    Ok(res) => return Ok((res.head_seq, cand_inbox_id)),
                    Err(impromptu_core::state::CommitError::PreconditionFailed(_))
                        if attempt + 1 < max_attempts
                            && cand_inbox_id
                                .as_deref()
                                .is_some_and(|did| st.node_get(did).ok().flatten().is_some()) =>
                    {
                        continue;
                    }
                    Err(e) => return Err(format!("store_reply: {e}")),
                }
            }
            Err("store_reply: exceeded inbox decision ID allocation retry budget".into())
        })
        .await?
    };
    Ok(CommittedStoreMessage {
        thread_id: thread_id.unwrap_or_else(|| id.clone()),
        message_id: id,
        channel,
        author: actor,
        head_seq,
        decision_id,
    })
}

pub(crate) fn collect_thread_messages(
    store: &dyn StoreBackend,
    tid: &str,
    by_id: &mut BTreeMap<String, Node>,
) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    let mut q = std::collections::VecDeque::new();
    seen.insert(tid.to_string());
    q.push_back(tid.to_string());
    for n in store.node_query(NodeQuery {
        tags: vec![NODE_KIND_MESSAGE.into(), format!("thread:{tid}")],
        limit: Some(MAX_THREAD_SCAN_NODES),
        ..Default::default()
    })? {
        if seen.insert(n.id.clone()) && seen.len() <= MAX_THREAD_SCAN_NODES {
            q.push_back(n.id.clone());
        }
        if is_chat_msg(&n) {
            by_id.insert(n.id.clone(), n);
        }
    }
    while let Some(cur) = q.pop_front() {
        if !by_id.contains_key(&cur) {
            if let Some(n) = store.node_get(&cur)?.filter(is_chat_msg) {
                by_id.insert(n.id.clone(), n);
            }
        }
        for e in store.edge_list_kind(None, Some(&format!("node:{cur}")), Some(EDGE_REPLIES_TO))? {
            if seen.len() >= MAX_THREAD_SCAN_NODES {
                break;
            }
            if seen.insert(e.src.clone()) {
                q.push_back(e.src);
            }
        }
    }
    Ok(())
}

/// Collects array string entries verbatim (preserving whitespace-only items so
/// the delegated wait-target validator rejects them fail-closed).
fn raw_str_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

pub(super) fn swarm_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new(
            "store_reply",
            "swarm",
            "Post a Store message in a thread, node, or channel (defaults/inherits main). Proceed autonomously on safe, reversible work; when a genuine one-way door, policy/permission gate, or high-impact decision requires human input, pass waiting_on=[\"human:<id>\"] AND structured decision (question, why_blocked, options, recommendation) to render a 1-tap Decision Card instead of a bare prose question. Pass waiting_on=[] when no human reply is needed.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "body": { "type": ["string", "null"] },
                    "text": { "type": ["string", "null"] },
                    "thread_id": { "type": ["string", "null"] },
                    "node_id": { "type": ["string", "null"] },
                    "channel": { "type": ["string", "null"] },
                    "to": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "waiting_on": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "decision": crate::inbox_decision::reply_decision_json_schema()
                }
            }),
            |ctx, args| async move {
                let body_arg = opt_non_empty_str(args.get("body"));
                let text_arg = opt_non_empty_str(args.get("text"));
                let text = match (body_arg, text_arg) {
                    (Some(b), Some(t)) if b != t => {
                        return Err("conflicting 'body' and 'text' arguments".into());
                    }
                    (Some(b), _) | (None, Some(b)) => b,
                    (None, None) => return Err("'body' (or 'text') must be a non-empty string".into()),
                };
                let thread_id = opt_non_empty_str(args.get("thread_id"))
                    .map(|r| clean_node_id("thread_id", &r))
                    .transpose()?;
                let node_id = opt_non_empty_str(args.get("node_id"))
                    .map(|r| clean_node_id("node_id", &r))
                    .transpose()?;
                let waiting_on_explicit = args.get("waiting_on").is_some_and(|v| !v.is_null());
                let decision = args.get("decision").filter(|v| !v.is_null()).cloned();
                let committed = commit_store_message(
                    &ctx,
                    StoreMessageInput {
                        text,
                        thread_id,
                        node_id,
                        channel: opt_non_empty_str(args.get("channel")),
                        to: opt_str_vec(args.get("to")),
                        waiting_on: raw_str_vec(args.get("waiting_on")),
                        waiting_on_explicit,
                        decision,
                    },
                )
                .await?;
                let mut out = json!({
                    "message_id": committed.message_id,
                    "thread_id": committed.thread_id,
                    "channel": committed.channel,
                });
                if let Some(did) = committed.decision_id {
                    out["decision_id"] = json!(did);
                }
                Ok(out)
            },
        )
        .expect("store_reply"),
        McpToolSpec::new_blocking(
            "store_conversation",
            "swarm",
            "Read Store messages by thread_id (including incoming replies_to trees), node_id, or channel.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "thread_id": { "type": ["string", "null"] },
                    "node_id": { "type": ["string", "null"] },
                    "channel": { "type": ["string", "null"] },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| {
                let limit = clamp_limit(args.get("limit"));
                let thread_id = opt_non_empty_str(args.get("thread_id"))
                    .map(|r| clean_node_id("thread_id", &r))
                    .transpose()?;
                let node_id = opt_non_empty_str(args.get("node_id"))
                    .map(|r| clean_node_id("node_id", &r))
                    .transpose()?;
                let channel = opt_non_empty_str(args.get("channel"))
                    .map(|r| normalize_channel_slug(&r))
                    .transpose()?;
                let mut by_id: BTreeMap<String, Node> = BTreeMap::new();
                let mut edge_matched_node_ids: BTreeSet<String> = BTreeSet::new();
                if let Some(ref tid) = thread_id {
                    collect_thread_messages(ctx.store.as_ref(), tid, &mut by_id)?;
                    if let Some(ref nid) = node_id {
                        let dst = format!("node:{nid}");
                        for kind in [EDGE_ABOUT, EDGE_REPLIES_TO] {
                            for e in ctx.store.edge_list_kind(None, Some(&dst), Some(kind))? {
                                if by_id.contains_key(&e.src) {
                                    edge_matched_node_ids.insert(e.src);
                                }
                            }
                        }
                    }
                } else if let Some(ref nid) = node_id {
                    let dst = format!("node:{nid}");
                    for kind in [EDGE_ABOUT, EDGE_REPLIES_TO] {
                        for e in ctx.store.edge_list_kind(None, Some(&dst), Some(kind))? {
                            if by_id.len() >= MAX_THREAD_SCAN_NODES {
                                break;
                            }
                            if !by_id.contains_key(&e.src) {
                                if let Some(n) = ctx.store.node_get(&e.src)?.filter(is_chat_msg) {
                                    edge_matched_node_ids.insert(n.id.clone());
                                    by_id.insert(n.id.clone(), n);
                                }
                            }
                        }
                    }
                    let mut tags = vec![NODE_KIND_MESSAGE.to_string()];
                    if let Some(ref ch) = channel {
                        if ch != MAIN_CHANNEL {
                            tags.push(format!("{CHANNEL_TAG_PREFIX}{ch}"));
                        }
                    }
                    for n in ctx.store.node_query(NodeQuery {
                        tags,
                        limit: Some(MAX_THREAD_SCAN_NODES),
                        ..Default::default()
                    })? {
                        if is_chat_msg(&n)
                            && n.body.get("node_id").and_then(Value::as_str) == Some(nid.as_str())
                        {
                            by_id.insert(n.id.clone(), n);
                        }
                    }
                } else {
                    let mut tags = vec![NODE_KIND_MESSAGE.to_string()];
                    if let Some(ref ch) = channel {
                        if ch != MAIN_CHANNEL {
                            tags.push(format!("{CHANNEL_TAG_PREFIX}{ch}"));
                        }
                    }
                    for n in ctx.store.node_query(NodeQuery {
                        tags,
                        limit: Some(MAX_THREAD_SCAN_NODES),
                        ..Default::default()
                    })? {
                        if is_chat_msg(&n) {
                            by_id.insert(n.id.clone(), n);
                        }
                    }
                }
                let mut msgs: Vec<Node> = by_id
                    .into_values()
                    .filter(|n| {
                        node_id.as_deref().is_none_or(|nid| {
                            edge_matched_node_ids.contains(&n.id)
                                || n.body.get("node_id").and_then(Value::as_str) == Some(nid)
                        }) && channel.as_deref().is_none_or(|ch| {
                            node_channel(n).as_deref().unwrap_or(MAIN_CHANNEL) == ch
                        })
                    })
                    .collect();
                msgs.sort_by_key(msg_sort_key);
                msgs.truncate(limit);
                Ok(json!({ "count": msgs.len(), "messages": msgs }))
            },
        )
        .expect("store_conversation"),
        McpToolSpec::new(
            "set_waiting_on",
            "swarm",
            "Add, remove, set, or clear canonical wait targets on a Store node with CAS and paired wait events.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["node_id"],
                "properties": {
                    "node_id": { "type": "string", "minLength": 1 },
                    "add": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "remove": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "set": { "type": ["array", "null"], "items": { "type": "string", "minLength": 1 } },
                    "clear": { "type": ["boolean", "null"] },
                    "attention_reason": { "type": ["string", "null"], "enum": ["decision", "review", "triage", "stalled", null] },
                    "reason": { "type": ["string", "null"], "maxLength": 256 },
                    "expected_version": { "type": ["integer", "null"], "minimum": 1 }
                }
            }),
            |ctx, args| async move {
                let node_id = clean_node_id("node_id", req_arg_str(&args, "node_id")?)?;
                let handler = ctx
                    .waiting_handler
                    .as_ref()
                    .ok_or_else(|| "set_waiting_on unavailable on standalone bridge".to_string())?;
                let node = {
                    let st = Arc::clone(&ctx.store);
                    let nid = node_id.clone();
                    crate::run_store_blocking(move || {
                        st.node_get(&nid)?
                            .filter(|n| !n.deleted)
                            .ok_or_else(|| format!("node '{nid}' not found"))
                    })
                    .await?
                };
                check_not_reserved_node(&[], Some(&node))?;
                let mut req = Map::new();
                req.insert("node_id".into(), json!(node_id));
                for key in ["add", "remove", "set"] {
                    if matches!(args.get(key), Some(Value::Array(_))) {
                        req.insert(key.into(), json!(raw_str_vec(args.get(key))));
                    }
                }
                if let Some(clear) = args.get("clear").and_then(Value::as_bool) {
                    req.insert("clear".into(), json!(clear));
                }
                if let Some(attn) = opt_non_empty_str(args.get("attention_reason")) {
                    req.insert("attention_reason".into(), json!(attn));
                }
                if let Some(reason) = opt_non_empty_str(args.get("reason")) {
                    req.insert("reason".into(), json!(reason));
                }
                if let Some(exp) = args.get("expected_version").and_then(Value::as_u64) {
                    req.insert("expected_version".into(), json!(exp));
                }
                handler
                    .set_waiting_on(&ctx.store, &ctx.caller, Value::Object(req))
                    .await
            },
        )
        .expect("set_waiting_on"),
        McpToolSpec::new_blocking(
            "swarm_status",
            "swarm",
            "Inspect peer agent sessions and remaining cross-runtime spawn depth.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| {
                let sessions: Vec<Value> = ctx
                    .store
                    .node_query(NodeQuery {
                        tags: vec![NODE_KIND_AGENT_SESSION.into()],
                        limit: Some(clamp_limit(args.get("limit"))),
                        ..Default::default()
                    })?
                    .into_iter()
                    .map(|n| {
                        json!({
                            "session_id": n.id,
                            "agent_id": n.body.get("agent_id"),
                            "runtime_id": n.body.get("runtime_id"),
                            "status": n.body.get("status"),
                            "spawn_depth": n.body.get("spawn_depth"),
                        })
                    })
                    .collect();
                Ok(json!({
                    "caller_session_id": ctx.session_id,
                    "spawn_depth": ctx.spawn_depth,
                    "max_spawn_depth": ctx.max_spawn_depth,
                    "remaining_spawn_depth": ctx.max_spawn_depth.saturating_sub(ctx.spawn_depth),
                    "sessions": sessions,
                }))
            },
        )
        .expect("swarm_status"),
        McpToolSpec::new(
            "swarm_spawn_session",
            "swarm",
            "Spawn a bounded child peer-agent session (decrements remaining max_spawn_depth).",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["agent_id"],
                "properties": {
                    "agent_id": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "cwd": { "type": ["string", "null"] },
                    "task_id": { "type": ["string", "null"] },
                    "thread_id": { "type": ["string", "null"] }
                }
            }),
            |ctx, args| async move {
                let next_depth = ctx.spawn_depth.saturating_add(1);
                if next_depth > ctx.max_spawn_depth {
                    return Err(format!(
                        "spawn_depth {next_depth} exceeds max_spawn_depth {}",
                        ctx.max_spawn_depth
                    ));
                }
                let spawn = ctx
                    .swarm_spawn
                    .ok_or_else(|| "swarm_spawn_session unavailable on standalone bridge".to_string())?;
                spawn(SwarmSpawnRequest {
                    parent_session_id: ctx.session_id,
                    parent_spawn_depth: ctx.spawn_depth,
                    agent_id: req_arg_str(&args, "agent_id")?.into(),
                    cwd: opt_non_empty_str(args.get("cwd")).unwrap_or(ctx.cwd),
                    task_id: opt_non_empty_str(args.get("task_id")),
                    thread_id: opt_non_empty_str(args.get("thread_id")),
                })
                .await
            },
        )
        .expect("swarm_spawn_session"),
    ]
}

