//! Lightweight Thread Forking & Branch Lineage HTTP API (`CL-12B`):
//! - `POST /api/threads/{id}/fork` (CAS `expected_parent_version`, delegates to `fork_conversation`)
//! - `GET /api/threads/{id}/lineage` (delegates to `branch_lineage` + `query_conversation`)
//! - `GET /api/threads/branches` (lists `"branch"`-tagged nodes in the store)

use crate::api::{project_wait_targets, project_waiting_on, run_json_for_store};
use crate::multistore::extract_store_id_param;
use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_store::{human_caller, Node, NodeQuery, Store, StoreError};
use impromptu_swarm::{
    branch_lineage, collect_tree_branches_json, fork_conversation, is_side_question_branch,
    list_child_branches_json, query_conversation, summarize_branch_node_json, BranchSummary,
    ConversationQuery, ForkReq, BRANCH_TAG,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

const MAX_BRANCH_LIST_LIMIT: usize = 200;
const MAX_LINEAGE_MESSAGES: usize = 300;

#[derive(Debug, Deserialize, Default)]
struct ForkThreadHttpReq {
    #[serde(default)]
    branch_anchor: Option<String>,
    #[serde(default)]
    branch_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    summary: Option<BranchSummary>,
    #[serde(default)]
    wake_targets: Vec<String>,
    #[serde(default)]
    expected_parent_version: Option<u64>,
}

fn validate_thread_id(raw: &str) -> Result<String, ApiErr> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ApiErr::bad("invalid thread or branch id"));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn map_store_err(err: StoreError) -> ApiErr {
    match err {
        StoreError::NotFound(msg) => ApiErr::not_found(msg),
        StoreError::BadRequest(msg) => {
            if msg.to_ascii_lowercase().contains("already exists") {
                ApiErr(StatusCode::CONFLICT, msg)
            } else {
                ApiErr::bad(msg)
            }
        }
        StoreError::Internal(msg) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg),
    }
}

fn format_root_context_message(root_node: &Node, inherited: bool) -> Option<Value> {
    let b = &root_node.body;
    let direct = b.get("text").or_else(|| b.get("body")).and_then(Value::as_str).unwrap_or("");
    let root_text = if !direct.is_empty() {
        direct.to_string()
    } else if !root_node.has_tag(BRANCH_TAG) {
        let t = b.get("title").and_then(Value::as_str).map(str::trim).unwrap_or("");
        let d = b.get("description").and_then(Value::as_str).map(str::trim).unwrap_or("");
        [t, d].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n")
    } else {
        String::new()
    };
    if root_text.is_empty() {
        return None;
    }
    let root_author =
        root_node.body.get("author").and_then(Value::as_str).unwrap_or(&root_node.owner);
    Some(json!({
        "id": root_node.id,
        "thread_id": root_node.id,
        "sender": root_author,
        "text": root_text,
        "created_at": root_node.updated_at,
        "inherited": inherited,
        "waiting_on": project_waiting_on(&root_node.tags),
        "is_root": true,
    }))
}

fn format_lineage_messages(
    store: &Store,
    id: &str,
    root_id: &str,
    node: &Node,
    include_ancestors: bool,
    limit: usize,
) -> Result<Vec<Value>, ApiErr> {
    let msgs = query_conversation(
        store,
        ConversationQuery {
            thread_id: Some(id.to_string()),
            include_ancestors,
            limit: Some(limit),
            ..Default::default()
        },
    )
    .map_err(map_store_err)?;

    let mut out = Vec::with_capacity(msgs.len() + 1);
    if !msgs.iter().any(|m| m.id == root_id) {
        if root_id == id {
            if let Some(root_msg) = format_root_context_message(node, false) {
                out.push(root_msg);
            }
        } else if include_ancestors {
            if let Some(root_node) = store
                .node_get(root_id)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
                .filter(|n| !n.deleted)
            {
                if let Some(root_msg) = format_root_context_message(&root_node, true) {
                    out.push(root_msg);
                }
            }
        }
    }

    for m in msgs {
        let inherited = m.thread_id.as_deref() != Some(id);
        out.push(json!({
            "id": m.id,
            "thread_id": m.thread_id,
            "sender": m.author,
            "text": m.body,
            "created_at": m.created_at,
            "inherited": inherited,
            "waiting_on": project_wait_targets(&m.waiting_on),
            "is_root": false,
        }));
    }
    Ok(out)
}

