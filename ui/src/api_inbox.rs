//! CAS-guarded Store Inbox API (`GET /api/inbox`, `POST /api/inbox/{id}/respond`)
//! implementing Track #7 (`CL-7B`): human responses to pending `input_request` Inbox nodes
//! with `Precondition::NodeVersion`, JSON Schema validation, `/api/blobs` `accept_media`
//! verification, and atomic `"input.responded"` event emission.

use crate::api::run_json_for_store;
use crate::api_blobs::validate_blob_id;
use crate::multistore::extract_store_id_param;
use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_host::config::validate_json_schema;
use impromptu_host::Part;
use impromptu_services::parse_terminal_input_line;
use impromptu_services::blobs::lookup_blob_mime_in_store;
use impromptu_services::inbox::{
    acknowledge_digest_inbox_node, normalize_blocked_kind, resolve_review_inbox_node,
    INBOX_KIND_DIGEST, INBOX_KIND_INPUT_REQUEST, INBOX_KIND_REVIEW_REQUEST,
    INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND,
};
use impromptu_services::tool_access::{resolve_tool_access_inbox_node, AoDDecision};
use impromptu_store::{
    epoch_now_ms, human_caller, CommitError, CommitOp, Node, NodeQuery, Precondition, Store,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

pub(crate) const INPUT_REQUEST_KIND: &str = INBOX_KIND_INPUT_REQUEST;
pub(crate) const INPUT_RESPONDED_EVENT: &str = "input.responded";
const MAX_INBOX_LIST_LIMIT: usize = 200;
const MAX_MEDIA_ATTACHMENTS: usize = 16;

fn validate_inbox_id(raw: &str) -> Result<String, ApiErr> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(ApiErr::bad("invalid inbox item id"));
    }
    Ok(trimmed.to_string())
}

