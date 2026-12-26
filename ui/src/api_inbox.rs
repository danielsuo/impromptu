//! CAS-guarded Store Inbox API (`GET /api/inbox`, `POST /api/inbox/{id}/respond`)
//! implementing Track #7 (`CL-7B`): human responses to pending `input_request` Inbox nodes
//! with `Precondition::NodeVersion`, JSON Schema validation, `/api/blobs` `accept_media`
//! verification, and atomic `"input.responded"` event emission.

use crate::api::{project_waiting_on, resolve_ui_trusted_context, run_json_for_store};
use crate::api_blobs::validate_blob_id;
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::multistore::extract_store_id_param;
use crate::server::{parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_core::rpc::validate_json_schema;
use impromptu_turn::Part;
use impromptu_services::blobs::lookup_blob_mime_in_store;
use impromptu_services::elevations::{approve_elevation_with_config, drop_elevation, ElevationsConfig};
use impromptu_services::inbox::{
    acknowledge_digest_inbox_node, check_inbox_target_responder, inbox_subject_handle,
    normalize_blocked_kind, record_decision_override_audit, resolve_decision_inbox_node_scoped,
    resolve_input_inbox_node_scoped, resolve_review_inbox_node,
    resolve_task_linked_review_inbox_nodes, validate_decision_answer, AttentionReason,
    InboxItemKind, InboxItemStatus, InboxNode, InboxResponderScope, INBOX_KIND_DECISION_REQUEST,
    INBOX_KIND_DIGEST, INBOX_KIND_ELEVATION_REQUEST, INBOX_KIND_INPUT_REQUEST,
    INBOX_KIND_REVIEW_REQUEST, INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND,
};
use impromptu_services::policy::{normalize_net_grant_target, ResourceAction};
use impromptu_services::rbac::{Rbac, TenancyMode, TrustedContext};
use impromptu_services::tool_access::{
    is_tool_access_visible, resolve_tool_access_inbox_node_scoped, sanitize_aod_command,
    AoDDecision,
};
use impromptu_services::parse_terminal_input_line;
use impromptu_store::{
    epoch_now_ms, is_human_principal, Caller, CommitError, CommitOp, Handle, Node, NodeQuery,
    Precondition, Store, PERMISSION_DENIED_PREFIX,
};
use impromptu_swarm::edges::{EDGE_KIND_REVIEW_BY, EDGE_KIND_WORKING_ON};
use impromptu_tasks::{
    check_not_self_approver, has_tag, parse_node_handle, review_task_in_store, status_of_node,
    ReviewVerdict, TaskReviewReq, TAG_CANCELLED, TAG_SUPERSEDED, TAG_TASK,
};
use impromptu_swarm::{
    classify_human_attention, is_human_wait_tag,
    is_terminal_wait_status, list_active_waits, node_is_stalled, set_waiting_on_typed,
    target_from_waiting_tag, task_has_human_reviewer, AttentionReason as SwarmAttentionReason,
    SetWaitingOnReq, WaitingError, WAIT_REASON_CLEARED, WAIT_REASON_DECIDED,
};
use impromptu_tasks::engine::decide_task_in_store;
use impromptu_tasks::{TaskDecideAction, TaskDecideReq};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

pub(crate) const INPUT_REQUEST_KIND: &str = INBOX_KIND_INPUT_REQUEST;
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

pub(crate) fn inbox_item_status(body: &Value) -> &str {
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

fn from_swarm_attention(reason: SwarmAttentionReason) -> AttentionReason {
    match reason {
        SwarmAttentionReason::Decision => AttentionReason::Decision,
        SwarmAttentionReason::Review => AttentionReason::Review,
        SwarmAttentionReason::Triage => AttentionReason::Triage,
        SwarmAttentionReason::Stalled => AttentionReason::Stalled,
    }
}

fn task_has_open_decision(node: &Node) -> bool {
    effective_task_status(node).eq_ignore_ascii_case("needs_decision")
        || node.body.get("decision").is_some_and(Value::is_object)
        || node
            .body
            .get("needs_decision")
            .is_some_and(|v| v.as_bool() == Some(true) || v.is_object())
}

fn task_has_resolved_human_decision(node: &Node) -> bool {
    node.body
        .get("decision_history")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|entry| {
                entry
                    .get("decided_by")
                    .or_else(|| entry.get("resolved_by"))
                    .and_then(Value::as_str)
                    .is_none_or(|who| {
                        let t = who.trim();
                        t.is_empty() || is_human_principal(t) || t.eq_ignore_ascii_case("human")
                    })
            })
        })
}

fn task_has_human_review_by_edge(store: &Store, task_id: &str) -> bool {
    let outbound_human = store
        .edge_list_kind(Some(task_id), None, Some(EDGE_KIND_REVIEW_BY))
        .ok()
        .into_iter()
        .flatten()
        .any(|e| is_human_principal(&e.dst));
    if outbound_human {
        return true;
    }
    let dst = format!("node:{task_id}");
    store
        .edge_list_kind(None, Some(&dst), Some(EDGE_KIND_REVIEW_BY))
        .ok()
        .into_iter()
        .flatten()
        .any(|e| is_human_principal(&e.src))
}

fn reviews_have_human_verdict(reviews: Option<&[Value]>, body: &Value) -> bool {
    let check = |arr: &[Value]| {
        arr.iter().any(|r| {
            r.get("reviewer").and_then(Value::as_str).map(str::trim).is_some_and(|who| {
                is_human_principal(who)
                    || who.eq_ignore_ascii_case("human")
                    || who.eq_ignore_ascii_case("role:human")
            })
        })
    };
    reviews.is_some_and(check)
        || body.get("reviews").and_then(Value::as_array).is_some_and(|a| check(a))
}

fn reviews_have_human_approval(reviews: Option<&[Value]>, body: &Value) -> bool {
    let check = |arr: &[Value]| {
        let mut latest_human: Option<&str> = None;
        for r in arr {
            let is_human =
                r.get("reviewer").and_then(Value::as_str).map(str::trim).is_some_and(|who| {
                    is_human_principal(who)
                        || who.eq_ignore_ascii_case("human")
                        || who.eq_ignore_ascii_case("role:human")
                });
            if is_human {
                latest_human = r.get("verdict").and_then(Value::as_str).map(str::trim);
            }
        }
        latest_human.is_some_and(|v| v.eq_ignore_ascii_case("approve") || v.eq_ignore_ascii_case("approved"))
    };
    reviews.is_some_and(check)
        || body.get("reviews").and_then(Value::as_array).is_some_and(|a| check(a))
}

/// Computes the canonical 4-bucket [`AttentionReason`] for a pending human-attention `task`,
/// or `None` when the task is an autonomous agent/role handoff (e.g. `status:in_review` awaiting
/// only `role:reviewer` / `agent:*` with no human reviewer and no explicit stalled escalation).
fn pending_task_attention_reason(
    store: &Store,
    node: &Node,
    canonical_reviews: Option<&[Value]>,
) -> Option<AttentionReason> {
    if node.deleted {
        return None;
    }
    let st = effective_task_status(node);
    if is_terminal_wait_status(st) {
        return None;
    }
    if classify_human_attention(node) == Some(impromptu_swarm::AttentionReason::Stalled) {
        return Some(AttentionReason::Stalled);
    }
    if task_has_open_decision(node) {
        return Some(AttentionReason::Decision);
    }
    let has_human_wait = node.tags.iter().any(|t| is_human_wait_tag(t));
    if st.eq_ignore_ascii_case("in_review") {
        let human_reviewer =
            task_has_human_reviewer(node) || task_has_human_review_by_edge(store, &node.id);
        if has_human_wait {
            return classify_human_attention(node)
                .map(from_swarm_attention)
                .or(Some(AttentionReason::Review));
        }
        if human_reviewer && !reviews_have_human_approval(canonical_reviews, &node.body) {
            return Some(AttentionReason::Review);
        }
        return None;
    }
    if has_human_wait {
        return classify_human_attention(node).map(from_swarm_attention);
    }
    None
}

