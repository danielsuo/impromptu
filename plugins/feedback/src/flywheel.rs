//! Idempotent `P0` task promotion, `done -> resolved` back-sync, and Store-scope `FeedbackFlywheel`.

use crate::domain::{
    feedback_node_to_item, load_all_feedback_nodes, parse_node_attachments,
    update_feedback_status_body, validate_scope_tokens, FeedbackPromoteReq, FeedbackPromoteResp,
    FeedbackResolveReq, FeedbackResolveResp, FeedbackStatus, FeedbackSyncReq, FeedbackSyncResp,
    FEEDBACK_MESSAGE_TAG, FEEDBACK_NODE_KIND,
};
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_store::backend::epoch_now_ms;
use impromptu_store::{
    normalize_tags, opt_trimmed_str, validate_id, Caller, CommitError, CommitOp, Edge, Handle,
    Node, Precondition, Store, StoreAfterCommit, EVENT_STORE_COMMIT_AFTER, STORE_PRINCIPAL,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const FEEDBACK_FLYWHEEL_NAME: &str = "feedback_flywheel";
pub const TASK_NODE_KIND: &str = "task";
pub const TASK_SOURCE_HUMAN_FEEDBACK: &str = "human_feedback";
pub const DEFAULT_FEEDBACK_TASK_PRIORITY: i64 = 0;

pub const EDGE_KIND_PROMOTES: &str = "promotes";
pub const EDGE_KIND_ADDRESSES: &str = "addresses";

pub const EVENT_TRACE_FEEDBACK_PROMOTED: &str = "trace.feedback_promoted";
pub const EVENT_TRACE_FEEDBACK_RESOLVED: &str = "trace.feedback_resolved";

/// Configuration for the Store-scope [`FeedbackFlywheel`] policy group (`feedback_flywheel`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeedbackFlywheelConfig {
    pub enabled: bool,
    pub auto_promote: bool,
    pub auto_resolve_on_task_done: bool,
    pub default_priority: i64,
}

impl Default for FeedbackFlywheelConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_promote: true,
            auto_resolve_on_task_done: true,
            default_priority: DEFAULT_FEEDBACK_TASK_PRIORITY,
        }
    }
}

impl FeedbackFlywheelConfig {
    pub fn from_value(v: &Value) -> Result<Self, String> {
        let mut cfg: Self = if v.is_null() {
            Self::default()
        } else {
            serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid feedback_flywheel config: {e}"))?
        };
        cfg.default_priority = cfg.default_priority.clamp(0, 4);
        Ok(cfg)
    }
}

fn fnv1a_32(raw: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in raw.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Deterministic `Store` task ID (`task-fb-<slug>`) for a `feedback` node ID so promotion
/// remains idempotent across retries and restarts.
pub fn promoted_task_id_for_feedback(feedback_id: &str) -> String {
    let clean: String = feedback_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    let slug = if trimmed.is_empty() { "item" } else { trimmed };
    let candidate = format!("task-fb-{slug}");
    if candidate.len() <= 64 {
        candidate
    } else {
        let prefix: String = slug.chars().take(46).collect();
        format!("task-fb-{prefix}-{:08x}", fnv1a_32(feedback_id))
    }
}

pub fn has_tag(tags: &[String], want: &str) -> bool {
    tags.iter().any(|t| t == want)
}

pub fn task_status_str(node: &Node) -> Option<String> {
    let mut first: Option<String> = None;
    for tag in &node.tags {
        if let Some(rest) = tag.strip_prefix("status:") {
            let trimmed = rest.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                continue;
            }
            if matches!(trimmed.as_str(), "done" | "resolved") {
                return Some(trimmed);
            }
            if first.is_none() {
                first = Some(trimmed);
            }
        }
    }
    first.or_else(|| {
        opt_trimmed_str(node.body.get("status").and_then(Value::as_str))
            .map(str::to_ascii_lowercase)
    })
}

pub fn is_task_completed(node: &Node) -> bool {
    !node.deleted
        && has_tag(&node.tags, TASK_NODE_KIND)
        && matches!(task_status_str(node).as_deref(), Some("done" | "resolved"))
}

pub fn feedback_has_actionable_content(node: &Node) -> bool {
    for key in ["title", "body", "text"] {
        if opt_trimmed_str(node.body.get(key).and_then(Value::as_str)).is_some() {
            return true;
        }
    }
    false
}

