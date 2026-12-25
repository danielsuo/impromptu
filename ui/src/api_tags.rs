//! Tag query, apply, merge, and similarity HTTP endpoints for `store-ui`.

use crate::api::{resolve_ui_trusted_context, run_json_for_store};
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::multistore::{extract_and_strip_store_id, tag_value_store_id};
use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_store::{
    apply_tags, list_tag_summaries, normalize_tag, query_tags, ApplyTagsReq, CommitOp,
    QueryTagsReq, TagOpError, TagSummary,
};
use impromptu_swarm::{
    find_similar_tags_and_nodes, merge_tags, validate_message_view_before_commit_async,
    validate_waiting_before_commit_async, validate_waiting_tag, MergeTagsReq,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

fn strip_leading_hash(raw: &str) -> String {
    raw.trim().trim_start_matches('#').to_string()
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct CreateTagsReq {
    tag: Option<String>,
    name: Option<String>,
    tags: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct TagsQueryParams {
    store_id: Option<String>,
    tags: Option<String>,
    exclude_tags: Option<String>,
    #[serde(rename = "match")]
    match_mode: Option<String>,
    node_id: Option<String>,
    prefix: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct SimilarQueryParams {
    store_id: Option<String>,
    node_id: Option<String>,
    threshold: Option<f64>,
}

pub(crate) fn map_tag_err(err: TagOpError) -> ApiErr {
    match err {
        TagOpError::Invalid(m) => ApiErr::bad(m),
        TagOpError::NotFound(m) => ApiErr::not_found(m),
        TagOpError::Conflict(m) => ApiErr(StatusCode::CONFLICT, m),
        TagOpError::PermissionDenied(m) => ApiErr(StatusCode::FORBIDDEN, m),
        TagOpError::Store(m) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, m),
    }
}

fn split_tag_csv(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("")
        .split(',')
        .map(strip_leading_hash)
        .filter(|t| !t.is_empty())
        .collect()
}

pub(crate) async fn handle_get_tags(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<axum::Extension<crate::auth::AuthContext>>,
    Query(q): Query<TagsQueryParams>,
) -> Result<Response, ApiErr> {
    let sid = q.store_id.clone();
    let (tg, ex, mm, nd, px, lm) = (
        q.tags.clone().unwrap_or_default(), q.exclude_tags.clone().unwrap_or_default(),
        q.match_mode.clone().unwrap_or_default(), q.node_id.clone().unwrap_or_default(),
        q.prefix.clone().unwrap_or_default(), q.limit.map(|n| n.to_string()).unwrap_or_default(),
    );
    let qp = [("tags", tg.as_str()), ("excl", ex.as_str()), ("match", mm.as_str()), ("nid", nd.as_str()), ("pfx", px.as_str()), ("limit", lm.as_str())];
    crate::rev_table::serve_domain_params(
        &s, (&method, &headers, auth.as_ref().map(|e| &e.0)), (sid.as_deref(), "tags", false, false), &qp, move |_, target| {
        let tags = split_tag_csv(q.tags.as_deref());
        let exclude_tags = split_tag_csv(q.exclude_tags.as_deref());
        let match_all = !matches!(
            q.match_mode
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("any" | "or")
        );
        let res = query_tags(
            &target.store,
            QueryTagsReq {
                tags,
                match_all,
                exclude_tags,
                node_id: q.node_id,
                prefix: q.prefix.as_deref().map(strip_leading_hash).filter(|s| !s.is_empty()),
                limit: q.limit,
            },
        )
        .map_err(map_tag_err)?;
        let val = serde_json::to_value(res).map_err(|e| ApiErr::bad(e.to_string()))?;
        Ok((StatusCode::OK, tag_value_store_id(val, &target.store_id)))
    })
    .await
}

pub(crate) async fn handle_post_tags(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let mut val: Value = parse_req_json(&b, "tags create")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let req: CreateTagsReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid tags create JSON: {e}")))?;
    let mut raw_names = Vec::new();
    if let Some(t) = req.tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        raw_names.push(t.to_string());
    }
    if let Some(n) = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        raw_names.push(n.to_string());
    }
    for t in &req.tags {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            raw_names.push(trimmed.to_string());
        }
    }
    if raw_names.is_empty() {
        return Err(ApiErr::bad("tag, name, or tags must not be empty"));
    }
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let existing: BTreeMap<String, TagSummary> = list_tag_summaries(&target.store, None)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .into_iter()
            .map(|t| (t.name.clone(), t))
            .collect();
        let now = target.store.now_ms();
        let mut out_tags = Vec::with_capacity(raw_names.len());
        for raw in &raw_names {
            let stripped = strip_leading_hash(raw);
            validate_waiting_tag(&stripped).map_err(ApiErr::bad)?;
            let clean = normalize_tag(&stripped).map_err(ApiErr::bad)?;
            let summary = existing.get(&clean).cloned().unwrap_or(TagSummary {
                name: clean,
                count: 0,
                node_count: 0,
                created_at: now,
            });
            out_tags.push(summary);
        }
        let first = out_tags.first().cloned();
        let out = json!({
            "ok": true,
            "tag": first,
            "tags": out_tags,
        });
        Ok((StatusCode::OK, tag_value_store_id(out, &target.store_id)))
    })
    .await
}