/// Canonical 4-bucket [`AttentionReason`] associated with any unified `Needs You` item.
fn item_attention_reason(node: &Node) -> AttentionReason {
    if node_is_stalled(node) {
        return AttentionReason::Stalled;
    }
    if let Ok(Some(explicit)) = AttentionReason::from_tags(&node.tags) {
        return explicit;
    }
    if let Some(reason) = node
        .body
        .get("attention_reason")
        .and_then(Value::as_str)
        .and_then(|s| AttentionReason::parse(s).ok())
    {
        return reason;
    }
    if node.has_tag(INBOX_KIND_DIGEST) {
        return AttentionReason::Triage;
    }
    if node.has_tag(INBOX_NODE_KIND) {
        return InboxItemKind::parse(inbox_item_kind(&node.body))
            .map(InboxItemKind::default_attention_reason)
            .unwrap_or(AttentionReason::Decision);
    }
    if node.has_tag("task") {
        if task_has_open_decision(node)
            || (!effective_task_status(node).eq_ignore_ascii_case("in_review")
                && task_has_resolved_human_decision(node)
                && !reviews_have_human_verdict(None, &node.body))
        {
            return AttentionReason::Decision;
        }
        if effective_task_status(node).eq_ignore_ascii_case("in_review")
            || reviews_have_human_verdict(None, &node.body)
        {
            return AttentionReason::Review;
        }
        return classify_human_attention(node)
            .map(from_swarm_attention)
            .unwrap_or(AttentionReason::Decision);
    }
    classify_human_attention(node)
        .map(from_swarm_attention)
        .unwrap_or(AttentionReason::Triage)
}

fn node_source_kind(node: &Node) -> &str {
    if node.has_tag("task") {
        "task"
    } else if node.has_tag(INBOX_KIND_DIGEST) {
        INBOX_KIND_DIGEST
    } else if node.has_tag(INBOX_NODE_KIND) {
        INBOX_NODE_KIND
    } else if node.has_tag("feedback") {
        "feedback"
    } else if node.has_tag("message") || node.has_tag("post") {
        "message"
    } else if node.has_tag("goal") {
        "goal"
    } else {
        node.tags
            .iter()
            .find(|t| !t.contains(':'))
            .map(String::as_str)
            .unwrap_or("")
    }
}

fn unified_item_kind(node: &Node) -> &str {
    if node.has_tag("task") {
        if node_is_stalled(node) {
            return "stalled";
        }
        if task_has_open_decision(node) {
            return INBOX_KIND_DECISION_REQUEST;
        }
        if effective_task_status(node).eq_ignore_ascii_case("in_review") {
            return INBOX_KIND_REVIEW_REQUEST;
        }
        return match classify_human_attention(node) {
            Some(SwarmAttentionReason::Decision) => INBOX_KIND_DECISION_REQUEST,
            Some(SwarmAttentionReason::Triage) => "triage",
            Some(SwarmAttentionReason::Stalled) => "stalled",
            Some(SwarmAttentionReason::Review) => INBOX_KIND_REVIEW_REQUEST,
            None if task_has_resolved_human_decision(node)
                && !reviews_have_human_verdict(None, &node.body) =>
            {
                INBOX_KIND_DECISION_REQUEST
            }
            None => INBOX_KIND_REVIEW_REQUEST,
        };
    }
    if node.has_tag(INBOX_KIND_DIGEST) {
        return INBOX_KIND_DIGEST;
    }
    if node.has_tag(INBOX_NODE_KIND) {
        return inbox_item_kind(&node.body);
    }
    match item_attention_reason(node) {
        AttentionReason::Decision => INBOX_KIND_DECISION_REQUEST,
        AttentionReason::Review => INBOX_KIND_REVIEW_REQUEST,
        AttentionReason::Triage => "triage",
        AttentionReason::Stalled => "stalled",
    }
}

fn effective_task_status(node: &Node) -> &str {
    node.tags
        .iter()
        .find_map(|t| t.strip_prefix("status:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            node.body
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("")
}

fn unified_item_status(node: &Node) -> &str {
    if node.has_tag("task") {
        let st = effective_task_status(node);
        if is_terminal_wait_status(st) {
            return "resolved";
        }
        if st.eq_ignore_ascii_case("in_review")
            || task_has_open_decision(node)
            || node_is_stalled(node)
            || node.tags.iter().any(|t| is_human_wait_tag(t))
        {
            return "pending";
        }
        return "resolved";
    }
    if node.has_tag(INBOX_NODE_KIND) || node.has_tag(INBOX_KIND_DIGEST) {
        return inbox_item_status(&node.body);
    }
    if classify_human_attention(node).is_some() {
        "pending"
    } else {
        "resolved"
    }
}

pub(crate) fn load_canonical_task_reviews(store: &Store) -> Result<HashMap<String, Vec<Value>>, String> {
    let review_nodes = store.node_query(NodeQuery {
        tags: vec!["review".into()],
        limit: Some(1000),
        ..Default::default()
    })?;
    let mut by_task: HashMap<String, Vec<(i64, String, Value)>> = HashMap::new();
    for rn in review_nodes {
        if rn.deleted {
            continue;
        }
        let Some(tid) = rn
            .body
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(verdict) = rn
            .body
            .get("verdict")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let reviewer = rn
            .body
            .get("reviewer")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&rn.owner);
        let comment = rn.body.get("comment").cloned().unwrap_or(Value::Null);
        let at = rn
            .body
            .get("created_ms")
            .and_then(Value::as_i64)
            .unwrap_or(rn.updated_at);
        by_task.entry(tid.to_string()).or_default().push((
            at,
            rn.id,
            json!({
                "reviewer": reviewer,
                "verdict": verdict,
                "comment": comment,
                "at": at,
            }),
        ));
    }
    Ok(by_task
        .into_iter()
        .map(|(tid, mut rows)| {
            rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            (tid, rows.into_iter().map(|(_, _, v)| v).collect())
        })
        .collect())
}

fn trimmed_str<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn actor_lookup_key(raw: &str) -> String {
    let t = raw.trim();
    t.strip_prefix("agent:").unwrap_or(t).to_string()
}

/// Lazily correlates `tool_access_request` nodes to `(task_id, task_title)` from `body.task_id`
/// or the requesting agent's newest active non-terminal `working_on` edge.
#[derive(Default)]
pub(crate) struct InboxTaskResolver {
    working_on: Option<HashMap<String, Vec<(i64, String)>>>,
    tasks: HashMap<String, Option<(Option<String>, bool)>>,
}

impl InboxTaskResolver {
    pub(crate) fn seed_task(&mut self, node: &Node) {
        if node.deleted || !has_tag(&node.tags, TAG_TASK) {
            return;
        }
        let active = !has_tag(&node.tags, TAG_SUPERSEDED)
            && !has_tag(&node.tags, TAG_CANCELLED)
            && !status_of_node(node).is_terminal()
            && !is_terminal_wait_status(effective_task_status(node));
        let title = trimmed_str(&node.body, "title").map(str::to_string);
        self.tasks.insert(node.id.clone(), Some((title, active)));
    }

    fn lookup_task(&mut self, store: &Store, id: &str) -> Option<(Option<String>, bool)> {
        if !self.tasks.contains_key(id) {
            match store.node_get(id).ok().flatten() {
                Some(n) if !n.deleted && has_tag(&n.tags, TAG_TASK) => self.seed_task(&n),
                _ => {
                    self.tasks.insert(id.to_string(), None);
                }
            }
        }
        self.tasks.get(id).cloned().flatten()
    }

    pub(crate) fn resolve(&mut self, store: &Store, node: &Node) -> (Option<String>, Option<String>) {
        if let Some(raw_tid) = trimmed_str(&node.body, "task_id") {
            let tid = parse_node_handle(raw_tid).unwrap_or(raw_tid).to_string();
            let title = self.lookup_task(store, &tid).and_then(|(t, _)| t);
            return (Some(tid), title);
        }
        let agent = trimmed_str(&node.body, "principal")
            .or_else(|| trimmed_str(&node.body, "agent"))
            .unwrap_or(node.owner.trim());
        let key = actor_lookup_key(agent);
        if key.is_empty() {
            return (None, None);
        }
        if self.working_on.is_none() {
            let mut map: HashMap<String, Vec<(i64, String)>> = HashMap::new();
            if let Ok(edges) = store.edge_list_by_kind(None, None, Some(EDGE_KIND_WORKING_ON)) {
                for e in edges {
                    let Some(tid) = parse_node_handle(&e.dst) else { continue };
                    let k = actor_lookup_key(&e.src);
                    if !k.is_empty() {
                        map.entry(k).or_default().push((e.created_at, tid.to_string()));
                    }
                }
            }
            for list in map.values_mut() {
                list.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            }
            self.working_on = Some(map);
        }
        let candidates = self.working_on.as_ref().and_then(|m| m.get(&key)).cloned();
        for (_, tid) in candidates.into_iter().flatten() {
            if let Some((title, true)) = self.lookup_task(store, &tid) {
                return (Some(tid), title);
            }
        }
        (None, None)
    }
}

/// Typed `tool_access_request` fields merged into `/api/inbox` and `/api/tasks` summaries.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct ToolAccessDetails {
    pub action: Option<String>,
    pub target: Option<String>,
    pub domain: Option<String>,
    pub command: Option<String>,
    pub ttl_secs: Option<u64>,
    pub decision: Option<String>,
    pub grant_kind: Option<String>,
    pub one_shot: Option<bool>,
    pub grant_id: Option<String>,
    pub expires_at: Option<i64>,
    pub task_id: Option<String>,
    pub task_title: Option<String>,
}