fn is_automated_source_label(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "auto_audit" | "auto-audit" | "audit" | "automated" | "cron"
    ) || low.starts_with("demo-audit")
        || low.starts_with("demo_audit")
        || low.starts_with("impromptu-demo-audit")
        || low.starts_with("impromptu_demo_audit")
}

/// Returns `true` when `node` represents human-submitted feedback rather than an automated
/// audit finding, so auto-promotion only elevates human feedback into unbatched `P0` tasks.
pub fn is_human_feedback(node: &Node) -> bool {
    if node.deleted || !has_tag(&node.tags, FEEDBACK_NODE_KIND) {
        return false;
    }
    for tag in &node.tags {
        let low = tag.trim().to_ascii_lowercase();
        let label = low.strip_prefix("source:").unwrap_or(low.as_str());
        if is_automated_source_label(label) {
            return false;
        }
    }
    if node.body.get("auto_audit").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    if node
        .body
        .get("source")
        .and_then(Value::as_str)
        .is_some_and(is_automated_source_label)
    {
        return false;
    }
    if let Some(ctx) = node.body.get("context").and_then(Value::as_object) {
        if ctx
            .get("check_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return false;
        }
        for key in ["source", "reporter"] {
            if ctx
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(is_automated_source_label)
            {
                return false;
            }
        }
    }
    true
}

/// Extracts and validates file/component scopes from explicit arguments, `feedback` node body
/// (`scopes`, `context.file_scopes`, `context.paths`, `context.scopes`, `context.component`,
/// `context.pane.scope`, `context.pane.component`), `scope:*` tags, and fallback defaults.
///
/// Explicit `extra_scopes` and `fallback_scopes` are validated strictly (returning `Err` on invalid
/// tokens); ambient `body`/`context`/`tag` values skip invalid free-form tokens instead of
/// poisoning store hook or background sync loops.
pub fn extract_feedback_scopes(
    fb_node: &Node,
    extra_scopes: &[String],
    fallback_scopes: &[String],
) -> Result<Vec<String>, String> {
    let mut clean = validate_scope_tokens(extra_scopes)?;
    let mut seen: BTreeSet<String> = clean.iter().cloned().collect();

    let mut ambient: Vec<String> = Vec::new();
    for source in [Some(&fb_node.body), fb_node.body.get("context")] {
        let Some(obj) = source.and_then(Value::as_object) else {
            continue;
        };
        for key in ["file_scopes", "paths", "scopes"] {
            match obj.get(key) {
                Some(Value::Array(arr)) => {
                    for v in arr {
                        if let Some(s) = v.as_str() {
                            ambient.push(s.to_string());
                        }
                    }
                }
                Some(Value::String(s)) => ambient.push(s.clone()),
                _ => {}
            }
        }
        for key in ["component", "scope"] {
            if let Some(s) = obj.get(key).and_then(Value::as_str) {
                ambient.push(s.to_string());
            }
        }
        if let Some(pane) = obj.get("pane").and_then(Value::as_object) {
            for key in ["scope", "component"] {
                if let Some(s) = pane.get(key).and_then(Value::as_str) {
                    ambient.push(s.to_string());
                }
            }
        }
    }

    for tag in &fb_node.tags {
        if let Some(rest) = tag.strip_prefix("scope:") {
            ambient.push(rest.to_string());
        }
    }

    for tok in ambient {
        if let Ok(valid) = validate_scope_tokens(&[tok]) {
            for item in valid {
                if seen.insert(item.clone()) {
                    clean.push(item);
                }
            }
        }
    }

    if clean.is_empty() && !fallback_scopes.is_empty() {
        clean = validate_scope_tokens(fallback_scopes)?;
    }
    Ok(clean)
}

#[derive(Clone, Debug)]
pub struct PromotionPlan {
    pub feedback_id: String,
    pub task_id: String,
    pub priority: i64,
    pub scopes: Vec<String>,
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<CommitOp>,
    pub trace_payload: Value,
}

/// Input parameters for [`build_promotion_plan`].
#[derive(Clone, Debug)]
pub struct PromotionSpec<'a> {
    pub store_id: &'a str,
    pub actor_principal: &'a str,
    pub task_owner: &'a str,
    pub priority: i64,
    pub extra_scopes: &'a [String],
    pub fallback_scopes: &'a [String],
    pub acceptance: &'a [String],
    pub now_ms: i64,
    pub source_seq: Option<u64>,
}

