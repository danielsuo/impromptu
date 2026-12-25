//! Built-in opt-in Impromptu host capability MCP tool catalog.

use super::*;

// ---------------------------------------------------------------------------
// Built-in opt-in Impromptu host capability tools (0 fs/shell duplication)
// ---------------------------------------------------------------------------

fn clamp_limit(raw: Option<&Value>) -> usize {
    raw.and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .map(|n| n.clamp(1, MAX_LIST_LIMIT))
        .unwrap_or(DEFAULT_LIST_LIMIT)
}

fn req_arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("'{key}' must be a non-empty string"))
}

fn opt_str_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Into::into)
        .collect()
}

fn check_not_reserved_node(tags: &[String], existing: Option<&Node>) -> Result<(), String> {
    for reserved in RESERVED_SYSTEM_NODE_KINDS {
        if tags.iter().any(|t| t.trim().eq_ignore_ascii_case(reserved))
            || existing.is_some_and(|n| n.has_tag(reserved))
        {
            return Err(format!(
                "permission denied: reserved system node kind '{reserved}' cannot be mutated via generic store tool"
            ));
        }
    }
    Ok(())
}

fn validate_mcp_edge_kind(kind: Option<&str>) -> Result<Option<String>, String> {
    let Some(k) = kind.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if is_banned_edge_alias(k) {
        return Err(format!(
            "edge kind '{k}' is a deprecated alias; use canonical edge kind"
        ));
    }
    Ok(Some(k.into()))
}

pub(super) fn builtin_tool_specs() -> Vec<McpToolSpec> {
    let mut out = Vec::new();
    out.extend(cron_tool_specs());
    out.extend(store_tool_specs());
    out.extend(knowledge_tool_specs());
    out.extend(task_tool_specs());
    out.extend(diff_tool_specs());
    out.extend(workspace_tool_specs());
    out.extend(swarm_tool_specs());
    out
}