fn extract_tool_access_details(
    body: &Value,
    task_ref: Option<(Option<String>, Option<String>)>,
) -> ToolAccessDetails {
    let scope_net = trimmed_str(body, "scope").and_then(|s| {
        s.get(..4)
            .filter(|p| p.eq_ignore_ascii_case("net:"))
            .and_then(|_| s.get(4..))
            .map(str::trim)
            .filter(|r| !r.is_empty())
    });
    let raw_action = trimmed_str(body, "action").map(str::to_ascii_lowercase);
    let is_net = raw_action.as_deref() == Some(ResourceAction::Net.as_str()) || scope_net.is_some();
    let action = raw_action.or_else(|| is_net.then(|| ResourceAction::Net.as_str().to_string()));
    let target = trimmed_str(body, "target").map(str::to_string);
    let domain = if is_net {
        [scope_net, target.as_deref(), trimmed_str(body, "domain")]
            .into_iter()
            .flatten()
            .find_map(|raw| normalize_net_grant_target(raw).ok())
    } else {
        None
    };
    let (task_id, task_title) = task_ref.unwrap_or_else(|| {
        let tid = trimmed_str(body, "task_id")
            .map(|s| parse_node_handle(s).unwrap_or(s).to_string());
        let title = tid.as_ref().and_then(|_| trimmed_str(body, "task_title").map(str::to_string));
        (tid, title)
    });
    ToolAccessDetails {
        action,
        target,
        domain,
        command: sanitize_aod_command(body.get("command").and_then(Value::as_str)),
        ttl_secs: body.get("ttl_secs").and_then(Value::as_u64),
        decision: trimmed_str(body, "decision").map(str::to_string),
        grant_kind: trimmed_str(body, "grant_kind").map(str::to_string),
        one_shot: body.get("one_shot").and_then(Value::as_bool),
        grant_id: trimmed_str(body, "grant_id").map(str::to_string),
        expires_at: body.get("expires_at").and_then(Value::as_i64),
        task_id,
        task_title,
    }
}

pub(crate) fn is_pending_tool_access_node(node: &Node) -> bool {
    !node.deleted
        && node.has_tag(INBOX_NODE_KIND)
        && !has_tag(&node.tags, TAG_TASK)
        && inbox_item_kind(&node.body).eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST)
        && inbox_item_status(&node.body).eq_ignore_ascii_case(InboxItemStatus::Pending.as_str())
        && !node.tags.iter().any(|t| t.starts_with("status:") && t != "status:pending")
}

pub(crate) fn load_pending_tool_access_nodes(store: &Store) -> Result<Vec<Node>, String> {
    let exclude_tags = InboxItemStatus::ALL_STATUS_TAGS
        .iter()
        .copied()
        .filter(|t| *t != "status:pending")
        .map(str::to_string)
        .collect();
    let mut nodes = store.node_query(NodeQuery {
        tags: vec![INBOX_NODE_KIND.into()],
        exclude_tags,
        limit: Some(MAX_INBOX_LIST_LIMIT),
        ..Default::default()
    })?;
    nodes.retain(is_pending_tool_access_node);
    nodes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
    Ok(nodes)
}

pub(crate) fn summarize_inbox_node(node: &Node) -> Value {
    summarize_inbox_node_full(node, None, None, None, None)
}

pub(crate) fn summarize_tool_access_node(
    store: &Store,
    node: &Node,
    resolver: &mut InboxTaskResolver,
) -> Value {
    let task_ref = resolver.resolve(store, node);
    summarize_inbox_node_full(node, None, None, None, Some(task_ref))
}

fn summarize_inbox_node_with_reviews(node: &Node, canonical_reviews: Option<&[Value]>) -> Value {
    summarize_inbox_node_full(node, canonical_reviews, None, None, None)
}