/// Pure builder for an atomic `feedback -> P0 task` promotion commit (`PutNode` + `promotes` /
/// `addresses` edges + feedback `triaged` / `promoted_task_id` update + `trace.feedback_promoted`).
pub fn build_promotion_plan(
    fb_node: &Node,
    spec: &PromotionSpec<'_>,
) -> Result<PromotionPlan, String> {
    if fb_node.deleted || !has_tag(&fb_node.tags, FEEDBACK_NODE_KIND) {
        return Err(format!(
            "node '{}' is not an active feedback item",
            fb_node.id
        ));
    }
    if !feedback_has_actionable_content(fb_node) {
        return Err(format!(
            "feedback '{}' has no actionable title or body",
            fb_node.id
        ));
    }
    let current_status = FeedbackStatus::from_node(fb_node);
    if matches!(
        current_status,
        FeedbackStatus::Resolved | FeedbackStatus::Archived
    ) {
        return Err(format!(
            "feedback '{}' is '{}' and cannot be promoted",
            fb_node.id, current_status
        ));
    }

    let priority = spec.priority.clamp(0, 4);
    let task_id = promoted_task_id_for_feedback(&fb_node.id);
    let item = feedback_node_to_item(spec.store_id, fb_node);
    let scopes = extract_feedback_scopes(fb_node, spec.extra_scopes, spec.fallback_scopes)?;
    let attachments = parse_node_attachments(spec.store_id, fb_node);

    let mut task_tags = vec![
        TASK_NODE_KIND.to_string(),
        "status:todo".to_string(),
        format!("source:{TASK_SOURCE_HUMAN_FEEDBACK}"),
        format!("priority:{priority}"),
    ];
    for scope in &scopes {
        if let Ok(tag) = impromptu_store::backend::normalize_tag(&format!("scope:{scope}")) {
            if !task_tags.contains(&tag) {
                task_tags.push(tag);
            }
        }
    }
    let task_tags = normalize_tags(task_tags)?;

    let mut desc_parts = Vec::new();
    if !item.body.is_empty() {
        desc_parts.push(item.body.clone());
    } else {
        desc_parts.push(item.title.clone());
    }
    if !attachments.is_empty() {
        let mut att_lines = vec!["Attachments:".to_string()];
        for att in &attachments {
            att_lines.push(format!(
                "- {} ({}, {})",
                att.filename, att.mime_type, att.url
            ));
        }
        desc_parts.push(att_lines.join("\n"));
    }
    let description = desc_parts.join("\n\n");

    let clean_acceptance: Vec<String> = spec
        .acceptance
        .iter()
        .filter_map(|s| opt_trimmed_str(Some(s)).map(str::to_string))
        .collect();
    let acceptance_list = if clean_acceptance.is_empty() {
        vec![
            format!(
                "Address human UI feedback '{}' ({})",
                item.title, fb_node.id
            ),
            "Verify updated behavior and mark task done".to_string(),
        ]
    } else {
        clean_acceptance
    };

    let task_body = json!({
        "kind": TASK_NODE_KIND,
        "title": item.title,
        "description": description,
        "status": "todo",
        "priority": priority,
        "source": TASK_SOURCE_HUMAN_FEEDBACK,
        "feedback_id": fb_node.id,
        "store_id": spec.store_id,
        "file_scopes": scopes,
        "attachments": attachments,
        "context": item.context,
        "acceptance": acceptance_list,
        "created_ms": spec.now_ms,
        "updated_ms": spec.now_ms,
    });

    let (fb_tags, fb_body) = update_feedback_status_body(
        fb_node,
        FeedbackStatus::Triaged,
        None,
        None,
        Some(&task_id),
        spec.now_ms,
    )?;

    let mut trace_payload = json!({
        "feedback_id": fb_node.id,
        "task_id": task_id,
        "store_id": spec.store_id,
        "priority": priority,
        "scopes": scopes,
        "source": TASK_SOURCE_HUMAN_FEEDBACK,
    });
    if let Some(seq) = spec.source_seq {
        if let Some(obj) = trace_payload.as_object_mut() {
            obj.insert("source_seq".into(), json!(seq));
        }
    }

    let preconditions = vec![
        Precondition::NodeVersion {
            id: fb_node.id.clone(),
            expected: fb_node.version,
        },
        Precondition::NodeVersion {
            id: task_id.clone(),
            expected: 0,
        },
    ];
    let ops = vec![
        CommitOp::PutNode {
            id: Some(task_id.clone()),
            tags: task_tags,
            owner: spec.task_owner.to_string(),
            body: task_body,
        },
        CommitOp::PutEdge {
            src: fb_node.id.clone(),
            dst: Handle::Node(task_id.clone()),
            kind: Some(EDGE_KIND_PROMOTES.into()),
            actor: spec.actor_principal.to_string(),
        },
        CommitOp::PutEdge {
            src: task_id.clone(),
            dst: Handle::Node(fb_node.id.clone()),
            kind: Some(EDGE_KIND_ADDRESSES.into()),
            actor: spec.actor_principal.to_string(),
        },
        CommitOp::PutNode {
            id: Some(fb_node.id.clone()),
            tags: fb_tags,
            owner: fb_node.owner.clone(),
            body: fb_body,
        },
        CommitOp::EmitEvent {
            kind: EVENT_TRACE_FEEDBACK_PROMOTED.into(),
            actor: spec.actor_principal.to_string(),
            target: task_id.clone(),
            payload: trace_payload.clone(),
        },
    ];

    Ok(PromotionPlan {
        feedback_id: fb_node.id.clone(),
        task_id,
        priority,
        scopes,
        preconditions,
        ops,
        trace_payload,
    })
}