fn cron_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new(
            "cron_trigger_upsert",
            "cron",
            "Create or update a durable Store-backed cron trigger that wakes and resumes this session.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "tenant_id": { "type": ["string", "null"], "maxLength": 64 },
                    "source_kind": {
                        "type": ["string", "null"],
                        "enum": ["schedule", "webhook", "queue", "websocket", "mail", "cdc", "signal", null]
                    },
                    "source_config": { "type": "object" },
                    "status": { "type": ["string", "null"], "enum": ["active", "paused", null] },
                    "every_secs": { "type": "integer", "minimum": 0 },
                    "cron": { "type": ["string", "null"] },
                    "prompt": { "type": ["string", "null"] },
                    "max_ticks": { "type": ["integer", "null"], "minimum": 1 },
                    "signal_only": { "type": "boolean" },
                    "expected_version": { "type": ["integer", "null"], "minimum": 0 }
                }
            }),
            |ctx, args| async move {
                let name = validate_cron_name(req_arg_str(&args, "name")?)?;
                let tenant_id = normalize_cron_tenant(args.get("tenant_id").and_then(Value::as_str))?;
                let every_secs = args.get("every_secs").and_then(Value::as_u64).unwrap_or(0);
                let cron = opt_non_empty_str(args.get("cron"));
                let signal_only = args
                    .get("signal_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let source_kind = opt_non_empty_str(args.get("source_kind")).unwrap_or_else(|| {
                    if signal_only { "signal" } else { "schedule" }.into()
                });
                let passive = !matches!(source_kind.as_str(), "schedule" | "signal");
                if signal_only && (every_secs > 0 || cron.is_some()) {
                    return Err("signal_only=true conflicts with every_secs or cron".into());
                }
                if cron.is_some() && every_secs > 0 {
                    return Err("cannot set both cron and every_secs > 0".into());
                }
                if let Some(expr) = cron.as_deref() {
                    parse_cron_expr(expr)?;
                } else if every_secs == 0 && !signal_only && !passive {
                    return Err(
                        "cron_trigger_upsert requires every_secs > 0, cron, signal_only=true, or a passive source_kind"
                            .into(),
                    );
                }
                let prompt = opt_non_empty_str(args.get("prompt"));
                if prompt.is_none() && !signal_only && !passive {
                    return Err("cron_trigger_upsert requires a non-empty 'prompt'".into());
                }
                let status = match opt_non_empty_str(args.get("status")) {
                    Some(s) => CronTriggerStatus::parse(&s)?,
                    None => CronTriggerStatus::Active,
                };
                let max_ticks = args.get("max_ticks").and_then(Value::as_u64);
                if max_ticks == Some(0) {
                    return Err("max_ticks must be >= 1".into());
                }
                let mut source_config: BTreeMap<String, Value> = args
                    .get("source_config")
                    .and_then(Value::as_object)
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default();
                source_config.insert("session_id".into(), Value::String(ctx.session_id.clone()));

                let id = cron_trigger_node_id(&tenant_id, &name);
                let existing = ctx.store.node_get(&id)?.filter(|n| !n.deleted);
                let (prev_ver, owner, fire_count, last_fired_at_ms) = match &existing {
                    Some(n) => {
                        let prev = CronTriggerRecord::from_node(n)?;
                        ensure_trigger_access(&ctx, n, &prev)?;
                        (n.version, n.owner.clone(), prev.fire_count, prev.last_fired_at_ms)
                    }
                    None => {
                        let raw_ver = ctx.store.node_get(&id)?.map_or(0, |n| n.version);
                        (raw_ver, ctx.caller.principal.clone(), 0, None)
                    }
                };
                if let Some(exp) = args.get("expected_version").and_then(Value::as_u64) {
                    if exp != prev_ver {
                        return Err(format!(
                            "version mismatch on '{id}': expected {exp}, actual {prev_ver}"
                        ));
                    }
                }
                let now = epoch_now_ms();
                let next_fire_at_ms =
                    compute_next_fire_ms(status, every_secs, cron.as_deref(), signal_only, now);
                let rec = CronTriggerRecord {
                    id,
                    tenant_id,
                    name,
                    source_kind,
                    status,
                    every_secs,
                    cron,
                    prompt,
                    max_ticks,
                    signal_only,
                    source_config,
                    target_session_id: Some(ctx.session_id.clone()),
                    target_agent_id: Some(ctx.agent_id.clone()),
                    target_runtime_id: Some(ctx.runtime_id.clone()),
                    fire_count,
                    last_fired_at_ms,
                    next_fire_at_ms,
                    last_wake_error: None,
                    version: prev_ver,
                    updated_at_ms: now,
                };
                let saved = persist_cron_trigger(
                    &ctx.store,
                    &ctx.caller,
                    &rec,
                    &owner,
                    prev_ver,
                    existing.is_none(),
                )
                .map_err(|e| format!("persist cron_trigger: {e}"))?;
                serde_json::to_value(saved).map_err(|e| e.to_string())
            },
        )
        .expect("cron_trigger_upsert"),
        McpToolSpec::new(
            "cron_trigger_get",
            "cron",
            "Fetch a durable Store-backed cron trigger by id or (tenant_id, name).",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "id": { "type": ["string", "null"] },
                    "tenant_id": { "type": ["string", "null"] },
                    "name": { "type": ["string", "null"] }
                }
            }),
            |ctx, args| async move {
                let (id, _, _) = resolve_cron_trigger_id(
                    args.get("id").and_then(Value::as_str),
                    args.get("tenant_id").and_then(Value::as_str),
                    args.get("name").and_then(Value::as_str),
                )?;
                let trigger = load_cron_trigger(&ctx.store, &id)?;
                Ok(json!({ "found": trigger.is_some(), "trigger": trigger }))
            },
        )
        .expect("cron_trigger_get"),
        McpToolSpec::new(
            "cron_trigger_list",
            "cron",
            "List durable Store-backed cron triggers, optionally filtered by tenant_id, status, or current session.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "tenant_id": { "type": ["string", "null"] },
                    "status": { "type": ["string", "null"], "enum": ["active", "paused", null] },
                    "session_only": { "type": "boolean" }
                }
            }),
            |ctx, args| async move {
                let status = match opt_non_empty_str(args.get("status")) {
                    Some(s) => Some(CronTriggerStatus::parse(&s)?),
                    None => None,
                };
                let sid = args
                    .get("session_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    .then_some(ctx.session_id.as_str());
                let triggers = list_cron_triggers(
                    &ctx.store,
                    args.get("tenant_id").and_then(Value::as_str),
                    status,
                    sid,
                )?;
                Ok(json!({ "count": triggers.len(), "triggers": triggers }))
            },
        )
        .expect("cron_trigger_list"),
        cron_status_tool(
            "cron_trigger_pause",
            "Pause an active Store-backed cron trigger without deleting it.",
            CronTriggerStatus::Paused,
        ),
        cron_status_tool(
            "cron_trigger_resume",
            "Resume a paused Store-backed cron trigger.",
            CronTriggerStatus::Active,
        ),
        McpToolSpec::new(
            "cron_trigger_delete",
            "cron",
            "Permanently delete a Store-backed cron trigger (OneWay door).",
            DoorClass::OneWay,
            cron_key_schema(),
            |ctx, args| async move {
                let (id, tenant_id, name) = resolve_cron_trigger_id(
                    args.get("id").and_then(Value::as_str),
                    args.get("tenant_id").and_then(Value::as_str),
                    args.get("name").and_then(Value::as_str),
                )?;
                let Some(node) = ctx.store.node_get(&id)?.filter(|n| !n.deleted) else {
                    return Ok(json!({
                        "deleted": false,
                        "id": id,
                        "tenant_id": tenant_id,
                        "name": name,
                    }));
                };
                let rec = CronTriggerRecord::from_node(&node)?;
                ensure_trigger_access(&ctx, &node, &rec)?;
                let exp = args.get("expected_version").and_then(Value::as_u64);
                let deleted = ctx
                    .store
                    .node_delete(&ctx.caller, &id, exp)
                    .map_err(|e| format!("delete cron_trigger '{id}': {e}"))?;
                Ok(json!({
                    "deleted": deleted,
                    "id": id,
                    "tenant_id": tenant_id,
                    "name": name,
                }))
            },
        )
        .expect("cron_trigger_delete"),
    ]
}

fn cron_key_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "id": { "type": ["string", "null"] },
            "tenant_id": { "type": ["string", "null"] },
            "name": { "type": ["string", "null"] },
            "expected_version": { "type": ["integer", "null"], "minimum": 0 }
        }
    })
}