fn summarize_inbox_node_full(
    node: &Node,
    canonical_reviews: Option<&[Value]>,
    attention_override: Option<AttentionReason>,
    subject_handle: Option<&Handle>,
    task_ref: Option<(Option<String>, Option<String>)>,
) -> Value {
    let b = &node.body;
    let is_task = node.has_tag("task");
    let kind = if is_task
        && canonical_reviews.is_some_and(|r| !r.is_empty())
        && unified_item_status(node) == "resolved"
    {
        INBOX_KIND_REVIEW_REQUEST
    } else {
        unified_item_kind(node)
    };
    let status = unified_item_status(node);
    let attention_reason = attention_override.unwrap_or_else(|| {
        if is_task && reviews_have_human_verdict(canonical_reviews, b) && status == "resolved" {
            AttentionReason::Review
        } else {
            item_attention_reason(node)
        }
    });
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
    let open_task_dec = is_task.then(|| b.get("decision")).flatten().filter(|v| v.is_object());
    let default_prompt = if let Some(dec) = open_task_dec {
        dec.get("question")
            .and_then(Value::as_str)
            .or_else(|| b.get("description").and_then(Value::as_str))
            .or_else(|| b.get("title").and_then(Value::as_str))
            .unwrap_or("")
    } else if is_task {
        b.get("description")
            .or_else(|| b.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("")
    } else {
        b.get("prompt")
            .or_else(|| b.get("summary"))
            .or_else(|| b.get("context"))
            .or_else(|| b.get("reason"))
            .or_else(|| b.get("content"))
            .or_else(|| b.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    let choices = open_task_dec
        .and_then(|d| d.get("choices").or_else(|| d.get("options")))
        .or_else(|| b.get("choices"))
        .or_else(|| b.get("options"))
        .cloned()
        .unwrap_or(Value::Null);
    let target_ref = b
        .get("target_ref")
        .cloned()
        .or_else(|| subject_handle.map(|h| Value::String(h.as_str())))
        .unwrap_or(Value::Null);
    let canonical_non_empty = canonical_reviews.filter(|r| !r.is_empty());
    let latest_review = if is_task {
        canonical_non_empty
            .and_then(|a| a.last())
            .or_else(|| b.get("reviews").and_then(Value::as_array).and_then(|a| a.last()))
    } else {
        None
    };
    let reviews_val = if is_task {
        canonical_non_empty
            .map(|r| Value::Array(r.to_vec()))
            .or_else(|| b.get("reviews").cloned())
            .unwrap_or(Value::Null)
    } else {
        b.get("reviews").cloned().unwrap_or(Value::Null)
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
    let responded_by = b
        .get("responded_by")
        .or_else(|| b.get("resolved_by"))
        .or_else(|| latest_review.and_then(|r| r.get("reviewer")))
        .cloned()
        .unwrap_or(Value::Null);
    let responded_ms = b
        .get("responded_ms")
        .or_else(|| b.get("resolved_at"))
        .or_else(|| latest_review.and_then(|r| r.get("at")))
        .cloned()
        .unwrap_or(Value::Null);
    let mut out = json!({
        "id": node.id,
        "node_version": node.version,
        "source_kind": node_source_kind(node),
        "kind": kind,
        "inbox_kind": kind,
        "blocked_kind": blocked_kind,
        "attention_reason": attention_reason.as_str(),
        "status": status,
        "agent": default_agent,
        "title": b.get("title").cloned().unwrap_or(Value::Null),
        "prompt": default_prompt,
        "summary": b.get("summary").cloned().unwrap_or(Value::Null),
        "target_ref": target_ref,
        "source": b.get("source").cloned().unwrap_or(Value::Null),
        "input_schema": b.get("input_schema").cloned().unwrap_or(Value::Null),
        "accept_media": b.get("accept_media").cloned().unwrap_or(Value::Null),
        "timeout_ms": b.get("timeout_ms").cloned().unwrap_or(Value::Null),
        "scope": b.get("scope").cloned().unwrap_or(Value::Null),
        "tool": b.get("tool").cloned().unwrap_or(Value::Null),
        "reason": b.get("reason").cloned().unwrap_or(Value::Null),
        "choices": choices,
        "reviewers": b.get("reviewers").cloned().unwrap_or(Value::Null),
        "reviews": reviews_val,
        "required_approvals": b.get("required_approvals").cloned().unwrap_or(Value::Null),
        "verdict": verdict,
        "comment": comment,
        "response": b.get("response").cloned().unwrap_or(Value::Null),
        "responded_by": responded_by,
        "responded_ms": responded_ms,
        "waiting_on": project_waiting_on(&node.tags),
        "updated_ms": node.updated_at,
    });
    if let Some(ot) = b.get("overridden_target").filter(|v| !v.is_null()) {
        out["overridden_target"] = ot.clone();
    }
    if kind.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST) {
        if let (Some(obj), Ok(Value::Object(extra))) = (
            out.as_object_mut(),
            serde_json::to_value(extract_tool_access_details(b, task_ref)),
        ) {
            obj.extend(extra);
        }
    }
    out
}

pub(crate) async fn handle_get_inbox(
    State(s): State<AppState>,
    method: axum::http::Method,
    headers: HeaderMap,
    auth: Option<axum::extract::Extension<crate::auth::AuthContext>>,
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
    let attention_filter = q
        .get("attention_reason")
        .or_else(|| q.get("attention"))
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty() && v != "all")
        .map(|raw| AttentionReason::parse(&raw).map_err(ApiErr::bad))
        .transpose()?;
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, MAX_INBOX_LIST_LIMIT);

    let viewer_p = resolve_http_caller(&headers)?.principal;
    let (st_s, kd_s, at_s, lm_s) = (status_filter.clone().unwrap_or_default(), kind_filter.clone().unwrap_or_default(), attention_filter.map(|a| format!("{a:?}")).unwrap_or_default(), limit.to_string());
    let qp = [("status", st_s.as_str()), ("kind", kd_s.as_str()), ("att", at_s.as_str()), ("limit", lm_s.as_str()), ("viewer", viewer_p.as_str())];
    let viewer = viewer_p.clone();
    crate::rev_table::serve_domain_params(&s, (&method, &headers, auth.as_ref().map(|e| &e.0)), (sid.as_deref(), "inbox", true, false), &qp, move |cfg, target| {
        let tenancy = Rbac::from_config_path(cfg.config_path.as_deref())
            .map_err(ApiErr::from)?
            .config
            .tenancy;
        let mut nodes = target
            .store
            .node_query(NodeQuery {
                tags: vec![INBOX_NODE_KIND.into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        nodes.retain(|n| {
            !inbox_item_kind(&n.body).eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST)
                || is_tool_access_visible(&target.store, n, &viewer, tenancy.as_ref())
        });

        // Track linked inbox IDs and `inbox_for` subject node IDs so a pending decision/input
        // `InboxNode` linked to a task/message/feedback never double-counts the same decision
        // item, while non-decision items (digest, review_request, tool_access_request,
        // elevation_request) never suppress an open decision on their subject node.
        let mut pending_inbox_ids = BTreeSet::new();
        let mut inbox_subjects: HashMap<String, Handle> = HashMap::new();
        let mut covered_decision_subjects = BTreeSet::new();
        for n in &nodes {
            if n.deleted {
                continue;
            }
            let is_pending = inbox_item_status(&n.body).eq_ignore_ascii_case("pending");
            let is_decision_cover = is_pending && is_decision_or_input_inbox_kind(inbox_item_kind(&n.body));
            if is_pending {
                pending_inbox_ids.insert(n.id.clone());
            }
            if let Ok(Some(subj)) = inbox_subject_handle(&target.store, &n.id) {
                if is_decision_cover {
                    if let Handle::Node(ref target_id) = subj {
                        covered_decision_subjects.insert(target_id.clone());
                    }
                }
                inbox_subjects.insert(n.id.clone(), subj);
            } else if is_decision_cover {
                if let Some(tr) = n
                    .body
                    .get("target_ref")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    covered_decision_subjects
                        .insert(tr.strip_prefix("node:").unwrap_or(tr).to_string());
                }
            }
        }

        let canonical_reviews = load_canonical_task_reviews(&target.store)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let mut task_pending_attention: HashMap<String, AttentionReason> = HashMap::new();
        let mut task_resolver = InboxTaskResolver::default();
        let task_nodes = target
            .store
            .node_query(NodeQuery {
                tags: vec!["task".into()],
                limit: Some(500),
                ..Default::default()
            })
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        for t in task_nodes {
            if t.deleted {
                continue;
            }
            task_resolver.seed_task(&t);
            let revs = canonical_reviews.get(&t.id).map(Vec::as_slice);
            if let Some(attn) = pending_task_attention_reason(&target.store, &t, revs) {
                let linked_inbox_pending = t
                    .body
                    .pointer("/decision/inbox_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|iid| pending_inbox_ids.contains(iid));
                if attn == AttentionReason::Decision
                    && (linked_inbox_pending || covered_decision_subjects.contains(&t.id))
                {
                    continue;
                }
                task_pending_attention.insert(t.id.clone(), attn);
                nodes.push(t);
            } else if reviews_have_human_verdict(revs, &t.body)
                || task_has_resolved_human_decision(&t)
            {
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
        nodes.extend(digest_nodes.into_iter().filter(|n| {
            !inbox_item_kind(&n.body).eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST)
        }));

        // Include any non-inbox, non-task Store nodes (e.g. feedback, thread/message, goal)
        // carrying an active human wait or explicit `attention:stalled` escalation.
        if let Ok(waits) = list_active_waits(&target.store) {
            for active in waits.items {
                let Some(active_attn) = active.attention_reason else {
                    continue;
                };
                if active_attn == SwarmAttentionReason::Decision
                    && covered_decision_subjects.contains(&active.node_id)
                {
                    continue;
                }
                if let Ok(Some(wnode)) = target.store.node_get(&active.node_id) {
                    if !wnode.deleted
                        && !wnode.has_tag(INBOX_NODE_KIND)
                        && !wnode.has_tag(INBOX_KIND_DIGEST)
                        && !wnode.has_tag("task")
                        && classify_human_attention(&wnode).is_some()
                    {
                        nodes.push(wnode);
                    }
                }
            }
        }

        nodes.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));

        let mut seen = BTreeSet::new();
        let mut pending_count = 0_usize;
        let mut pending_input_count = 0_usize;
        let mut pending_decision_req_count = 0_usize;
        let mut pending_tool_access_count = 0_usize;
        let mut pending_elevation_count = 0_usize;
        let mut pending_review_count = 0_usize;
        let mut pending_digest_count = 0_usize;
        let mut attn_decision = 0_usize;
        let mut attn_review = 0_usize;
        let mut attn_triage = 0_usize;
        let mut attn_stalled = 0_usize;
        let mut items = Vec::new();
        for node in &nodes {
            if node.deleted || !seen.insert(node.id.clone()) {
                continue;
            }
            let is_task = node.has_tag("task");
            let revs = is_task.then(|| canonical_reviews.get(&node.id).map(Vec::as_slice)).flatten();
            let task_attn = is_task.then(|| task_pending_attention.get(&node.id).copied()).flatten();
            let st = if is_task {
                if task_attn.is_some() {
                    "pending"
                } else {
                    "resolved"
                }
            } else {
                unified_item_status(node)
            };
            let kd = unified_item_kind(node);
            let attn = task_attn.unwrap_or_else(|| {
                if is_task && reviews_have_human_verdict(revs, &node.body) && st == "resolved" {
                    AttentionReason::Review
                } else {
                    item_attention_reason(node)
                }
            });
            if st.eq_ignore_ascii_case("pending") {
                pending_count += 1;
                match attn {
                    AttentionReason::Decision => attn_decision += 1,
                    AttentionReason::Review => attn_review += 1,
                    AttentionReason::Triage => attn_triage += 1,
                    AttentionReason::Stalled => attn_stalled += 1,
                }
                if kd.eq_ignore_ascii_case(INPUT_REQUEST_KIND) {
                    pending_input_count += 1;
                } else if kd.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST) {
                    pending_decision_req_count += 1;
                } else if kd.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST) {
                    pending_tool_access_count += 1;
                } else if kd.eq_ignore_ascii_case(INBOX_KIND_ELEVATION_REQUEST) {
                    pending_elevation_count += 1;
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
            if let Some(af) = attention_filter {
                if attn != af {
                    continue;
                }
            }
            if items.len() < limit {
                let task_ref = kd
                    .eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST)
                    .then(|| task_resolver.resolve(&target.store, node));
                let mut row = summarize_inbox_node_full(
                    node,
                    revs,
                    Some(attn),
                    inbox_subjects.get(&node.id),
                    task_ref,
                );
                if is_task {
                    if let Some(obj) = row.as_object_mut() {
                        obj.insert("status".into(), Value::String(st.into()));
                    }
                }
                items.push(row);
            }
        }

        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "pending_count": pending_count,
                "pending_input_count": pending_input_count,
                "by_attention": {
                    "decision": attn_decision,
                    "review": attn_review,
                    "triage": attn_triage,
                    "stalled": attn_stalled,
                },
                "by_kind": {
                    "input_request": pending_input_count,
                    "decision_request": pending_decision_req_count,
                    "tool_access_request": pending_tool_access_count,
                    "elevation_request": pending_elevation_count,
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

fn is_decision_or_input_inbox_kind(kind: &str) -> bool {
    kind.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST)
        || kind.eq_ignore_ascii_case(INBOX_KIND_INPUT_REQUEST)
}

fn resolve_elevation_trusted_context(
    cfg: &crate::ServerConfig,
    untrusted: bool,
    caller: &Caller,
    explicit_bare_human: bool,
) -> Result<TrustedContext, ApiErr> {
    let (_, tctx) = resolve_ui_trusted_context(cfg, untrusted, caller)?;
    if explicit_bare_human && tctx.acting_principal() != "human" {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            format!(
                "{PERMISSION_DENIED_PREFIX}unqualified 'x-impromptu-principal: human' cannot impersonate configured owner '{}'",
                tctx.acting_principal()
            ),
        ));
    }
    Ok(tctx)
}

fn map_services_inbox_err(msg: String) -> ApiErr {
    let lc = msg.to_ascii_lowercase();
    if msg.starts_with(PERMISSION_DENIED_PREFIX)
        || lc.starts_with(PERMISSION_DENIED_PREFIX)
        || lc.contains("permission denied")
        || lc.contains("only human callers")
        || lc.contains("self-approval forbidden")
    {
        ApiErr(StatusCode::FORBIDDEN, msg)
    } else if lc.contains("not found") {
        ApiErr::not_found(msg)
    } else if lc.contains("already")
        || lc.contains("not 'in_review'")
        || lc.contains("precondition")
        || lc.contains("cas conflict")
        || lc.contains("cas version conflict")
    {
        ApiErr(StatusCode::CONFLICT, msg)
    } else {
        ApiErr::bad(msg)
    }
}

pub(crate) fn parse_inbox_review_verdict(raw: &str) -> Result<ReviewVerdict, ApiErr> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" => Ok(ReviewVerdict::Approve),
        "changes" | "request_changes" | "reject" => Ok(ReviewVerdict::Changes),
        other => Err(ApiErr::bad(format!(
            "invalid review verdict '{other}' (expected 'approve' or 'changes')"
        ))),
    }
}