/// Input parameters for [`build_resolution_commit`].
#[derive(Clone, Debug)]
pub struct ResolutionSpec<'a> {
    pub store_id: &'a str,
    pub actor_principal: &'a str,
    pub task_id: Option<&'a str>,
    pub next_status: FeedbackStatus,
    pub triage_note: Option<&'a str>,
    pub now_ms: i64,
    pub auto_sync_only: bool,
    pub source_seq: Option<u64>,
}

/// CAS commit plan + trace payload produced by [`build_resolution_commit`].
#[derive(Clone, Debug)]
pub struct ResolutionCommitPlan {
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<CommitOp>,
    pub trace_payload: Value,
}

/// Pure builder for resolving an originating `feedback` node when its linked `task` finishes.
/// Returns `Ok(None)` if the feedback is already `resolved` or `archived` (no-op).
pub fn build_resolution_commit(
    fb_node: &Node,
    spec: &ResolutionSpec<'_>,
) -> Result<Option<ResolutionCommitPlan>, String> {
    if fb_node.deleted || !has_tag(&fb_node.tags, FEEDBACK_NODE_KIND) {
        return Ok(None);
    }
    let current = FeedbackStatus::from_node(fb_node);
    if spec.auto_sync_only && matches!(current, FeedbackStatus::Resolved | FeedbackStatus::Archived)
    {
        return Ok(None);
    }
    let (fb_tags, fb_body) = update_feedback_status_body(
        fb_node,
        spec.next_status,
        spec.triage_note,
        spec.task_id,
        None,
        spec.now_ms,
    )?;
    let mut trace_payload = json!({
        "feedback_id": fb_node.id,
        "task_id": spec.task_id,
        "store_id": spec.store_id,
        "previous_status": current.as_str(),
        "status": spec.next_status.as_str(),
    });
    if let Some(seq) = spec.source_seq {
        if let Some(obj) = trace_payload.as_object_mut() {
            obj.insert("source_seq".into(), json!(seq));
        }
    }
    let preconditions = vec![Precondition::NodeVersion {
        id: fb_node.id.clone(),
        expected: fb_node.version,
    }];
    let ops = vec![
        CommitOp::PutNode {
            id: Some(fb_node.id.clone()),
            tags: fb_tags,
            owner: fb_node.owner.clone(),
            body: fb_body,
        },
        CommitOp::EmitEvent {
            kind: EVENT_TRACE_FEEDBACK_RESOLVED.into(),
            actor: spec.actor_principal.to_string(),
            target: fb_node.id.clone(),
            payload: trace_payload.clone(),
        },
    ];
    Ok(Some(ResolutionCommitPlan {
        preconditions,
        ops,
        trace_payload,
    }))
}

fn find_existing_promoted_task_in_store(
    store: &Store,
    fb_node: &Node,
) -> Result<Option<Node>, String> {
    for edge in store
        .edge_list_kind(Some(&fb_node.id), None, Some(EDGE_KIND_PROMOTES))
        .map_err(|e| e.to_string())?
    {
        if let Ok(Handle::Node(tid)) = Handle::parse(&edge.dst) {
            if let Some(task) = store.node_get(&tid).map_err(|e| e.to_string())? {
                if !task.deleted {
                    return Ok(Some(task));
                }
            }
        }
    }
    if let Some(tid) = opt_trimmed_str(fb_node.body.get("promoted_task_id").and_then(Value::as_str))
    {
        if let Some(task) = store.node_get(tid).map_err(|e| e.to_string())? {
            if !task.deleted {
                return Ok(Some(task));
            }
        }
    }
    let deterministic_id = promoted_task_id_for_feedback(&fb_node.id);
    if let Some(task) = store
        .node_get(&deterministic_id)
        .map_err(|e| e.to_string())?
    {
        if !task.deleted {
            return Ok(Some(task));
        }
    }
    Ok(None)
}