fn cron_status_tool(name: &str, desc: &str, target: CronTriggerStatus) -> McpToolSpec {
    McpToolSpec::new(
        name,
        "cron",
        desc,
        DoorClass::TwoWay,
        cron_key_schema(),
        move |ctx, args| async move {
            let (id, _, _) = resolve_cron_trigger_id(
                args.get("id").and_then(Value::as_str),
                args.get("tenant_id").and_then(Value::as_str),
                args.get("name").and_then(Value::as_str),
            )?;
            let node = ctx
                .store
                .node_get(&id)?
                .filter(|n| !n.deleted)
                .ok_or_else(|| format!("unknown cron trigger '{id}'"))?;
            let mut rec = CronTriggerRecord::from_node(&node)?;
            ensure_trigger_access(&ctx, &node, &rec)?;
            if let Some(exp) = args.get("expected_version").and_then(Value::as_u64) {
                if exp != node.version {
                    return Err(format!(
                        "version mismatch on '{id}': expected {exp}, actual {}",
                        node.version
                    ));
                }
            }
            if target == CronTriggerStatus::Active
                && rec.max_ticks.is_some_and(|m| rec.fire_count >= m)
            {
                return Err(format!(
                    "cron trigger '{id}' already exhausted max_ticks ({})",
                    rec.fire_count
                ));
            }
            let now = epoch_now_ms();
            rec.status = target;
            rec.next_fire_at_ms = compute_next_fire_ms(
                target,
                rec.every_secs,
                rec.cron.as_deref(),
                rec.signal_only,
                now,
            );
            let saved = persist_cron_trigger(
                &ctx.store,
                &ctx.caller,
                &rec,
                &node.owner,
                node.version,
                false,
            )
            .map_err(|e| format!("update cron_trigger '{id}': {e}"))?;
            serde_json::to_value(saved).map_err(|e| e.to_string())
        },
    )
    .expect("cron status tool")
}