fn inbox_item_kind(body: &Value) -> &str {
    body.get("inbox_kind")
        .or_else(|| body.get("kind"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
}

fn inbox_item_status(body: &Value) -> &str {
    body.get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("pending")
}

fn is_cancelled_flag(body: &Value) -> bool {
    if body.get("cancelled").and_then(Value::as_bool) == Some(true)
        || body.get("canceled").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    body.get("status").and_then(Value::as_str).is_some_and(|s| {
        let t = s.trim();
        t.eq_ignore_ascii_case("cancelled") || t.eq_ignore_ascii_case("canceled")
    })
}

fn should_parse_text_with_schema(schema: Option<&Value>) -> bool {
    let Some(s) = schema else {
        return false;
    };
    if let Some(ty) = s["type"].as_str() {
        return !ty.eq_ignore_ascii_case("string");
    }
    s["enum"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| !v.is_string()))
}

fn mime_matches_pattern(mime: &str, pattern: &str) -> bool {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let pat = pattern
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.is_empty() || pat.is_empty() {
        return false;
    }
    if pat == "*/*" || pat == "*" {
        return true;
    }
    if let Some(prefix) = pat.strip_suffix("/*") {
        return mime
            .split_once('/')
            .is_some_and(|(ty, _)| !prefix.is_empty() && ty == prefix);
    }
    mime == pat
}

fn mime_allowed(mime: &str, accept_media: &[String]) -> bool {
    accept_media.iter().any(|pat| mime_matches_pattern(mime, pat))
}

fn lookup_blob_mime(store: &Store, sha: &str) -> Result<Option<String>, ApiErr> {
    lookup_blob_mime_in_store(store, sha).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
}

fn extract_accept_media(body: &Value) -> Vec<String> {
    body.get("accept_media")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn build_blob_uri(sha: &str, store_id: &str) -> String {
    let sid = store_id.trim();
    if sid.is_empty() || sid == "default" {
        format!("/api/blobs/{sha}")
    } else {
        format!("/api/blobs/{sha}?store={}", encode_query_component(sid))
    }
}

fn parse_and_validate_media(
    store: &Store,
    raw: &Value,
    accept_media: &[String],
    store_id: &str,
) -> Result<Vec<Part>, ApiErr> {
    let mut parts: Vec<Part> = Vec::new();

    if let Some(ps) = raw.get("parts").filter(|v| !v.is_null()) {
        let parsed: Vec<Part> = serde_json::from_value(ps.clone())
            .map_err(|e| ApiErr::bad(format!("invalid inbox response parts: {e}")))?;
        if !parsed.is_empty() && accept_media.is_empty() {
            return Err(ApiErr::bad("this input prompt does not accept media attachments"));
        }
        if parsed.len() > MAX_MEDIA_ATTACHMENTS {
            return Err(ApiErr::bad(format!(
                "too many media attachments (max {MAX_MEDIA_ATTACHMENTS})"
            )));
        }
        for part in &parsed {
            match part {
                Part::InlineData { mime_type, .. } | Part::FileUri { mime_type, .. }
                    if !mime_allowed(mime_type, accept_media) =>
                {
                    return Err(ApiErr::bad(format!(
                        "attachment mime_type '{mime_type}' is not allowed by accept_media"
                    )));
                }
                _ => {}
            }
        }
        parts.extend(parsed);
    }

    if let Some(ms) = raw.get("media").filter(|v| !v.is_null()) {
        let arr = ms
            .as_array()
            .ok_or_else(|| ApiErr::bad("invalid inbox response media: expected array"))?;
        if !arr.is_empty() && accept_media.is_empty() {
            return Err(ApiErr::bad("this input prompt does not accept media attachments"));
        }
        if parts.len() + arr.len() > MAX_MEDIA_ATTACHMENTS {
            return Err(ApiErr::bad(format!(
                "too many media attachments (max {MAX_MEDIA_ATTACHMENTS})"
            )));
        }
        for item in arr {
            let obj = item
                .as_object()
                .ok_or_else(|| ApiErr::bad("invalid media entry: expected object"))?;
            let raw_sha = obj
                .get("blob_sha256")
                .or_else(|| obj.get("sha256"))
                .or_else(|| obj.get("blob_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiErr::bad("invalid media entry: missing 64-hex blob_sha256")
                })?;
            let sha = validate_blob_id(raw_sha)?;
            let stored_mime = lookup_blob_mime(store, &sha)?
                .ok_or_else(|| ApiErr::bad(format!("referenced blob '{sha}' not found")))?;
            if let Some(claimed) = obj
                .get("mime_type")
                .or_else(|| obj.get("mime"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !mime_allowed(claimed, accept_media) {
                    return Err(ApiErr::bad(format!(
                        "attachment mime_type '{claimed}' is not allowed by accept_media"
                    )));
                }
            }
            if !mime_allowed(&stored_mime, accept_media) {
                return Err(ApiErr::bad(format!(
                    "stored blob mime_type '{stored_mime}' is not allowed by accept_media"
                )));
            }
            let uri = build_blob_uri(&sha, store_id);
            parts.push(Part::FileUri {
                mime_type: stored_mime,
                uri,
            });
        }
    }

    Ok(parts)
}

/// Resolves non-null `"value"` -> non-null `"data"` -> `"text"` -> explicit `"value": null`,
/// matching `CL-7A` (`parse_inbox_input_response`) so `"value": null` never shadows `"data"`/`"text"`.
fn extract_response_value(raw: &Value, schema: Option<&Value>) -> Result<Value, ApiErr> {
    let Some(obj) = raw.as_object() else {
        return Err(ApiErr::bad("inbox respond payload must be a JSON object"));
    };
    let val = if let Some(v) = obj.get("value").filter(|v| !v.is_null()) {
        v.clone()
    } else if let Some(d) = obj.get("data").filter(|v| !v.is_null()) {
        d.clone()
    } else if let Some(text) = obj.get("text").and_then(Value::as_str) {
        if should_parse_text_with_schema(schema) {
            parse_terminal_input_line(text, schema).map_err(ApiErr::bad)?
        } else {
            Value::String(text.to_string())
        }
    } else if obj.contains_key("value") {
        Value::Null
    } else {
        return Err(ApiErr::bad(
            "inbox response requires non-null value, data, or text (or status=\"cancelled\")",
        ));
    };

    if let Some(s) = schema {
        validate_json_schema(s, &val).map_err(|e| ApiErr::bad(format!("schema validation failed: {e}")))?;
    }
    Ok(val)
}

fn node_source_kind(node: &Node) -> &str {
    if node.has_tag("task") {
        "task"
    } else if node.has_tag(INBOX_KIND_DIGEST) {
        INBOX_KIND_DIGEST
    } else if node.has_tag(INBOX_NODE_KIND) {
        INBOX_NODE_KIND
    } else {
        node.tags.first().map(String::as_str).unwrap_or("")
    }
}

fn unified_item_kind(node: &Node) -> &str {
    if node.has_tag("task") {
        return INBOX_KIND_REVIEW_REQUEST;
    }
    if node.has_tag(INBOX_KIND_DIGEST) {
        return INBOX_KIND_DIGEST;
    }
    inbox_item_kind(&node.body)
}

fn unified_item_status(node: &Node) -> &str {
    if node.has_tag("task") {
        let st = node.body.get("status").and_then(Value::as_str).unwrap_or("").trim();
        if st.eq_ignore_ascii_case("in_review") {
            return "pending";
        }
        return "resolved";
    }
    inbox_item_status(&node.body)
}

fn summarize_inbox_node(node: &Node) -> Value {
    let b = &node.body;
    let is_task = node.has_tag("task");
    let kind = unified_item_kind(node);
    let status = unified_item_status(node);
    let blocked_kind =
        normalize_blocked_kind(b.get("blocked_kind").and_then(Value::as_str), kind);
    let default_agent = if is_task {
        b.get("owner")
            .or_else(|| b.get("agent"))
            .and_then(Value::as_str)
            .unwrap_or(&node.owner)
    } else {
        b.get("agent")
            .or_else(|| b.get("principal"))
            .and_then(Value::as_str)
            .unwrap_or(&node.owner)
    };
    let default_prompt = if is_task {
        b.get("description")
            .or_else(|| b.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("")
    } else {
        b.get("prompt")
            .or_else(|| b.get("summary"))
            .or_else(|| b.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    let latest_review = if is_task {
        b.get("reviews").and_then(Value::as_array).and_then(|a| a.last())
    } else {
        None
    };
    let verdict = b
        .get("verdict")
        .or_else(|| latest_review.and_then(|r| r.get("verdict")))
        .cloned()
        .unwrap_or(Value::Null);
    let comment = b
        .get("comment")
        .or_else(|| latest_review.and_then(|r| r.get("comment")))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "id": node.id,
        "node_version": node.version,
        "source_kind": node_source_kind(node),
        "kind": kind,
        "inbox_kind": kind,
        "blocked_kind": blocked_kind,
        "status": status,
        "agent": default_agent,
        "title": b.get("title").cloned().unwrap_or(Value::Null),
        "prompt": default_prompt,
        "summary": b.get("summary").cloned().unwrap_or(Value::Null),
        "target_ref": b.get("target_ref").cloned().unwrap_or(Value::Null),
        "source": b.get("source").cloned().unwrap_or(Value::Null),
        "input_schema": b.get("input_schema").cloned().unwrap_or(Value::Null),
        "accept_media": b.get("accept_media").cloned().unwrap_or(Value::Null),
        "timeout_ms": b.get("timeout_ms").cloned().unwrap_or(Value::Null),
        "scope": b.get("scope").cloned().unwrap_or(Value::Null),
        "tool": b.get("tool").cloned().unwrap_or(Value::Null),
        "reason": b.get("reason").cloned().unwrap_or(Value::Null),
        "choices": b.get("choices").cloned().unwrap_or(Value::Null),
        "reviewers": b.get("reviewers").cloned().unwrap_or(Value::Null),
        "reviews": b.get("reviews").cloned().unwrap_or(Value::Null),
        "required_approvals": b.get("required_approvals").cloned().unwrap_or(Value::Null),
        "verdict": verdict,
        "comment": comment,
        "response": b.get("response").cloned().unwrap_or(Value::Null),
        "responded_by": b.get("responded_by").or_else(|| b.get("resolved_by")).cloned().unwrap_or(Value::Null),
        "responded_ms": b.get("responded_ms").or_else(|| b.get("resolved_at")).cloned().unwrap_or(Value::Null),
        "updated_ms": node.updated_at,
    })
}

pub(crate) async fn handle_get_inbox(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    let status_filter = q
        .get("status")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty() && v != "all");
    let kind_filter = q
        .get("kind")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty() && v != "all");
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, MAX_INBOX_LIST_LIMIT);

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let mut nodes = target
            .store
            .node_query(NodeQuery {
                tags: vec![INBOX_NODE_KIND.into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let task_nodes = target
            .store
            .node_query(NodeQuery {
                tags: vec!["task".into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        for t in task_nodes {
            let st = t.body.get("status").and_then(Value::as_str).unwrap_or("").trim();
            let has_reviews =
                t.body.get("reviews").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
            if st.eq_ignore_ascii_case("in_review") || has_reviews {
                nodes.push(t);
            }
        }

        let digest_nodes = target
            .store
            .node_query(NodeQuery {
                tags: vec![INBOX_KIND_DIGEST.into()],
                limit: Some(200),
                ..Default::default()
            })
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        nodes.extend(digest_nodes);

        nodes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));

        let mut seen = BTreeSet::new();
        let mut pending_count = 0_usize;
        let mut pending_input_count = 0_usize;
        let mut pending_tool_access_count = 0_usize;
        let mut pending_review_count = 0_usize;
        let mut pending_digest_count = 0_usize;
        let mut items = Vec::new();
        for node in &nodes {
            if node.deleted || !seen.insert(node.id.clone()) {
                continue;
            }
            let st = unified_item_status(node);
            let kd = unified_item_kind(node);
            if st.eq_ignore_ascii_case("pending") {
                pending_count += 1;
                if kd.eq_ignore_ascii_case(INPUT_REQUEST_KIND) {
                    pending_input_count += 1;
                } else if kd.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST) {
                    pending_tool_access_count += 1;
                } else if kd.eq_ignore_ascii_case(INBOX_KIND_REVIEW_REQUEST) {
                    pending_review_count += 1;
                } else if kd.eq_ignore_ascii_case(INBOX_KIND_DIGEST) {
                    pending_digest_count += 1;
                }
            }
            if let Some(ref sf) = status_filter {
                if sf == "resolved" {
                    if st.eq_ignore_ascii_case("pending") {
                        continue;
                    }
                } else if !st.eq_ignore_ascii_case(sf) {
                    continue;
                }
            }
            if let Some(ref kf) = kind_filter {
                if !kd.eq_ignore_ascii_case(kf) {
                    continue;
                }
            }
            if items.len() < limit {
                items.push(summarize_inbox_node(node));
            }
        }

        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "pending_count": pending_count,
                "pending_input_count": pending_input_count,
                "by_kind": {
                    "input_request": pending_input_count,
                    "tool_access_request": pending_tool_access_count,
                    "review_request": pending_review_count,
                    "digest": pending_digest_count,
                },
                "count": items.len(),
                "items": items,
            }),
        ))
    })
    .await
}