fn collect_task_body_feedback_ids(task_node: &Node, ids: &mut BTreeSet<String>) {
    for key in ["feedback_id", "source_feedback_id"] {
        if let Some(fid) = opt_trimmed_str(task_node.body.get(key).and_then(Value::as_str)) {
            ids.insert(fid.to_string());
        }
    }
    if let Some(arr) = task_node.body.get("feedback_ids").and_then(Value::as_array) {
        for v in arr {
            if let Some(fid) = opt_trimmed_str(v.as_str()) {
                ids.insert(fid.to_string());
            }
        }
    }
}

fn find_linked_feedback_ids_for_task_in_store(
    store: &Store,
    task_node: &Node,
) -> Result<Vec<String>, String> {
    let mut ids = BTreeSet::new();
    for edge in store
        .edge_list_kind(Some(&task_node.id), None, Some(EDGE_KIND_ADDRESSES))
        .map_err(|e| e.to_string())?
    {
        if let Ok(Handle::Node(fid)) = Handle::parse(&edge.dst) {
            ids.insert(fid);
        }
    }
    let dst_ref = format!("node:{}", task_node.id);
    for edge in store
        .edge_list_kind(None, Some(&dst_ref), Some(EDGE_KIND_PROMOTES))
        .map_err(|e| e.to_string())?
    {
        ids.insert(edge.src);
    }
    collect_task_body_feedback_ids(task_node, &mut ids);
    Ok(ids.into_iter().collect())
}