const MAX_BATCH_TAG_NODE_IDS: usize = 200;

#[derive(Deserialize, Default)]
#[serde(default)]
struct BatchTagsApplyReq {
    node_ids: Vec<String>,
    add: Vec<String>,
    remove: Vec<String>,
}

pub(crate) async fn handle_post_tags_apply(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot mutate tags".into(),
        ));
    }
    let mut val: Value = parse_req_json(&b, "tags apply")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    if val.get("node_ids").is_some() {
        if val.get("node_id").is_some_and(|v| !v.is_null()) {
            return Err(ApiErr::bad("node_ids cannot be combined with node_id"));
        }
        let batch: BatchTagsApplyReq = serde_json::from_value(val)
            .map_err(|e| ApiErr::bad(format!("invalid tags apply JSON: {e}")))?;
        let mut unique_ids = Vec::with_capacity(batch.node_ids.len());
        let mut seen = std::collections::HashSet::with_capacity(batch.node_ids.len());
        for raw in batch.node_ids {
            let clean = raw.trim();
            if !clean.is_empty() && seen.insert(clean.to_string()) {
                unique_ids.push(clean.to_string());
            }
        }
        if unique_ids.is_empty() {
            return Err(ApiErr::bad("node_ids must contain at least one non-empty id"));
        }
        if unique_ids.len() > MAX_BATCH_TAG_NODE_IDS {
            return Err(ApiErr::bad(format!(
                "node_ids exceeds maximum batch size of {MAX_BATCH_TAG_NODE_IDS}"
            )));
        }
        let add: Vec<String> = batch.add.into_iter().map(|t| strip_leading_hash(&t)).collect();
        let remove: Vec<String> =
            batch.remove.into_iter().map(|t| strip_leading_hash(&t)).collect();
        let target = crate::multistore::resolve_target_store(&s, sid.as_deref())?;
        let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
        let actor = tctx.acting_principal().to_string();
        let mut check_ops = Vec::new();
        for nid in &unique_ids {
            if !add.is_empty() {
                check_ops.push(CommitOp::AddTags { id: nid.clone(), tags: add.clone(), actor: actor.clone() });
            }
            if !remove.is_empty() {
                check_ops.push(CommitOp::RemoveTags { id: nid.clone(), tags: remove.clone(), actor: actor.clone() });
            }
        }
        let sf = Some(target.store.scoped_state_fn(&actor));
        validate_waiting_before_commit_async(&actor, &check_ops, &sf).await.map_err(ApiErr::bad)?;
        validate_message_view_before_commit_async(&check_ops, &sf).await.map_err(ApiErr::bad)?;
        rbac.validate_commit(&actor, &check_ops, &Value::Null, &sf)
            .await
            .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
        return run_json_for_store(&s, sid.as_deref(), move |_, target| {
            let mut results = Vec::with_capacity(unique_ids.len());
            for nid in unique_ids {
                let res = apply_tags(
                    &target.store,
                    &caller,
                    ApplyTagsReq {
                        node_id: nid,
                        add: add.clone(),
                        remove: remove.clone(),
                        expected_version: None,
                    },
                )
                .map_err(map_tag_err)?;
                results.push(res);
            }
            let updated_nodes = results.len();
            let out = json!({
                "ok": true,
                "results": results,
                "updated_nodes": updated_nodes,
            });
            Ok((StatusCode::OK, tag_value_store_id(out, &target.store_id)))
        })
        .await;
    }
    let mut req: ApplyTagsReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid tags apply JSON: {e}")))?;
    req.add = req.add.into_iter().map(|t| strip_leading_hash(&t)).collect();
    req.remove = req.remove.into_iter().map(|t| strip_leading_hash(&t)).collect();
    let target = crate::multistore::resolve_target_store(&s, sid.as_deref())?;
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let actor = tctx.acting_principal().to_string();
    let mut check_ops = Vec::new();
    if !req.add.is_empty() {
        check_ops.push(CommitOp::AddTags { id: req.node_id.clone(), tags: req.add.clone(), actor: actor.clone() });
    }
    if !req.remove.is_empty() {
        check_ops.push(CommitOp::RemoveTags { id: req.node_id.clone(), tags: req.remove.clone(), actor: actor.clone() });
    }
    let sf = Some(target.store.scoped_state_fn(&actor));
    validate_waiting_before_commit_async(&actor, &check_ops, &sf).await.map_err(ApiErr::bad)?;
    validate_message_view_before_commit_async(&check_ops, &sf).await.map_err(ApiErr::bad)?;
    rbac.validate_commit(&actor, &check_ops, &Value::Null, &sf)
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let res = apply_tags(&target.store, &caller, req).map_err(map_tag_err)?;
        let out = serde_json::to_value(res).map_err(|e| ApiErr::bad(e.to_string()))?;
        Ok((StatusCode::OK, tag_value_store_id(out, &target.store_id)))
    })
    .await
}