pub(crate) fn map_task_review_err(msg: String) -> ApiErr {
    let low = msg.to_ascii_lowercase();
    if msg.starts_with(PERMISSION_DENIED_PREFIX)
        || msg.starts_with("PermissionDenied:")
        || low.contains("self-approval forbidden")
        || low.contains("cannot self-approve")
    {
        ApiErr(StatusCode::FORBIDDEN, msg)
    } else if msg.starts_with("PreconditionFailed:")
        || msg.starts_with("IdempotencyConflict:")
        || msg.starts_with("Vetoed")
        || low.contains("vetoed")
    {
        ApiErr(StatusCode::CONFLICT, msg)
    } else if msg.starts_with("NotFound:") || low.contains("not found") {
        ApiErr::not_found(msg)
    } else if msg.starts_with("Validation:") {
        ApiErr::bad(msg)
    } else {
        ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg)
    }
}

/// Routes task review verdicts from `/api/inbox/:id/respond` through canonical
/// [`impromptu_tasks::review_task_in_store`] (zero duplicate quorum math, preserving task tags &
/// `node.owner`, enforcing self-approval veto, and recording canonical `review` nodes +
/// `approves`/`requests_changes` edges).
pub(crate) fn resolve_inbox_task_review(
    store: &Store,
    caller: &Caller,
    task: &Node,
    raw_verdict: &str,
    comment: Option<&str>,
) -> Result<Node, ApiErr> {
    let verdict = parse_inbox_review_verdict(raw_verdict)?;
    let cur_status = effective_task_status(task);
    if !cur_status.eq_ignore_ascii_case("in_review") {
        return Err(ApiErr(
            StatusCode::CONFLICT,
            format!("task '{}' is '{cur_status}', not 'in_review'", task.id),
        ));
    }
    if verdict == ReviewVerdict::Approve {
        check_not_self_approver(store, task, &caller.principal)
            .map_err(|msg| ApiErr(StatusCode::FORBIDDEN, msg))?;
    }
    let clean_comment = comment.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let rev_req = TaskReviewReq {
        task_id: task.id.clone(),
        verdict,
        comment: clean_comment.clone(),
        defect_class: None, store: None,
    };
    let outcome = review_task_in_store(store, caller, rev_req).map_err(map_task_review_err)?;
    let mut updated = outcome.node;
    // Clear the responding human's direct wait (and `role:human` once exiting `in_review`)
    // when `Swarm` after-commit hooks are not attached (no-op once already reconciled).
    let exited = !effective_task_status(&updated).eq_ignore_ascii_case("in_review");
    if exited && caller.is_human() {
        if let Err(e) = resolve_task_linked_review_inbox_nodes(
            store, caller, &updated.id, verdict.as_str(), clean_comment.as_deref(),
        ) { eprintln!("[ui] resolve_task_linked_review_inbox_nodes ({}): {e}", updated.id); }
    }
    let remove: Vec<String> = [Some(outcome.edge.src.as_str()), exited.then_some("role:human")]
        .into_iter()
        .flatten()
        .filter_map(|raw| impromptu_swarm::WaitTarget::parse(raw).ok())
        .filter(|wt| updated.has_tag(&wt.to_tag()))
        .map(|wt| wt.as_target_string())
        .collect();
    if !remove.is_empty() {
        let req = SetWaitingOnReq {
            node_id: updated.id.clone(),
            remove,
            reason: Some(impromptu_swarm::WAIT_REASON_REVIEWED.into()),
            expected_version: Some(updated.version),
            ..Default::default()
        };
        let _ = set_waiting_on_typed(store, caller, req);
        updated = store.node_get(&updated.id).ok().flatten().unwrap_or(updated);
    }
    Ok(updated)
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
    headers: HeaderMap,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            format!(
                "{PERMISSION_DENIED_PREFIX}untrusted_data provenance cannot respond to inbox prompts"
            ),
        ));
    }
    if !caller.is_human() {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "only human callers may respond to inbox input prompts".into(),
        ));
    }
    let explicit_bare_human = headers
        .get("x-impromptu-principal")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "human");
    let inbox_id = validate_inbox_id(&raw_id)?;
    let payload: Value = parse_req_json(&body, "inbox response")?;
    let sid = extract_store_id_param(&q, None)?;

    run_json_for_store(&s, sid.as_deref(), move |cfg, target| {
        let cfg_tenancy = Rbac::from_config_path(cfg.config_path.as_deref())
            .map_err(ApiErr::from)?
            .config
            .tenancy;
        let is_multi_user = matches!(cfg_tenancy, Some(TenancyMode::MultiUser { .. }))
            || impromptu_store::policy::is_multi_user_store(&target.store)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        if explicit_bare_human && is_multi_user {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                format!("{PERMISSION_DENIED_PREFIX}bare 'human' principal is forbidden on multi-user stores"),
            ));
        }
        let eff_tenancy = match cfg_tenancy.as_ref() {
            Some(TenancyMode::MultiUser { .. }) => cfg_tenancy.clone(),
            _ if is_multi_user => None,
            other => other.cloned().or_else(|| Some(TenancyMode::single_user("human:owner"))),
        };
        let override_target =
            payload.get("override_target").and_then(Value::as_bool) == Some(true);
        let node = target
            .store
            .node_get(&inbox_id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| {
                !n.deleted
                    && (n.has_tag(INBOX_NODE_KIND)
                        || n.has_tag("task")
                        || n.has_tag(INBOX_KIND_DIGEST)
                        || classify_human_attention(n).is_some())
            })
            .ok_or_else(|| ApiErr::not_found(format!("inbox item '{inbox_id}' not found")))?;

        let kind = unified_item_kind(&node).to_string();
        let wait_targets = human_wait_targets(&node);
        let scope = InboxResponderScope {
            wait_targets: &wait_targets,
            tenancy: eff_tenancy.as_ref(),
            override_target,
        };
        if kind.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST) {
            let overridden = check_inbox_target_responder(&target.store, &node, &caller, scope)
                .map_err(map_services_inbox_err)?;
            let cancelled = is_cancelled_flag(&payload);
            let answer = payload
                .get("answer")
                .or_else(|| payload.get("text"))
                .or_else(|| payload.get("decision"))
                .or_else(|| payload.get("value"))
                .and_then(Value::as_str);
            if node.has_tag(INBOX_NODE_KIND) {
                let fresh = resolve_decision_inbox_node_scoped(
                    &target.store, &caller, &inbox_id, answer, cancelled, scope,
                )
                .map_err(map_services_inbox_err)?;
                clear_resolved_inbox_subject_decision_wait(
                    &target.store,
                    &caller,
                    &inbox_id,
                    answer,
                    cancelled,
                );
                return Ok((
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "store_id": target.store_id,
                        "item": summarize_inbox_node(&fresh),
                    }),
                ));
            }
            if node.has_tag("task") && node.body.get("decision").is_some_and(Value::is_object) {
                let ans = answer
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ApiErr::bad("task decision_request requires non-empty answer or text")
                    })?;
                if let Some(iid) =
                    node.body.pointer("/decision/inbox_id").and_then(Value::as_str)
                {
                    validate_linked_inbox_answer_scoped(
                        &target.store, &caller, iid, ans, eff_tenancy.as_ref(), override_target,
                    )?;
                }
                let decide_req: TaskDecideReq = serde_json::from_value(json!({
                    "task_id": node.id,
                    "action": TaskDecideAction::Resolve,
                    "answer": ans,
                    "decision_id": payload.get("decision_id"),
                    "expected_version": payload.get("expected_version"),
                }))
                .map_err(|e| ApiErr::bad(format!("invalid decision response: {e}")))?;
                let resp = decide_task_in_store(&target.store, &caller, decide_req)
                    .map_err(map_services_inbox_err)?;
                if let Some(iid) = resp
                    .task
                    .decision_history
                    .last()
                    .and_then(|r| r.inbox_id.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = resolve_input_request_node_scoped(
                        &target.store, &caller, iid, ans, eff_tenancy.as_ref(), override_target,
                    );
                }
                if let Some(ref ot) = overridden {
                    record_decision_override_audit(&target.store, &caller, &inbox_id, ot)
                        .map_err(map_services_inbox_err)?;
                }
                let fresh = target
                    .store
                    .node_get(&inbox_id)
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
                    .ok_or_else(|| {
                        ApiErr::not_found(format!("inbox item '{inbox_id}' not found"))
                    })?;
                return Ok((
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "store_id": target.store_id,
                        "item": summarize_inbox_node(&fresh),
                    }),
                ));
            }
            let mut fresh =
                resolve_human_wait_node(&target.store, &caller, &node, Some(WAIT_REASON_DECIDED))?;
            if let Some(ref ot) = overridden {
                record_decision_override_audit(&target.store, &caller, &inbox_id, ot)
                    .map_err(map_services_inbox_err)?;
                fresh = target.store.node_get(&inbox_id).ok().flatten().unwrap_or(fresh);
            }
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "item": summarize_inbox_node(&fresh),
                }),
            ));
        }

        if kind.eq_ignore_ascii_case(INBOX_KIND_ELEVATION_REQUEST) && node.has_tag(INBOX_NODE_KIND)
        {
            let action = payload
                .get("decision")
                .or_else(|| payload.get("action"))
                .or_else(|| payload.get("value"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or_else(|| {
                    ApiErr::bad("elevation_request requires decision ('approve' or 'deny')")
                })?;
            let elevation_id = node
                .body
                .get("elevation_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ApiErr::bad(format!(
                        "elevation_request '{inbox_id}' missing elevation_id"
                    ))
                })?
                .to_string();
            let trusted =
                resolve_elevation_trusted_context(cfg, untrusted, &caller, explicit_bare_human)?;
            let now = epoch_now_ms();
            match action.as_str() {
                "approve" | "approved" | "allow" => {
                    let elev_cfg = ElevationsConfig::from_config_path(cfg.config_path.as_deref())
                        .map_err(ApiErr::from)?;
                    approve_elevation_with_config(&target.store, &trusted, &elevation_id, now, &elev_cfg)
                        .map_err(map_services_inbox_err)?;
                }
                "deny" | "denied" | "drop" | "dropped" | "reject" | "cancel" | "cancelled" => {
                    let reason = payload
                        .get("reason")
                        .or_else(|| payload.get("comment"))
                        .or_else(|| payload.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("denied via inbox");
                    drop_elevation(&target.store, &trusted, &elevation_id, reason, now)
                        .map_err(map_services_inbox_err)?;
                }
                other => {
                    return Err(ApiErr::bad(format!(
                        "invalid elevation decision '{other}' (expected 'approve' or 'deny')"
                    )));
                }
            }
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

        if matches!(kind.as_str(), "triage" | "stalled") && !node.has_tag(INBOX_NODE_KIND) {
            let reason = payload
                .get("reason")
                .or_else(|| payload.get("action"))
                .and_then(Value::as_str)
                .or(Some(WAIT_REASON_CLEARED));
            let fresh = resolve_human_wait_node(&target.store, &caller, &node, reason)?;
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "item": summarize_inbox_node(&fresh),
                }),
            ));
        }
        if kind.eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST) {
            if !is_tool_access_visible(&target.store, &node, &caller.principal, cfg_tenancy.as_ref()) {
                return Err(ApiErr::not_found(format!("inbox item '{inbox_id}' not found")));
            }
            let decision = parse_aod_decision_payload(&payload)?;
            let amended_target = (decision == AoDDecision::Amend)
                .then(|| {
                    payload
                        .get("amended_target")
                        .or_else(|| payload.get("target"))
                        .and_then(Value::as_str)
                })
                .flatten();
            let ttl_secs = payload
                .get("ttl_secs")
                .filter(|v| !v.is_null())
                .map(|v| {
                    v.as_u64()
                        .ok_or_else(|| ApiErr::bad("ttl_secs must be a non-negative integer"))
                })
                .transpose()?;
            let _res = resolve_tool_access_inbox_node_scoped(
                &target.store, &caller, &inbox_id, decision, amended_target, ttl_secs,
                cfg_tenancy.as_ref(),
            )
            .map_err(map_services_inbox_err)?;
            let fresh = target
                .store
                .node_get(&inbox_id)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
                .ok_or_else(|| ApiErr::not_found(format!("inbox item '{inbox_id}' not found")))?;
            let mut resolver = InboxTaskResolver::default();
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "item": summarize_tool_access_node(&target.store, &fresh, &mut resolver),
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
            let item = if node.has_tag("task") {
                let fresh =
                    resolve_inbox_task_review(&target.store, &caller, &node, verdict, comment)?;
                let reviews = load_canonical_task_reviews(&target.store)
                    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                summarize_inbox_node_with_reviews(
                    &fresh,
                    reviews.get(&fresh.id).map(Vec::as_slice),
                )
            } else {
                let fresh =
                    resolve_review_inbox_node(&target.store, &caller, &inbox_id, verdict, comment)
                        .map_err(map_services_inbox_err)?;
                summarize_inbox_node(&fresh)
            };
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "store_id": target.store_id,
                    "item": item,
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
        check_inbox_target_responder(&target.store, &node, &caller, scope)
            .map_err(map_services_inbox_err)?;

        let cancelled = is_cancelled_flag(&payload);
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

        let resp_text = response_obj.get("text").and_then(Value::as_str).map(str::to_string);
        let (commit_res, fresh) = resolve_input_inbox_node_scoped(
            &target.store, &caller, &node, cancelled, response_obj, scope,
        )
        .map_err(map_services_inbox_err)?;
        clear_resolved_inbox_subject_decision_wait(
            &target.store,
            &caller,
            &node.id,
            resp_text.as_deref(),
            cancelled,
        );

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

/// Pre-validates a linked Inbox item before mutating a task decision (`P1-3`):
/// verifies non-human caller guard (`403`), responder target scoping (`403`), supported kind
/// (`input_request`, `decision_request`, or `digest`), and `input_schema` conformance (`400`)
/// while `status == "pending"`.
pub(crate) fn validate_linked_inbox_answer(
    store: &Store,
    caller: &impromptu_store::Caller,
    inbox_id: &str,
    answer: &str,
) -> Result<(), ApiErr> {
    validate_linked_inbox_answer_scoped(store, caller, inbox_id, answer, None, false)
}

fn validate_linked_inbox_answer_scoped(
    store: &Store,
    caller: &impromptu_store::Caller,
    inbox_id: &str,
    answer: &str,
    tenancy: Option<&TenancyMode>,
    override_target: bool,
) -> Result<(), ApiErr> {
    let Some(node) = store
        .node_get(inbox_id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .filter(|n| !n.deleted)
    else {
        return Ok(());
    };
    if !inbox_item_status(&node.body).eq_ignore_ascii_case("pending") {
        return Ok(());
    }
    if node.has_tag(INBOX_KIND_DIGEST) {
        if !caller.is_human() {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                "only human callers may resolve decisions linked to pending inbox prompts".into(),
            ));
        }
        return Ok(());
    }
    if node.has_tag(INBOX_NODE_KIND) {
        if !caller.is_human() {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                "only human callers may resolve decisions linked to pending inbox prompts".into(),
            ));
        }
        let wait_targets = human_wait_targets(&node);
        let scope = InboxResponderScope { wait_targets: &wait_targets, tenancy, override_target };
        let kind = inbox_item_kind(&node.body);
        if kind.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST) {
            check_inbox_target_responder(store, &node, caller, scope).map_err(map_services_inbox_err)?;
            let inbox = InboxNode::from_node_compat(&node).map_err(ApiErr::bad)?;
            validate_decision_answer(&inbox, answer).map_err(ApiErr::bad)?;
            return Ok(());
        }
        if !kind.eq_ignore_ascii_case(INPUT_REQUEST_KIND) {
            return Err(ApiErr::bad(format!("inbox item '{inbox_id}' has unsupported kind '{kind}'")));
        }
        check_inbox_target_responder(store, &node, caller, scope).map_err(map_services_inbox_err)?;
        let schema = node.body.get("input_schema").filter(|v| v.is_object());
        let _ = extract_response_value(&json!({ "text": answer }), schema)?;
    }
    Ok(())
}