fn store_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new(
            "node_get",
            "store",
            "Read a single Store node by id.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": { "id": { "type": "string", "minLength": 1 } }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "id")?;
                let node = ctx.store.node_get(id)?.filter(|n| !n.deleted);
                Ok(json!({ "found": node.is_some(), "node": node }))
            },
        )
        .expect("node_get"),
        McpToolSpec::new(
            "node_put",
            "store",
            "Create or update a Store node with optional tags and CAS expected_version.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["body"],
                "properties": {
                    "id": { "type": ["string", "null"] },
                    "tags": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                    "body": { "type": "object" },
                    "expected_version": { "type": ["integer", "null"], "minimum": 0 }
                }
            }),
            |ctx, args| async move {
                let id = opt_non_empty_str(args.get("id"));
                let tags = opt_str_vec(args.get("tags"));
                let existing = match id.as_deref() {
                    Some(i) => ctx.store.node_get(i)?,
                    None => None,
                };
                check_not_reserved_node(&tags, existing.as_ref())?;
                let body = args.get("body").cloned().unwrap_or_else(|| json!({}));
                let expected_version = args.get("expected_version").and_then(Value::as_u64);
                let node = ctx
                    .store
                    .node_put(
                        &ctx.caller,
                        NodePutReq {
                            id,
                                tags,
                            body,
                            expected_version,
                        },
                    )
                    .map_err(|e| format!("node_put: {e}"))?;
                Ok(json!({ "node": node }))
            },
        )
        .expect("node_put"),
        McpToolSpec::new(
            "node_query",
            "store",
            "Query Store nodes filtered by tags, any_tags, exclude_tags, owner, and bounded limit.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "owner": { "type": ["string", "null"] },
                    "tags": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                    "any_tags": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                    "exclude_tags": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let nodes = ctx.store.node_query(NodeQuery {
                    owner: opt_non_empty_str(args.get("owner")),
                    tags: opt_str_vec(args.get("tags")),
                    any_tags: opt_str_vec(args.get("any_tags")),
                    exclude_tags: opt_str_vec(args.get("exclude_tags")),
                    limit: Some(clamp_limit(args.get("limit"))),
                })?;
                Ok(json!({ "count": nodes.len(), "nodes": nodes }))
            },
        )
        .expect("node_query"),
        McpToolSpec::new(
            "store_search",
            "store",
            "Case-insensitive literal substring search across Store node ids, tags, and bodies.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "tags": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let needle = req_arg_str(&args, "query")?.to_ascii_lowercase();
                let limit = clamp_limit(args.get("limit"));
                let candidates = ctx.store.node_query(NodeQuery {
                    tags: opt_str_vec(args.get("tags")),
                    limit: Some(MAX_LIST_LIMIT * 5),
                    ..Default::default()
                })?;
                let mut matches = Vec::new();
                for node in candidates {
                    let safe_body = impromptu_core::redact::redact_json(&node.body).to_string();
                    let hit = node.id.to_ascii_lowercase().contains(&needle)
                        || node.tags.iter().any(|t| t.to_ascii_lowercase().contains(&needle))
                        || safe_body.to_ascii_lowercase().contains(&needle);
                    if hit {
                        matches.push(node);
                        if matches.len() >= limit {
                            break;
                        }
                    }
                }
                Ok(json!({ "count": matches.len(), "nodes": matches }))
            },
        )
        .expect("store_search"),
        McpToolSpec::new(
            "node_delete",
            "store",
            "Delete a Store node by id (OneWay door, requires Inbox approval).",
            DoorClass::OneWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "minLength": 1 },
                    "expected_version": { "type": ["integer", "null"], "minimum": 0 }
                }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "id")?;
                let existing = ctx.store.node_get(id)?;
                check_not_reserved_node(&[], existing.as_ref())?;
                let exp = args.get("expected_version").and_then(Value::as_u64);
                let deleted = ctx
                    .store
                    .node_delete(&ctx.caller, id, exp)
                    .map_err(|e| format!("node_delete '{id}': {e}"))?;
                Ok(json!({ "deleted": deleted, "id": id }))
            },
        )
        .expect("node_delete"),
        McpToolSpec::new(
            "edge_put",
            "store",
            "Create a typed Store edge between a source node and target handle.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["src", "dst", "kind"],
                "properties": {
                    "src": { "type": "string", "minLength": 1 },
                    "dst": { "type": "string", "minLength": 1 },
                    "kind": { "type": "string", "minLength": 1 }
                }
            }),
            |ctx, args| async move {
                let src = req_arg_str(&args, "src")?;
                check_not_reserved_node(&[], ctx.store.node_get(src)?.as_ref())?;
                let dst = Handle::parse(req_arg_str(&args, "dst")?)?;
                let kind = validate_mcp_edge_kind(Some(req_arg_str(&args, "kind")?))?
                    .ok_or_else(|| "edge_put requires a non-empty canonical 'kind'".to_string())?;
                let edge = ctx.store.edge_put_kind(&ctx.caller, src, &dst, &kind)?;
                Ok(json!({ "edge": edge }))
            },
        )
        .expect("edge_put"),
        McpToolSpec::new(
            "edge_list",
            "store",
            "List Store edges filtered by optional src, dst, and kind.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "src": { "type": ["string", "null"] },
                    "dst": { "type": ["string", "null"] },
                    "kind": { "type": ["string", "null"] }
                }
            }),
            |ctx, args| async move {
                let edges = ctx.store.edge_list_by_kind(
                    opt_non_empty_str(args.get("src")).as_deref(),
                    opt_non_empty_str(args.get("dst")).as_deref(),
                    opt_non_empty_str(args.get("kind")).as_deref(),
                )?;
                Ok(json!({ "count": edges.len(), "edges": edges }))
            },
        )
        .expect("edge_list"),
        McpToolSpec::new(
            "edge_delete",
            "store",
            "Delete a Store edge (OneWay door, requires Inbox approval).",
            DoorClass::OneWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["src", "dst", "kind"],
                "properties": {
                    "src": { "type": "string", "minLength": 1 },
                    "dst": { "type": "string", "minLength": 1 },
                    "kind": { "type": "string", "minLength": 1 }
                }
            }),
            |ctx, args| async move {
                let src = req_arg_str(&args, "src")?;
                check_not_reserved_node(&[], ctx.store.node_get(src)?.as_ref())?;
                let dst = Handle::parse(req_arg_str(&args, "dst")?)?;
                let kind = validate_mcp_edge_kind(Some(req_arg_str(&args, "kind")?))?
                    .ok_or_else(|| {
                        "edge_delete requires a non-empty canonical 'kind'".to_string()
                    })?;
                let deleted = ctx.store.edge_delete_kind(&ctx.caller, src, &dst, &kind)?;
                Ok(json!({
                    "deleted": deleted,
                    "src": src,
                    "dst": dst.as_str(),
                    "kind": kind,
                }))
            },
        )
        .expect("edge_delete"),
        McpToolSpec::new(
            "tags_list",
            "store",
            "List active Store tags with counts, optionally filtered by prefix.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "prefix": { "type": ["string", "null"] },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let prefix = opt_non_empty_str(args.get("prefix"));
                let limit = clamp_limit(args.get("limit"));
                let mut counts: BTreeMap<String, usize> = BTreeMap::new();
                for n in ctx.store.node_query(NodeQuery::default())? {
                    for t in n.tags {
                        if prefix.as_deref().is_none_or(|p| t.starts_with(p)) {
                            *counts.entry(t).or_default() += 1;
                        }
                    }
                }
                let tags: Vec<Value> = counts
                    .into_iter()
                    .take(limit)
                    .map(|(tag, count)| json!({ "tag": tag, "count": count }))
                    .collect();
                Ok(json!({ "count": tags.len(), "tags": tags }))
            },
        )
        .expect("tags_list"),
        McpToolSpec::new(
            "events_since",
            "store",
            "Read monotonic Store events strictly after since_seq.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "since_seq": { "type": "integer", "minimum": 0 },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let since = args.get("since_seq").and_then(Value::as_u64).unwrap_or(0);
                let events = ctx
                    .store
                    .events_since(since, Some(clamp_limit(args.get("limit"))))?;
                Ok(json!({ "count": events.len(), "events": events }))
            },
        )
        .expect("events_since"),
    ]
}