fn direct_child_branches(store: &Store, parent_id: &str) -> Result<Vec<Value>, ApiErr> {
    list_child_branches_json(store, parent_id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
}

fn collect_tree_branches(store: &Store, root_id: &str) -> Result<Vec<Value>, ApiErr> {
    collect_tree_branches_json(store, root_id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
}

pub(crate) async fn handle_post_thread_fork(
    State(s): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let parent_id = validate_thread_id(&raw_id)?;
    let val = if body.is_empty() { json!({}) } else { parse_req_json(&body, "thread fork")? };
    let sid = extract_store_id_param(&q, Some(&val))?;
    let req: ForkThreadHttpReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid thread fork JSON: {e}")))?;

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let caller = human_caller();
        let parent_node = target
            .store
            .node_get(&parent_id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| !n.deleted)
            .ok_or_else(|| ApiErr::not_found(format!("thread or branch '{parent_id}' not found")))?;

        if let Some(exp) = req.expected_parent_version {
            if parent_node.version != exp {
                return Err(ApiErr(
                    StatusCode::CONFLICT,
                    format!(
                        "parent '{parent_id}' version conflict: expected v{exp}, current is v{}",
                        parent_node.version
                    ),
                ));
            }
        }

        let out = fork_conversation(
            &target.store,
            &caller,
            ForkReq {
                parent_id: parent_id.clone(),
                branch_anchor: req.branch_anchor,
                branch_id: req.branch_id,
                title: req.title,
                summary: req.summary,
                wake_targets: req.wake_targets,
                store: None,
            },
        )
        .map_err(map_store_err)?;

        let lineage = branch_lineage(&target.store, &out.branch.id).map_err(map_store_err)?;
        let tree_branches = collect_tree_branches(&target.store, &lineage.root_id)?;

        Ok((
            StatusCode::CREATED,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "branch": summarize_branch_node_json(&out.branch),
                "edge": out.edge,
                "event": out.event,
                "lineage": lineage,
                "tree_branches": tree_branches,
            }),
        ))
    })
    .await
}

pub(crate) async fn handle_get_thread_lineage(
    State(s): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let id = validate_thread_id(&raw_id)?;
    let sid = extract_store_id_param(&q, None)?;
    let include_messages = q
        .get("include_messages")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true);
    let include_ancestors = q
        .get("include_ancestors")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true);
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(150)
        .clamp(1, MAX_LINEAGE_MESSAGES);

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let node = target
            .store
            .node_get(&id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| !n.deleted)
            .ok_or_else(|| ApiErr::not_found(format!("thread or branch '{id}' not found")))?;

        let lineage = branch_lineage(&target.store, &id).map_err(map_store_err)?;
        let children = direct_child_branches(&target.store, &id)?;
        let tree_branches = collect_tree_branches(&target.store, &lineage.root_id)?;

        let messages = if include_messages {
            format_lineage_messages(
                &target.store,
                &id,
                &lineage.root_id,
                &node,
                include_ancestors,
                limit,
            )?
        } else {
            Vec::new()
        };

        let is_branch = node.has_tag(BRANCH_TAG);
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "id": id,
                "is_branch": is_branch,
                "node_version": node.version,
                "waiting_on": project_waiting_on(&node.tags),
                "branch": if is_branch { summarize_branch_node_json(&node) } else { Value::Null },
                "lineage": lineage,
                "children": children,
                "tree_branches": tree_branches,
                "messages": messages,
            }),
        ))
    })
    .await
}