pub(crate) fn resolve_input_request_node_with_answer(
    store: &Store,
    caller: &impromptu_store::Caller,
    inbox_id: &str,
    answer: &str,
) -> Result<Value, ApiErr> {
    resolve_input_request_node_scoped(store, caller, inbox_id, answer, None, false)
}

fn resolve_input_request_node_scoped(
    store: &Store,
    caller: &impromptu_store::Caller,
    inbox_id: &str,
    answer: &str,
    tenancy: Option<&TenancyMode>,
    override_target: bool,
) -> Result<Value, ApiErr> {
    let node = store
        .node_get(inbox_id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .filter(|n| !n.deleted && n.has_tag(INBOX_NODE_KIND))
        .ok_or_else(|| ApiErr::not_found(format!("inbox item '{inbox_id}' not found")))?;
    let wait_targets = human_wait_targets(&node);
    let scope = InboxResponderScope { wait_targets: &wait_targets, tenancy, override_target };
    let kind = inbox_item_kind(&node.body);
    if kind.eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST) {
        let fresh = resolve_decision_inbox_node_scoped(store, caller, inbox_id, Some(answer), false, scope)
            .map_err(map_services_inbox_err)?;
        return Ok(summarize_inbox_node(&fresh));
    }
    if !kind.eq_ignore_ascii_case(INPUT_REQUEST_KIND) {
        return Err(ApiErr::bad(format!(
            "inbox item '{inbox_id}' has unsupported kind '{kind}'"
        )));
    }
    let schema = node.body.get("input_schema").filter(|v| v.is_object());
    let value = extract_response_value(&json!({ "text": answer }), schema)?;
    let response_obj = json!({ "value": value, "text": answer, "parts": [] });
    let (_, fresh) = resolve_input_inbox_node_scoped(store, caller, &node, false, response_obj, scope)
        .map_err(map_services_inbox_err)?;
    Ok(summarize_inbox_node(&fresh))
}