fn map_services_inbox_err(msg: String) -> ApiErr {
    let lc = msg.to_ascii_lowercase();
    if lc.contains("only human callers") {
        ApiErr(StatusCode::FORBIDDEN, msg)
    } else if lc.contains("not found") {
        ApiErr::not_found(msg)
    } else if lc.contains("already") || lc.contains("not 'in_review'") || lc.contains("precondition") {
        ApiErr(StatusCode::CONFLICT, msg)
    } else {
        ApiErr::bad(msg)
    }
}

fn parse_aod_decision_payload(payload: &Value) -> Result<AoDDecision, ApiErr> {
    let raw = payload
        .get("decision")
        .or_else(|| payload.get("action"))
        .or_else(|| payload.get("value"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ApiErr::bad("tool_access_request requires decision ('allow_once'|'allow_session'|'amend'|'deny')")
        })?;
    let normalized = match raw.trim().to_ascii_lowercase().as_str() {
        "approve_once" => "allow_once",
        "approve_session" | "approve_workspace" | "approve" => "allow_session",
        _ => raw,
    };
    AoDDecision::parse(normalized).map_err(ApiErr::bad)
}

pub(crate) async fn handle_post_inbox_respond(
    State(s): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let inbox_id = validate_inbox_id(&raw_id)?;
    let payload = parse_req_json(&body, "inbox response")?;
    let sid = extract_store_id_param(&q, None)?;

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let caller = human_caller();
        if !caller.is_human() {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                "only human callers may respond to inbox input prompts".into(),
            ));
        }

        let node = target
            .store
            .node_get(&inbox_id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| {
                !n.deleted
                    && (n.has_tag(INBOX_NODE_KIND)
                        || n.has_tag("task")
                        || n.has_tag(INBOX_KIND_DIGEST))
            })
            .ok_or_else(|| ApiErr::not_found(format!("inbox item '{inbox_id}' not found")))?;

        let kind = unified_item_kind(&node);
        if kind.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST) {
            let decision = parse_aod_decision_payload(&payload)?;
            let amended_target = payload
                .get("amended_target")
                .or_else(|| payload.get("target"))
                .and_then(Value::as_str);
            let ttl_secs = payload.get("ttl_secs").and_then(Value::as_u64);
            let _res = resolve_tool_access_inbox_node(
                &target.store,
                &caller,
                &inbox_id,
                decision,
                amended_target,
                ttl_secs,
            )
            .map_err(map_services_inbox_err)?;
            let fresh = target
                .store
                .node_get(&inbox_id)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
                .ok_or_else(|| ApiErr::not_found(format!("inbox item '{inbox_id}' not found")))?;
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "item": summarize_inbox_node(&fresh),
                }),
            ));
        }

        if kind.eq_ignore_ascii_case(INBOX_KIND_REVIEW_REQUEST) {
            let verdict = payload
                .get("verdict")
                .or_else(|| payload.get("decision"))
                .or_else(|| payload.get("value"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiErr::bad("review_request requires verdict ('approve' or 'changes')")
                })?;
            let comment = payload
                .get("comment")
                .or_else(|| payload.get("text"))
                .and_then(Value::as_str);
            let fresh =
                resolve_review_inbox_node(&target.store, &caller, &inbox_id, verdict, comment)
                    .map_err(map_services_inbox_err)?;
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "item": summarize_inbox_node(&fresh),
                }),
            ));
        }

        if kind.eq_ignore_ascii_case(INBOX_KIND_DIGEST) {
            let action = payload
                .get("action")
                .or_else(|| payload.get("decision"))
                .or_else(|| payload.get("value"))
                .and_then(Value::as_str)
                .unwrap_or("acknowledge");
            let fresh = acknowledge_digest_inbox_node(&target.store, &caller, &inbox_id, action)
                .map_err(map_services_inbox_err)?;
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "item": summarize_inbox_node(&fresh),
                }),
            ));
        }

        if !kind.eq_ignore_ascii_case(INPUT_REQUEST_KIND) {
            return Err(ApiErr::bad(format!(
                "inbox item '{inbox_id}' has unsupported kind '{kind}'"
            )));
        }

        let cur_status = inbox_item_status(&node.body);
        if !cur_status.eq_ignore_ascii_case("pending") {
            return Err(ApiErr(
                StatusCode::CONFLICT,
                format!("inbox item '{inbox_id}' is already {cur_status}"),
            ));
        }

        let cancelled = is_cancelled_flag(&payload);
        let next_status = if cancelled { "cancelled" } else { "responded" };
        let schema = node
            .body
            .get("input_schema")
            .filter(|v| v.is_object());
        let accept_media = extract_accept_media(&node.body);

        let response_obj = if cancelled {
            json!({ "cancelled": true })
        } else {
            let value = extract_response_value(&payload, schema)?;
            let parts = parse_and_validate_media(
                &target.store,
                &payload,
                &accept_media,
                &target.store_id,
            )?;
            let mut obj = serde_json::Map::new();
            obj.insert("value".into(), value.clone());
            // Store attachments solely in canonical `parts` (CL-7A `parse_inbox_parts`
            // concatenates both `parts` and `media`, so emitting both would duplicate entries).
            obj.insert("parts".into(), serde_json::to_value(&parts).unwrap_or_else(|_| json!([])));
            if let Some(text) = payload.get("text").and_then(Value::as_str) {
                obj.insert("text".into(), Value::String(text.to_string()));
            } else if let Value::String(s) = &value {
                obj.insert("text".into(), Value::String(s.clone()));
            }
            Value::Object(obj)
        };

        let now = epoch_now_ms();
        let agent = node
            .body
            .get("agent")
            .or_else(|| node.body.get("principal"))
            .and_then(Value::as_str)
            .unwrap_or(&node.owner)
            .to_string();

        let mut updated_body = node.body.clone();
        if let Some(obj) = updated_body.as_object_mut() {
            obj.insert("status".into(), Value::String(next_status.into()));
            obj.insert("responded_by".into(), Value::String(caller.principal.clone()));
            obj.insert("responded_ms".into(), json!(now));
            obj.insert("response".into(), response_obj.clone());
        }

        let event_payload = json!({
            "node_id": inbox_id,
            "request_id": inbox_id,
            "status": next_status,
            "cancelled": cancelled,
            "responded_by": caller.principal,
            "responded_ms": now,
            "response": response_obj,
            "handles": [
                "role:human",
                format!("agent:{agent}"),
                format!("node:{inbox_id}")
            ],
        });

        let pre = [Precondition::NodeVersion {
            id: inbox_id.clone(),
            expected: node.version,
        }];
        let ops = [
            CommitOp::PutNode {
                id: Some(inbox_id.clone()),
                tags: node.tags.clone(),
                owner: node.owner.clone(),
                body: updated_body,
            },
            CommitOp::EmitEvent {
                kind: INPUT_RESPONDED_EVENT.into(),
                actor: caller.principal.clone(),
                target: inbox_id.clone(),
                payload: event_payload,
            },
        ];

        let commit_res = target.store.commit_as(&human_caller(), &pre, &ops).map_err(|e| match e {
            CommitError::PreconditionFailed(msg) => ApiErr(StatusCode::CONFLICT, msg),
            other => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        })?;

        let fresh = target
            .store
            .node_get(&inbox_id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| {
                ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "inbox node missing after commit".into())
            })?;

        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "head_seq": commit_res.head_seq,
                "item": summarize_inbox_node(&fresh),
            }),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_pattern_and_value_precedence() {
        assert!(mime_allowed("image/png", &["image/*".into()]));
        assert!(mime_allowed("image/png; charset=utf-8", &["image/png".into()]));
        assert!(!mime_allowed("application/pdf", &["image/*".into()]));
        assert!(mime_allowed("application/pdf", &["*/*".into()]));

        // Explicit "value": null must NOT shadow "text" or "data".
        let v_text = extract_response_value(&json!({"value": null, "text": "hello"}), None).ok();
        assert_eq!(v_text, Some(json!("hello")));
        let v_data = extract_response_value(
            &json!({"value": null, "data": {"ok": true}, "text": "ignored"}),
            None,
        )
        .ok();
        assert_eq!(v_data, Some(json!({"ok": true})));
        let v_explicit_null = extract_response_value(&json!({"value": null}), None).ok();
        assert_eq!(v_explicit_null, Some(Value::Null));

        // Multi-store blob URI scoping.
        let sha = "a".repeat(64);
        assert_eq!(build_blob_uri(&sha, "default"), format!("/api/blobs/{sha}"));
        assert_eq!(build_blob_uri(&sha, ""), format!("/api/blobs/{sha}"));
        assert_eq!(
            build_blob_uri(&sha, "team alpha"),
            format!("/api/blobs/{sha}?store=team%20alpha")
        );
    }
}