fn knowledge_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new(
            "knowledge_create",
            "knowledge",
            "Publish a versioned knowledge item in Store.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["title", "body"],
                "properties": {
                    "title": { "type": "string", "minLength": 1, "maxLength": 512 },
                    "summary": { "type": ["string", "null"], "maxLength": 1024 },
                    "body": { "type": "string" },
                    "kind": { "type": ["string", "null"] },
                    "tags": { "type": "array", "items": { "type": "string", "minLength": 1 } }
                }
            }),
            |ctx, args| async move {
                let title = req_arg_str(&args, "title")?;
                let body_text = args.get("body").and_then(Value::as_str).unwrap_or("");
                let kind = opt_non_empty_str(args.get("kind")).unwrap_or_else(|| "note".into());
                let user_tags = opt_str_vec(args.get("tags"));
                check_not_reserved_node(&user_tags, None)?;
                let id = format!("kn-{}", &generate_store_uid()?[..12]);
                let mut tags = vec![NODE_KIND_KNOWLEDGE.into(), format!("kb:{kind}")];
                tags.extend(user_tags);
                let node = ctx.store.node_put(
                    &ctx.caller,
                    NodePutReq {
                        id: Some(id),
                        tags,
                        body: json!({
                            "title": title,
                            "summary": opt_non_empty_str(args.get("summary")).unwrap_or_default(),
                            "body": body_text,
                            "kind": kind,
                            "author": ctx.caller.principal,
                            "created_at_ms": epoch_now_ms(),
                        }),
                        expected_version: Some(0),
                    },
                )?;
                Ok(json!({ "item": node }))
            },
        )
        .expect("knowledge_create"),
        McpToolSpec::new(
            "knowledge_update",
            "knowledge",
            "Update an existing Store knowledge item.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": {
                    "id": { "type": "string", "minLength": 1 },
                    "title": { "type": ["string", "null"] },
                    "summary": { "type": ["string", "null"] },
                    "body": { "type": ["string", "null"] },
                    "expected_version": { "type": ["integer", "null"], "minimum": 0 }
                }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "id")?;
                let cur = ctx
                    .store
                    .node_get(id)?
                    .filter(|n| !n.deleted && n.has_tag(NODE_KIND_KNOWLEDGE))
                    .ok_or_else(|| format!("unknown knowledge item '{id}'"))?;
                let mut body = cur.body.clone();
                if let Some(obj) = body.as_object_mut() {
                    for k in ["title", "summary", "body"] {
                        if let Some(v) = opt_non_empty_str(args.get(k)) {
                            obj.insert(k.into(), Value::String(v));
                        }
                    }
                    obj.insert("updated_at_ms".into(), json!(epoch_now_ms()));
                }
                let exp = args
                    .get("expected_version")
                    .and_then(Value::as_u64)
                    .unwrap_or(cur.version);
                let node = ctx.store.node_put(
                    &ctx.caller,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: cur.tags,
                        body,
                        expected_version: Some(exp),
                    },
                )?;
                Ok(json!({ "item": node }))
            },
        )
        .expect("knowledge_update"),
        McpToolSpec::new(
            "knowledge_read",
            "knowledge",
            "Read a Store knowledge item by id.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": { "id": { "type": "string", "minLength": 1 } }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "id")?;
                let item = ctx
                    .store
                    .node_get(id)?
                    .filter(|n| !n.deleted && n.has_tag(NODE_KIND_KNOWLEDGE));
                Ok(json!({ "found": item.is_some(), "item": item }))
            },
        )
        .expect("knowledge_read"),
        McpToolSpec::new(
            "knowledge_search",
            "knowledge",
            "Search Store knowledge items by case-insensitive substring.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["query"],
                "properties": {
                    "query": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let q = req_arg_str(&args, "query")?.to_ascii_lowercase();
                let limit = clamp_limit(args.get("limit"));
                let items: Vec<Node> = ctx
                    .store
                    .node_query(NodeQuery {
                        tags: vec![NODE_KIND_KNOWLEDGE.into()],
                        limit: Some(MAX_LIST_LIMIT * 2),
                        ..Default::default()
                    })?
                    .into_iter()
                    .filter(|n| {
                        impromptu_core::redact::redact_json(&n.body)
                            .to_string()
                            .to_ascii_lowercase()
                            .contains(&q)
                    })
                    .take(limit)
                    .collect();
                Ok(json!({ "count": items.len(), "items": items }))
            },
        )
        .expect("knowledge_search"),
    ]
}