fn human_wait_targets(node: &Node) -> Vec<String> {
    node.tags
        .iter()
        .filter(|t| is_human_wait_tag(t))
        .map(|t| target_from_waiting_tag(t).to_string())
        .collect()
}

fn resolve_human_wait_node(
    store: &Store,
    caller: &Caller,
    node: &Node,
    reason: Option<&str>,
) -> Result<Node, ApiErr> {
    let removable = human_wait_targets(node);
    if removable.is_empty() {
        if node.has_tag(AttentionReason::Stalled.tag_str()) {
            store
                .commit_as(
                    caller,
                    &[Precondition::NodeVersion { id: node.id.clone(), expected: node.version }],
                    &[CommitOp::RemoveTags {
                        id: node.id.clone(),
                        tags: vec![AttentionReason::Stalled.to_tag()],
                        actor: caller.principal.clone(),
                    }],
                )
                .map_err(|e| match e {
                    CommitError::PreconditionFailed(m) => ApiErr(StatusCode::CONFLICT, m),
                    CommitError::PermissionDenied(m) => ApiErr(StatusCode::FORBIDDEN, m),
                    other => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
                })?;
            return store
                .node_get(&node.id)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
                .ok_or_else(|| ApiErr::not_found(format!("inbox item '{}' not found", node.id)));
        }
        return Err(ApiErr(
            StatusCode::CONFLICT,
            format!("item '{}' has no active human wait to resolve", node.id),
        ));
    }
    set_waiting_on_typed(
        store,
        caller,
        SetWaitingOnReq {
            node_id: node.id.clone(),
            remove: removable,
            reason: reason.map(str::to_string),
            expected_version: Some(node.version),
            ..Default::default()
        },
    )
    .map_err(|e| match e {
        WaitingError::NotFound(m) => ApiErr::not_found(m),
        WaitingError::Forbidden(m) => ApiErr(StatusCode::FORBIDDEN, m),
        WaitingError::Conflict(m) => ApiErr(StatusCode::CONFLICT, m),
        WaitingError::Invalid(m) => ApiErr::bad(m),
        WaitingError::Internal(m) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, m),
    })?;
    store
        .node_get(&node.id)
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| ApiErr::not_found(format!("inbox item '{}' not found", node.id)))
}