pub(crate) async fn handle_post_tags_merge(
    State(s): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot merge tags".into(),
        ));
    }
    let mut val: Value = parse_req_json(&b, "tags merge")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let req: MergeTagsReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid tags merge JSON: {e}")))?;
    let target = crate::multistore::resolve_target_store(&s, sid.as_deref())?;
    crate::api::require_ui_roster_admin(&s.cfg, &target.store, untrusted, &caller)?;
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let res = merge_tags(&target.store, &caller, req).map_err(map_tag_err)?;
        let out = serde_json::to_value(res).map_err(|e| ApiErr::bad(e.to_string()))?;
        Ok((StatusCode::OK, tag_value_store_id(out, &target.store_id)))
    })
    .await
}

pub(crate) async fn handle_get_tags_similar(
    State(s): State<AppState>,
    Query(q): Query<SimilarQueryParams>,
) -> Result<Response, ApiErr> {
    let sid = q.store_id.clone();
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let res = find_similar_tags_and_nodes(&target.store, q.node_id.as_deref(), q.threshold)
            .map_err(map_tag_err)?;
        let mut out = serde_json::to_value(res).map_err(|e| ApiErr::bad(e.to_string()))?;
        if let Some(items) = out.get_mut("similar_nodes").and_then(Value::as_array_mut) {
            for item in items {
                let Some(nid) = item.get("node_id").and_then(Value::as_str).map(str::to_string)
                else {
                    continue;
                };
                if let Ok(Some(node)) = target.store.node_get(&nid) {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert("tags".into(), json!(node.tags));
                    }
                }
            }
        }
        Ok((StatusCode::OK, tag_value_store_id(out, &target.store_id)))
    })
    .await
}