fn task_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new(
            "task_create",
            "tasks",
            "Create a Store task node linked with canonical status/priority tags.",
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
                    "tags": { "type": "array", "items": { "type": "string", "minLength": 1 } }
                }
            }),
            |ctx, args| async move {
                let title = req_arg_str(&args, "title")?;
                let status =
                    opt_non_empty_str(args.get("status")).unwrap_or_else(|| "todo".into());
                if !ALLOWED_TASK_STATUSES.contains(&status.as_str()) {
                    return Err(format!("invalid task status '{status}'"));
                }
                let priority = args.get("priority").and_then(Value::as_i64).unwrap_or(2);
                let owner_actor = opt_non_empty_str(args.get("owner"))
                    .map(|raw| parse_actor_handle(&raw))
                    .transpose()?;
                let id = format!("task-{}", &generate_store_uid()?[..12]);
                let mut tags = vec![
                    NODE_KIND_TASK.into(),
                    format!("status:{status}"),
                    format!("priority:{priority}"),
                ];
                let user_tags = opt_str_vec(args.get("tags"));
                check_not_reserved_node(&user_tags, None)?;
                tags.extend(
                    user_tags
                        .into_iter()
                        .filter(|t| !t.starts_with("status:") && !t.starts_with("priority:")),
                );
                let body = json!({
                    "title": title,
                    "description": opt_non_empty_str(args.get("description")).unwrap_or_default(),
                    "status": status,
                    "priority": priority,
                    "owner": owner_actor.as_ref().map(Handle::as_str).unwrap_or_default(),
                });
                let mut ops = vec![CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags,
                    owner: ctx.caller.principal.clone(),
                    body,
                }];
                if let Some(actor) = owner_actor {
                    ops.push(CommitOp::PutEdge {
                        actor: ctx.caller.principal.clone(),
                        src: id.clone(),
                        dst: actor,
                        kind: Some(EDGE_ASSIGNED_TO.into()),
                    });
                }
                ctx.store
                    .commit_as(
                        &ctx.caller,
                        &[Precondition::NodeVersion {
                            id: id.clone(),
                            expected: 0,
                        }],
                        &ops,
                    )
                    .map_err(|e| format!("task_create: {e}"))?;
                let task = ctx.store.node_get(&id)?;
                Ok(json!({ "task_id": id, "task": task }))
            },
        )
        .expect("task_create"),
        McpToolSpec::new(
            "task_update",
            "tasks",
            "Update an existing Store task node's status, priority, title, description, or active_form.",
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
                    "expected_version": { "type": ["integer", "null"], "minimum": 0 }
                }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "task_id")?;
                let cur = ctx
                    .store
                    .node_get(id)?
                    .filter(|n| !n.deleted && n.has_tag(NODE_KIND_TASK))
                    .ok_or_else(|| format!("unknown task '{id}'"))?;
                let mut tags = cur.tags.clone();
                let mut body = cur.body.clone();
                let obj = body
                    .as_object_mut()
                    .ok_or_else(|| format!("task '{id}' body is not an object"))?;
                if let Some(status) = opt_non_empty_str(args.get("status")) {
                    if !ALLOWED_TASK_STATUSES.contains(&status.as_str()) {
                        return Err(format!("invalid task status '{status}'"));
                    }
                    tags.retain(|t| !t.starts_with("status:"));
                    tags.push(format!("status:{status}"));
                    obj.insert("status".into(), Value::String(status));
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
                let exp = args
                    .get("expected_version")
                    .and_then(Value::as_u64)
                    .unwrap_or(cur.version);
                let updated = ctx.store.node_put(
                    &ctx.caller,
                    NodePutReq {
                        id: Some(id.into()),
                        tags,
                        body,
                        expected_version: Some(exp),
                    },
                )?;
                Ok(json!({ "task": updated }))
            },
        )
        .expect("task_update"),
        McpToolSpec::new(
            "task_get",
            "tasks",
            "Fetch a single Store task node by task_id.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["task_id"],
                "properties": { "task_id": { "type": "string", "minLength": 1 } }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "task_id")?;
                let task = ctx
                    .store
                    .node_get(id)?
                    .filter(|n| !n.deleted && n.has_tag(NODE_KIND_TASK));
                Ok(json!({ "found": task.is_some(), "task": task }))
            },
        )
        .expect("task_get"),
        McpToolSpec::new(
            "task_list",
            "tasks",
            "List Store task nodes filtered by optional status and limit.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "status": { "type": ["string", "null"] },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let mut tags = vec![NODE_KIND_TASK.to_string()];
                if let Some(status) = opt_non_empty_str(args.get("status")) {
                    tags.push(format!("status:{status}"));
                }
                let tasks = ctx.store.node_query(NodeQuery {
                    tags,
                    limit: Some(clamp_limit(args.get("limit"))),
                    ..Default::default()
                })?;
                Ok(json!({ "count": tasks.len(), "tasks": tasks }))
            },
        )
        .expect("task_list"),
    ]
}