/// Idempotently promotes a `feedback` node to a `P0` task (`task-fb-<id>`) in `store`.
pub fn promote_feedback_in_store(
    store: &Store,
    caller: &Caller,
    store_id: &str,
    req: &FeedbackPromoteReq,
    fallback_scopes: &[String],
) -> Result<FeedbackPromoteResp, String> {
    let fid = validate_id("feedback_id", &req.id)?;
    let priority = req
        .priority
        .unwrap_or(DEFAULT_FEEDBACK_TASK_PRIORITY)
        .clamp(0, 4);

    for attempt in 0..4 {
        let fb_node = store
            .node_get(fid)
            .map_err(|e| e.to_string())?
            .filter(|n| !n.deleted)
            .ok_or_else(|| format!("feedback '{fid}' not found"))?;
        if !has_tag(&fb_node.tags, FEEDBACK_NODE_KIND) {
            return Err(format!("node '{fid}' is not a feedback item"));
        }
        if let Some(existing_task) = find_existing_promoted_task_in_store(store, &fb_node)? {
            let task_prio = existing_task
                .body
                .get("priority")
                .and_then(Value::as_i64)
                .unwrap_or(priority);
            let scopes = extract_feedback_scopes(&fb_node, &req.scopes, fallback_scopes)?;
            return Ok(FeedbackPromoteResp {
                feedback_id: fb_node.id.clone(),
                task_id: existing_task.id,
                created: false,
                priority: task_prio,
                scopes,
                feedback: feedback_node_to_item(store_id, &fb_node),
            });
        }

        let now_ms = epoch_now_ms();
        let plan = build_promotion_plan(
            &fb_node,
            &PromotionSpec {
                store_id,
                actor_principal: &caller.principal,
                task_owner: &caller.principal,
                priority,
                extra_scopes: &req.scopes,
                fallback_scopes,
                acceptance: &req.acceptance,
                now_ms,
                source_seq: None,
            },
        )?;
        match store.commit_as(caller, &plan.preconditions, &plan.ops) {
            Ok(res) => {
                let updated_fb = res
                    .nodes
                    .iter()
                    .find(|n| n.id == fb_node.id)
                    .cloned()
                    .unwrap_or(fb_node);
                return Ok(FeedbackPromoteResp {
                    feedback_id: plan.feedback_id,
                    task_id: plan.task_id,
                    created: true,
                    priority: plan.priority,
                    scopes: plan.scopes,
                    feedback: feedback_node_to_item(store_id, &updated_fb),
                });
            }
            Err(CommitError::PreconditionFailed(_)) if attempt < 3 => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!(
        "promotion of feedback '{fid}' conflicted with concurrent edits"
    ))
}

/// Resolves a `feedback` node directly or, if `req.id` names a promoted `task` node, resolves all
/// linked originating `feedback` nodes.
pub fn resolve_feedback_or_task_in_store(
    store: &Store,
    caller: &Caller,
    store_id: &str,
    req: &FeedbackResolveReq,
) -> Result<FeedbackResolveResp, String> {
    let target_id = validate_id("id", &req.id)?;
    let next_status = match opt_trimmed_str(req.status.as_deref()) {
        None => FeedbackStatus::Resolved,
        Some(s) => FeedbackStatus::parse(s)?,
    };

    let target = store
        .node_get(target_id)
        .map_err(|e| e.to_string())?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("node '{target_id}' not found"))?;

    if has_tag(&target.tags, FEEDBACK_NODE_KIND) {
        let now_ms = epoch_now_ms();
        for attempt in 0..4 {
            let fb_node = store
                .node_get(target_id)
                .map_err(|e| e.to_string())?
                .filter(|n| !n.deleted)
                .ok_or_else(|| format!("feedback '{target_id}' not found"))?;
            if let Some(exp) = req.expected_version {
                if fb_node.version != exp {
                    return Err(format!(
                        "version conflict on feedback '{target_id}': expected {exp}, got {}",
                        fb_node.version
                    ));
                }
            }
            let Some(plan) = build_resolution_commit(
                &fb_node,
                &ResolutionSpec {
                    store_id,
                    actor_principal: &caller.principal,
                    task_id: req.resolved_by_task.as_deref(),
                    next_status,
                    triage_note: req.triage_note.as_deref(),
                    now_ms,
                    auto_sync_only: false,
                    source_seq: None,
                },
            )?
            else {
                return Ok(FeedbackResolveResp {
                    updated: Vec::new(),
                });
            };
            match store.commit_as(caller, &plan.preconditions, &plan.ops) {
                Ok(res) => {
                    let updated = res
                        .nodes
                        .into_iter()
                        .find(|n| n.id == fb_node.id)
                        .map(|n| feedback_node_to_item(store_id, &n))
                        .into_iter()
                        .collect();
                    return Ok(FeedbackResolveResp { updated });
                }
                Err(CommitError::PreconditionFailed(_))
                    if req.expected_version.is_none() && attempt < 3 =>
                {
                    continue;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        return Err(format!(
            "feedback '{target_id}' update conflicted with concurrent edits"
        ));
    }

    if has_tag(&target.tags, TASK_NODE_KIND) {
        let fb_ids = find_linked_feedback_ids_for_task_in_store(store, &target)?;
        let mut updated = Vec::new();
        for fid in fb_ids {
            for attempt in 0..4 {
                let Some(fb_node) = store.node_get(&fid).map_err(|e| e.to_string())? else {
                    break;
                };
                if fb_node.deleted || !has_tag(&fb_node.tags, FEEDBACK_NODE_KIND) {
                    break;
                }
                let now_ms = epoch_now_ms();
                let Some(plan) = build_resolution_commit(
                    &fb_node,
                    &ResolutionSpec {
                        store_id,
                        actor_principal: &caller.principal,
                        task_id: Some(&target.id),
                        next_status,
                        triage_note: req.triage_note.as_deref(),
                        now_ms,
                        auto_sync_only: next_status == FeedbackStatus::Resolved,
                        source_seq: None,
                    },
                )?
                else {
                    break;
                };
                match store.commit_as(caller, &plan.preconditions, &plan.ops) {
                    Ok(res) => {
                        if let Some(n) = res.nodes.into_iter().find(|n| n.id == fb_node.id) {
                            updated.push(feedback_node_to_item(store_id, &n));
                        }
                        break;
                    }
                    Err(CommitError::PreconditionFailed(_)) if attempt < 3 => continue,
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        return Ok(FeedbackResolveResp { updated });
    }

    Err(format!("node '{target_id}' is neither feedback nor task"))
}

/// Reconciles unpromoted open `feedback` nodes (`auto_promote`) and completed linked `task` nodes
/// (`auto_resolve_on_task_done`) in `store`. Safe to run repeatedly on `turn.start` or startup.
pub fn sync_feedback_flywheel_in_store(
    store: &Store,
    caller: &Caller,
    store_id: &str,
    req: &FeedbackSyncReq,
) -> Result<FeedbackSyncResp, String> {
    let auto_promote = req.auto_promote.unwrap_or(true);
    let auto_resolve = req.auto_resolve_on_task_done.unwrap_or(true);
    let default_priority = req
        .default_priority
        .unwrap_or(DEFAULT_FEEDBACK_TASK_PRIORITY)
        .clamp(0, 4);
    let mut resp = FeedbackSyncResp::default();

    let fb_nodes = load_all_feedback_nodes(store)?;
    for fb_node in fb_nodes {
        let status = FeedbackStatus::from_node(&fb_node);

        if auto_resolve && !matches!(status, FeedbackStatus::Resolved | FeedbackStatus::Archived) {
            if let Some(task) = find_existing_promoted_task_in_store(store, &fb_node)? {
                if is_task_completed(&task) {
                    let r = resolve_feedback_or_task_in_store(
                        store,
                        caller,
                        store_id,
                        &FeedbackResolveReq {
                            id: fb_node.id.clone(),
                            status: Some(FeedbackStatus::Resolved.as_str().into()),
                            triage_note: None,
                            resolved_by_task: Some(task.id.clone()),
                            expected_version: None,
                            store_id: Some(store_id.to_string()),
                        },
                    )?;
                    if !r.updated.is_empty() {
                        resp.resolved_feedback.push(fb_node.id.clone());
                        continue;
                    }
                }
            }
        }

        if auto_promote
            && status == FeedbackStatus::Open
            && !has_tag(&fb_node.tags, FEEDBACK_MESSAGE_TAG)
            && is_human_feedback(&fb_node)
            && feedback_has_actionable_content(&fb_node)
        {
            let p = promote_feedback_in_store(
                store,
                caller,
                store_id,
                &FeedbackPromoteReq {
                    id: fb_node.id.clone(),
                    priority: Some(default_priority),
                    scopes: Vec::new(),
                    acceptance: Vec::new(),
                    store_id: Some(store_id.to_string()),
                },
                &req.default_scopes,
            )?;
            if p.created {
                resp.promoted_tasks.push(p.task_id);
            }
        }
    }
    Ok(resp)
}

// --- Store-scope `FeedbackFlywheel` policy plugin (`store.commit.after`) ---

#[derive(Clone, Debug, Deserialize)]
struct AfterCommitEvent {
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    target: String,
}

async fn read_node_via_state(sf: &StateFn, id: &str) -> Result<Option<Node>, String> {
    let Some(val) = (sf)(format!("node:{id}")).await? else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    serde_json::from_value(val)
        .map(Some)
        .map_err(|e| format!("decode node '{id}': {e}"))
}

async fn read_edges_via_state(sf: &StateFn, query: &str) -> Result<Vec<Edge>, String> {
    let Some(val) = (sf)(query.to_string()).await? else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(val).map_err(|e| format!("decode {query}: {e}"))
}

#[derive(Clone, Debug, Default)]
pub struct FeedbackFlywheel {
    pub config: FeedbackFlywheelConfig,
}

impl FeedbackFlywheel {
    pub fn new(config: FeedbackFlywheelConfig) -> Self {
        Self { config }
    }

    async fn handle_feedback_node(
        &self,
        fb_node: &Node,
        sf: &StateFn,
        source_seq: u64,
    ) -> Result<Output, String> {
        if !self.config.enabled || !self.config.auto_promote {
            return Ok(Output::default());
        }
        if fb_node.deleted
            || !has_tag(&fb_node.tags, FEEDBACK_NODE_KIND)
            || has_tag(&fb_node.tags, FEEDBACK_MESSAGE_TAG)
            || !is_human_feedback(fb_node)
            || FeedbackStatus::from_node(fb_node) != FeedbackStatus::Open
            || !feedback_has_actionable_content(fb_node)
        {
            return Ok(Output::default());
        }

        let promotes_edges = read_edges_via_state(
            sf,
            &format!("edges?src={}&kind={EDGE_KIND_PROMOTES}", fb_node.id),
        )
        .await?;
        for edge in promotes_edges {
            if let Ok(Handle::Node(tid)) = Handle::parse(&edge.dst) {
                if let Some(existing) = read_node_via_state(sf, &tid).await? {
                    if !existing.deleted {
                        return Ok(Output::default());
                    }
                }
            }
        }
        if let Some(tid) =
            opt_trimmed_str(fb_node.body.get("promoted_task_id").and_then(Value::as_str))
        {
            if let Some(existing) = read_node_via_state(sf, tid).await? {
                if !existing.deleted {
                    return Ok(Output::default());
                }
            }
        }
        let task_id = promoted_task_id_for_feedback(&fb_node.id);
        if let Some(existing) = read_node_via_state(sf, &task_id).await? {
            if !existing.deleted {
                return Ok(Output::default());
            }
        }

        let store_id = opt_trimmed_str(fb_node.body.get("store_id").and_then(Value::as_str))
            .unwrap_or("default");
        let now_ms = epoch_now_ms();
        let plan = build_promotion_plan(
            fb_node,
            &PromotionSpec {
                store_id,
                actor_principal: STORE_PRINCIPAL,
                task_owner: &fb_node.owner,
                priority: self.config.default_priority,
                extra_scopes: &[],
                fallback_scopes: &[],
                acceptance: &[],
                now_ms,
                source_seq: Some(source_seq),
            },
        )?;

        let apply = StoreAfterCommit {
            preconditions: plan.preconditions,
            ops: plan.ops,
            on_ok_emit: vec![Event::new(
                EVENT_TRACE_FEEDBACK_PROMOTED,
                plan.trace_payload,
            )],
        };
        Ok(Output::default().with_emit(apply.into_event()))
    }

    async fn handle_task_node(
        &self,
        task_node: &Node,
        sf: &StateFn,
        source_seq: u64,
    ) -> Result<Output, String> {
        if !self.config.enabled
            || !self.config.auto_resolve_on_task_done
            || !is_task_completed(task_node)
        {
            return Ok(Output::default());
        }

        let mut fb_ids = BTreeSet::new();
        for edge in read_edges_via_state(
            sf,
            &format!("edges?src={}&kind={EDGE_KIND_ADDRESSES}", task_node.id),
        )
        .await?
        {
            if let Ok(Handle::Node(fid)) = Handle::parse(&edge.dst) {
                fb_ids.insert(fid);
            }
        }
        for edge in read_edges_via_state(
            sf,
            &format!("edges?dst=node:{}&kind={EDGE_KIND_PROMOTES}", task_node.id),
        )
        .await?
        {
            fb_ids.insert(edge.src);
        }
        collect_task_body_feedback_ids(task_node, &mut fb_ids);
        if fb_ids.is_empty() {
            return Ok(Output::default());
        }

        let store_id = opt_trimmed_str(task_node.body.get("store_id").and_then(Value::as_str))
            .unwrap_or("default");
        let now_ms = epoch_now_ms();
        let mut out = Output::default();
        for fid in fb_ids {
            let Some(fb_node) = read_node_via_state(sf, &fid).await? else {
                continue;
            };
            let Some(plan) = build_resolution_commit(
                &fb_node,
                &ResolutionSpec {
                    store_id,
                    actor_principal: STORE_PRINCIPAL,
                    task_id: Some(&task_node.id),
                    next_status: FeedbackStatus::Resolved,
                    triage_note: None,
                    now_ms,
                    auto_sync_only: true,
                    source_seq: Some(source_seq),
                },
            )?
            else {
                continue;
            };
            let apply = StoreAfterCommit {
                preconditions: plan.preconditions,
                ops: plan.ops,
                on_ok_emit: vec![Event::new(
                    EVENT_TRACE_FEEDBACK_RESOLVED,
                    plan.trace_payload,
                )],
            };
            out = out.with_emit(apply.into_event());
        }
        Ok(out)
    }

    pub async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        let Ok(ev) = serde_json::from_value::<AfterCommitEvent>(payload.clone()) else {
            return Ok(Output::default());
        };
        if !matches!(
            ev.kind.as_str(),
            "node.put" | "node.tags_added" | "node.tags_removed"
        ) || ev.target.trim().is_empty()
        {
            return Ok(Output::default());
        }
        let Some(node) = read_node_via_state(sf, &ev.target).await? else {
            return Ok(Output::default());
        };
        if has_tag(&node.tags, FEEDBACK_NODE_KIND) {
            return self.handle_feedback_node(&node, sf, ev.seq).await;
        }
        if has_tag(&node.tags, TASK_NODE_KIND) {
            return self.handle_task_node(&node, sf, ev.seq).await;
        }
        Ok(Output::default())
    }
}

impl Plugin for FeedbackFlywheel {
    fn name(&self) -> &str {
        FEEDBACK_FLYWHEEL_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.config.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                FEEDBACK_FLYWHEEL_NAME,
                [EVENT_STORE_COMMIT_AFTER],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        cfg.on_after(&inp.event.payload, &sf).await
                    }
                },
            ),
            "Auto-promote open UI feedback nodes to P0 flywheel tasks and resolve originating feedback when linked tasks complete.",
            &[EVENT_TRACE_FEEDBACK_PROMOTED, EVENT_TRACE_FEEDBACK_RESOLVED],
            &["node:*", "edges?*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}