/// Clears a linked `inbox_for` subject node's human decision wait when its last pending decision
/// `InboxNode` resolves, preventing the subject from re-appearing as a stale duplicate in
/// `/api/inbox`.
fn clear_resolved_inbox_subject_decision_wait(
    store: &Store,
    caller: &Caller,
    inbox_id: &str,
    answer: Option<&str>,
    cancelled: bool,
) {
    let Ok(Some(Handle::Node(subject_id))) = inbox_subject_handle(store, inbox_id) else {
        return;
    };
    // Preserve the subject's human wait if another pending `inbox_for` item still covers it.
    if let Ok(incoming) = store.edges_typed::<impromptu_services::InboxSubjectEdge>(
        None,
        Some(&Handle::Node(subject_id.clone())),
    ) {
        let other_pending = incoming.iter().any(|e| {
            let id = e.src.strip_prefix("node:").unwrap_or(&e.src);
            id != inbox_id
                && store.node_get(id).ok().flatten().is_some_and(|n| {
                    !n.deleted
                        && (n.has_tag("status:pending")
                            || inbox_item_status(&n.body).eq_ignore_ascii_case("pending"))
                        && is_decision_or_input_inbox_kind(inbox_item_kind(&n.body))
                })
        });
        if other_pending {
            return;
        }
    }
    let Ok(Some(subject)) = store.node_get(&subject_id) else {
        return;
    };
    if !cancelled
        && subject.has_tag("task")
        && subject.body.pointer("/decision/inbox_id").and_then(Value::as_str) == Some(inbox_id)
    {
        if let Some(ans) = answer.map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(req) = serde_json::from_value::<TaskDecideReq>(json!({
                "task_id": subject.id,
                "action": TaskDecideAction::Resolve,
                "answer": ans,
            })) {
                let _ = decide_task_in_store(store, caller, req);
                return;
            }
        }
    }
    if classify_human_attention(&subject) == Some(impromptu_swarm::AttentionReason::Decision) {
        let reason = if cancelled { WAIT_REASON_CLEARED } else { WAIT_REASON_DECIDED };
        let _ = resolve_human_wait_node(store, caller, &subject, Some(reason));
    }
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

    #[test]
    fn map_services_inbox_err_maps_cas_and_permission_denied() {
        let cas = impromptu_store::backend::cas_conflict("node", "inbox_aod1", 1, 2);
        assert_eq!(map_services_inbox_err(cas).0, StatusCode::CONFLICT);
        assert_eq!(
            map_services_inbox_err("CAS version conflict on node".into()).0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            map_services_inbox_err("inbox node 'inbox_aod1' is already resolved".into()).0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            map_services_inbox_err(
                "permission denied: caller 'agent:w' cannot resolve tool_access inbox node".into()
            )
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            map_services_inbox_err("inbox node 'inbox_aod1' not found".into()).0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            map_services_inbox_err("invalid net target: '*'".into()).0,
            StatusCode::BAD_REQUEST
        );
        // Multi-byte scope prefix must not panic while extracting tool_access details.
        let d = extract_tool_access_details(&json!({"scope": "ééé:example.com"}), None);
        assert_eq!(d.domain, None);
    }
}