fn diff_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new(
            "diff_list",
            "diff",
            "List Store diff snapshots, optionally filtered by change_key or session_only.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "change_key": { "type": ["string", "null"] },
                    "session_only": { "type": "boolean" },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let mut tags = vec![NODE_KIND_DIFF_SNAPSHOT.to_string()];
                if let Some(ck) = opt_non_empty_str(args.get("change_key")) {
                    tags.push(format!("change:{ck}"));
                }
                if args
                    .get("session_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    tags.push(format!("agent_session:{}", ctx.session_id));
                }
                let diffs = ctx.store.node_query(NodeQuery {
                    tags,
                    limit: Some(clamp_limit(args.get("limit"))),
                    ..Default::default()
                })?;
                Ok(json!({ "count": diffs.len(), "snapshots": diffs }))
            },
        )
        .expect("diff_list"),
        McpToolSpec::new(
            "diff_snapshot",
            "diff",
            "Fetch a Store diff snapshot by id.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": { "id": { "type": "string", "minLength": 1 } }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "id")?;
                let snap = ctx
                    .store
                    .node_get(id)?
                    .filter(|n| !n.deleted && n.has_tag(NODE_KIND_DIFF_SNAPSHOT));
                Ok(json!({ "found": snap.is_some(), "snapshot": snap }))
            },
        )
        .expect("diff_snapshot"),
        McpToolSpec::new(
            "diff_ingest_snapshot",
            "diff",
            "Record a structured diff snapshot in Store linked to the active session.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["unified_diff"],
                "properties": {
                    "change_key": { "type": ["string", "null"] },
                    "title": { "type": ["string", "null"] },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "unified_diff": { "type": "string" },
                    "task_id": { "type": ["string", "null"] }
                }
            }),
            |ctx, args| async move {
                let unified_diff = args
                    .get("unified_diff")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let id = format!("diff-{}", &generate_store_uid()?[..12]);
                let mut tags = vec![
                    NODE_KIND_DIFF_SNAPSHOT.into(),
                    format!("agent_session:{}", ctx.session_id),
                ];
                if let Some(ck) = opt_non_empty_str(args.get("change_key")) {
                    tags.push(format!("change:{ck}"));
                }
                let mut ops = vec![
                    CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags,
                        owner: ctx.caller.principal.clone(),
                        body: json!({
                            "title": opt_non_empty_str(args.get("title")).unwrap_or_default(),
                            "change_key": opt_non_empty_str(args.get("change_key")),
                            "files": opt_str_vec(args.get("files")),
                            "unified_diff": unified_diff,
                            "session_id": ctx.session_id,
                            "created_at_ms": epoch_now_ms(),
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: ctx.caller.principal.clone(),
                        src: id.clone(),
                        dst: Handle::Node(ctx.session_id.clone()),
                        kind: Some(EDGE_RELATES_TO.into()),
                    },
                ];
                if let Some(tid) = opt_non_empty_str(args.get("task_id")) {
                    ops.push(CommitOp::PutEdge {
                        actor: ctx.caller.principal.clone(),
                        src: id.clone(),
                        dst: Handle::Node(tid),
                        kind: Some(EDGE_WORKING_ON.into()),
                    });
                }
                ctx.store
                    .commit_as(
                        &ctx.caller,
                        &[Precondition::NodeVersion {
                            id: id.clone(),
                            expected: 0,
                        }],
                        &ops,
                    )
                    .map_err(|e| format!("diff_ingest_snapshot: {e}"))?;
                let snap = ctx.store.node_get(&id)?;
                Ok(json!({ "id": id, "snapshot": snap }))
            },
        )
        .expect("diff_ingest_snapshot"),
        McpToolSpec::new(
            "diff_review",
            "diff",
            "List Store diff review records for a change_key or snapshot_id.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "change_key": { "type": ["string", "null"] },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let mut tags = vec![NODE_KIND_DIFF_REVIEW.to_string()];
                if let Some(ck) = opt_non_empty_str(args.get("change_key")) {
                    tags.push(format!("change:{ck}"));
                }
                let reviews = ctx.store.node_query(NodeQuery {
                    tags,
                    limit: Some(clamp_limit(args.get("limit"))),
                    ..Default::default()
                })?;
                Ok(json!({ "count": reviews.len(), "reviews": reviews }))
            },
        )
        .expect("diff_review"),
    ]
}

fn workspace_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new(
            "workspace_list",
            "workspace",
            "List tracked Impromptu workspaces in Store along with the current session binding.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let workspaces = ctx.store.node_query(NodeQuery {
                    tags: vec![NODE_KIND_WORKSPACE.into()],
                    limit: Some(clamp_limit(args.get("limit"))),
                    ..Default::default()
                })?;
                Ok(json!({
                    "session_cwd": ctx.cwd,
                    "session_isolation": ctx.isolation,
                    "count": workspaces.len(),
                    "workspaces": workspaces,
                }))
            },
        )
        .expect("workspace_list"),
        McpToolSpec::new(
            "workspace_create",
            "workspace",
            "Register a managed Store workspace lease linked to the active agent session.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["name"],
                "properties": {
                    "name": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "base_ref": { "type": ["string", "null"] },
                    "task_id": { "type": ["string", "null"] }
                }
            }),
            |ctx, args| async move {
                let name = validate_identifier_slug("workspace_name", req_arg_str(&args, "name")?)?;
                let id = format!("ws-{}", &generate_store_uid()?[..12]);
                let node = ctx.store.node_put(
                    &ctx.caller,
                    NodePutReq {
                        id: Some(id.clone()),
                        tags: vec![
                            NODE_KIND_WORKSPACE.into(),
                            "status:active".into(),
                            format!("agent_session:{}", ctx.session_id),
                        ],
                        body: json!({
                            "name": name,
                            "cwd": ctx.cwd,
                            "isolation": ctx.isolation,
                            "base_ref": opt_non_empty_str(args.get("base_ref")),
                            "task_id": opt_non_empty_str(args.get("task_id")),
                            "session_id": ctx.session_id,
                            "created_at_ms": epoch_now_ms(),
                        }),
                        expected_version: Some(0),
                    },
                )?;
                Ok(json!({ "id": id, "workspace": node }))
            },
        )
        .expect("workspace_create"),
        McpToolSpec::new(
            "workspace_diff",
            "workspace",
            "Inspect recorded diff snapshots and metadata for a tracked workspace.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": { "id": { "type": "string", "minLength": 1 } }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "id")?;
                let ws = ctx
                    .store
                    .node_get(id)?
                    .filter(|n| !n.deleted && n.has_tag(NODE_KIND_WORKSPACE))
                    .ok_or_else(|| format!("unknown workspace '{id}'"))?;
                let sid = ws
                    .body
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or(ctx.session_id.as_str());
                let snapshots = ctx.store.node_query(NodeQuery {
                    tags: vec![
                        NODE_KIND_DIFF_SNAPSHOT.into(),
                        format!("agent_session:{sid}"),
                    ],
                    limit: Some(DEFAULT_LIST_LIMIT),
                    ..Default::default()
                })?;
                Ok(json!({ "workspace": ws, "snapshots": snapshots }))
            },
        )
        .expect("workspace_diff"),
        McpToolSpec::new(
            "workspace_gc",
            "workspace",
            "Garbage-collect a tracked workspace record (OneWay door, requires Inbox approval).",
            DoorClass::OneWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": { "id": { "type": "string", "minLength": 1 } }
            }),
            |ctx, args| async move {
                let id = req_arg_str(&args, "id")?;
                let Some(ws) = ctx
                    .store
                    .node_get(id)?
                    .filter(|n| !n.deleted && n.has_tag(NODE_KIND_WORKSPACE))
                else {
                    return Ok(json!({ "deleted": false, "id": id }));
                };
                let same_owner = ws.owner == ctx.caller.principal
                    || ws.body.get("session_id").and_then(Value::as_str)
                        == Some(ctx.session_id.as_str());
                if !same_owner {
                    return Err(format!(
                        "permission denied: workspace '{id}' belongs to another session/principal"
                    ));
                }
                let deleted = ctx.store.node_delete(&ctx.caller, id, Some(ws.version))?;
                Ok(json!({ "deleted": deleted, "id": id }))
            },
        )
        .expect("workspace_gc"),
    ]
}