pub(crate) async fn handle_get_thread_branches(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
    auth: Option<axum::Extension<crate::auth::AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    let parent_filter = q.get("parent_id").map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let sq_only = q
        .get("side_question")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, MAX_BRANCH_LIST_LIMIT);
    let (pf_s, lim_s) = (parent_filter.clone().unwrap_or_default(), limit.to_string());
    let qp = [("parent", pf_s.as_str()), ("limit", lim_s.as_str()), ("sq", if sq_only { "1" } else { "0" })];
    crate::rev_table::serve_domain_params(
        &s, (&method, &headers, auth.as_ref().map(|e| &e.0)), (sid.as_deref(), "threads", false, false), &qp, move |_, target| {
        let mut nodes = target
            .store
            .node_query(NodeQuery {
                tags: vec![BRANCH_TAG.into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        nodes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));

        let mut items = Vec::new();
        for node in nodes {
            if let Some(ref pf) = parent_filter {
                if node.body.get("parent_id").and_then(Value::as_str) != Some(pf.as_str()) {
                    continue;
                }
            }
            if sq_only && !is_side_question_branch(&node) { continue; }
            items.push(summarize_branch_node_json(&node));
            if items.len() >= limit {
                break;
            }
        }
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "count": items.len(),
                "items": items,
            }),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::{apply_tags, ApplyTagsReq, Caller, Handle, NodePutReq};
    use impromptu_swarm::{reply_in_store, ReplyReq, EDGE_KIND_FORKED_FROM, MESSAGE_TAG};

    fn unwrap_api<T>(res: Result<T, ApiErr>) -> T {
        res.unwrap_or_else(|e| panic!("unexpected ApiErr ({}): {}", e.0, e.1))
    }

    #[test]
    fn thread_id_validation() {
        assert_eq!(validate_thread_id("branch_1").ok().as_deref(), Some("branch_1"));
        assert_eq!(validate_thread_id("node-123.abc").ok().as_deref(), Some("node-123.abc"));
        assert!(validate_thread_id("").is_err());
        assert!(validate_thread_id("../etc").is_err());
    }

    #[test]
    fn lineage_and_branches_resolve_native_tag_nodes() {
        let store = impromptu_store::in_memory_store();
        let lead = Caller::new("lead");

        let root = store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some("t-lin".into()),
                    tags: vec!["thread".into()],
                    body: json!({ "text": "Root thread context" }),
                    expected_version: None,
                },
            )
            .unwrap();
        let msg = reply_in_store(
            &store,
            &lead,
            ReplyReq {
                body: "Direct thread reply".into(),
                thread_id: Some("t-lin".into()),
                ..Default::default()
            },
        )
        .unwrap();
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some("msg-tag-lin".into()),
                    tags: vec!["note".into()],
                    body: json!({ "body": "Tagged message reply", "thread_id": "t-lin" }),
                    expected_version: None,
                },
            )
            .unwrap();
        apply_tags(
            &store,
            &lead,
            ApplyTagsReq {
                node_id: "msg-tag-lin".into(),
                add: vec![MESSAGE_TAG.into()],
                ..Default::default()
            },
        )
        .unwrap();

        let msgs = unwrap_api(format_lineage_messages(&store, "t-lin", "t-lin", &root, true, 50));
        let msg_ids: Vec<&str> = msgs.iter().filter_map(|v| v["id"].as_str()).collect();
        assert!(msg_ids.contains(&msg.message.id.as_str()), "missing msg: {msg_ids:?}");
        assert!(msg_ids.contains(&"msg-tag-lin"), "missing message-tagged node: {msg_ids:?}");

        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some("br-tag-1".into()),
                    tags: vec!["note".into(), BRANCH_TAG.into()],
                    body: json!({ "parent_id": "t-lin", "title": "Tagged branch" }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .edge_put_kind(
                &lead,
                "br-tag-1",
                &Handle::Node("t-lin".into()),
                EDGE_KIND_FORKED_FROM,
            )
            .unwrap();

        let children = unwrap_api(direct_child_branches(&store, "t-lin"));
        assert_eq!(children.len(), 1);
        assert_eq!(children[0]["id"], "br-tag-1");
        assert!(children[0]["tags"].as_array().unwrap().contains(&json!("branch")));

        let tree = unwrap_api(collect_tree_branches(&store, "t-lin"));
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0]["id"], "br-tag-1");
        assert!(tree[0]["tags"].as_array().unwrap().contains(&json!("branch")));
    }
}