fn swarm_tool_specs() -> Vec<McpToolSpec> {
    vec![
        McpToolSpec::new(
            "store_reply",
            "swarm",
            "Post a Store message in a shared swarm thread or channel using canonical replies_to edges.",
            DoorClass::TwoWay,
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["text"],
                "properties": {
                    "text": { "type": "string", "minLength": 1 },
                    "thread_id": { "type": ["string", "null"] },
                    "channel": { "type": ["string", "null"] },
                    "to": { "type": "array", "items": { "type": "string", "minLength": 1 } }
                }
            }),
            |ctx, args| async move {
                let text = req_arg_str(&args, "text")?;
                let thread_id = opt_non_empty_str(args.get("thread_id"));
                let channel =
                    opt_non_empty_str(args.get("channel")).unwrap_or_else(|| "general".into());
                let to = opt_str_vec(args.get("to"));
                let id = format!("msg-{}", &generate_store_uid()?[..12]);
                let now = epoch_now_ms();
                let effective_thread_id = thread_id.as_deref().unwrap_or(&id);
                let tags = vec![
                    NODE_KIND_MESSAGE.into(),
                    format!("channel:{channel}"),
                    format!("agent_session:{}", ctx.session_id),
                    format!("thread:{effective_thread_id}"),
                ];
                let mut ops = vec![CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags,
                    owner: ctx.caller.principal.clone(),
                    body: json!({
                        "text": text,
                        "body": text,
                        "author": ctx.caller.principal,
                        "channel": channel,
                        "thread_id": thread_id.clone().unwrap_or_else(|| id.clone()),
                        "created_at": now,
                        "to": to,
                    }),
                }];
                if let Some(parent) = &thread_id {
                    ops.push(CommitOp::PutEdge {
                        actor: ctx.caller.principal.clone(),
                        src: id.clone(),
                        dst: Handle::Node(parent.clone()),
                        kind: Some(EDGE_REPLIES_TO.into()),
                    });
                }
                ctx.store
                    .commit_as(
                        &ctx.caller,
                        &[Precondition::NodeVersion {
                            id: id.clone(),
                            expected: 0,
                        }],
                        &ops,
                    )
                    .map_err(|e| format!("store_reply: {e}"))?;
                Ok(json!({ "message_id": id, "thread_id": thread_id.unwrap_or(id) }))
            },
        )
        .expect("store_reply"),
        McpToolSpec::new(
            "store_conversation",
            "swarm",
            "Read Store messages in a shared swarm thread or channel in chronological order.",
            DoorClass::Read,
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "thread_id": { "type": ["string", "null"] },
                    "channel": { "type": ["string", "null"] },
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 }
                }
            }),
            |ctx, args| async move {
                let mut tags = vec![NODE_KIND_MESSAGE.to_string()];
                if let Some(tid) = opt_non_empty_str(args.get("thread_id")) {
                    tags.push(format!("thread:{tid}"));
                }
                if let Some(ch) = opt_non_empty_str(args.get("channel")) {
                    tags.push(format!("channel:{ch}"));
                }
                let mut msgs = ctx.store.node_query(NodeQuery {
                    tags,
                    limit: Some(clamp_limit(args.get("limit"))),
                    ..Default::default()
                })?;
                msgs.sort_by_key(|n| (n.updated_at, n.id.clone()));
                Ok(json!({ "count": msgs.len(), "messages": msgs }))
            },
        )
        .expect("store_conversation"),
        McpToolSpec::new(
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
            |ctx, args| async move {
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

fn parse_actor_handle(raw: &str) -> Result<Handle, String> {
    let h = Handle::parse(raw.trim())
        .map_err(|_| format!("actor '{raw}' must be human:<id>, agent:<id>, or role:<id>"))?;
    if !h.is_actor() {
        return Err(format!(
            "actor '{raw}' must be human:<id>, agent:<id>, or role:<id>"
        ));
    }
    Ok(h)
}
