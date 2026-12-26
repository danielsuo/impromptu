//! Proactive Learning & Lightbulb Idea Lifecycle HTTP API:
//! - `GET /api/friction` (merges silent `idea` Nodes committed by `Lightbulb` with async OOP
//!   `tape/diagnose_friction` insights and resolves `status:dismissed` / `status:promoted` state)
//! - `POST /api/friction/dismiss` (transitions `idea` Nodes between `status:dismissed` and
//!   `status:open` and records/removes a `dismissed_by` Edge)
//! - `POST /api/friction/crystallize` (promotes an `idea` Node to a `decision` Node with
//!   `status:promoted` and a `promoted_to` Edge, freeing its `AttentionCap` slot)

use crate::api::run_json_for_store;
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::{blocking, json_ok, parse_req_json, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_tape::traces_db_path_for_store;
use impromptu_store::{
    epoch_now_ms, normalize_fingerprint, CommitOp, Handle, Node, NodeQuery, Store,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const METHOD_TAPE_DIAGNOSE_FRICTION: &str = "tape/diagnose_friction";
const FRICTION_RPC_TIMEOUT: Duration = Duration::from_secs(5);
const KIND_DECISION: &str = "decision";
const KIND_IDEA: &str = "idea";
const IDEA_STATUS_OPEN: &str = "status:open";
const IDEA_STATUS_PROMOTED: &str = "status:promoted";
const IDEA_STATUS_DISMISSED: &str = "status:dismissed";
const EDGE_IDEA_PROMOTED_TO: &str = "promoted_to";
const EDGE_IDEA_DISMISSED_BY: &str = "dismissed_by";
const DEFAULT_IDEA_SCOPE: &str = "default";

fn stable_idea_key(prefix: &str, kind: &str, title: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b":");
    hasher.update(kind.trim().to_ascii_lowercase().as_bytes());
    hasher.update(b":");
    hasher.update(normalize_fingerprint(title).as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("{prefix}_{}", &digest[..16])
}

fn idea_node_id(key: &str) -> Result<String, String> {
    let trimmed = key.trim();
    if trimmed.is_empty()
        || trimmed.len() > 96
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("invalid idea key".into());
    }
    if trimmed.starts_with("idea_") {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("idea_{trimmed}"))
    }
}

fn empty_friction_report(agent_id: Option<&str>) -> Value {
    let mut map = serde_json::Map::new();
    if let Some(a) = agent_id {
        map.insert("agent_id".into(), Value::String(a.to_string()));
    }
    map.insert("turns_analyzed".into(), json!(0));
    map.insert("events_analyzed".into(), json!(0));
    map.insert("tape_nodes_analyzed".into(), json!(0));
    map.insert("skills_used_count".into(), json!(0));
    map.insert("friction_score".into(), json!(0));
    map.insert("signals".into(), json!([]));
    map.insert("suggestions".into(), json!([]));
    map.insert("tips".into(), json!([]));
    map.insert(
        "summary".into(),
        json!("No significant friction detected across 0 turn(s) and 0 event(s)."),
    );
    Value::Object(map)
}

fn parse_idea_id(key: &str) -> Result<String, ApiErr> {
    idea_node_id(key).map_err(ApiErr::bad)
}

fn idea_key_of(node: &Node) -> String {
    node.body
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| node.id.strip_prefix("idea_").unwrap_or(&node.id).to_string())
}

/// Builds replacement tags for an `idea` node, setting the single canonical `status_tag` while
/// preserving all existing non-`status:*` tags (and ensuring `"idea"` and `scope_tag` are present).
fn build_idea_tags(existing: Option<&Node>, status_tag: &str, scope_tag: &str) -> Vec<String> {
    let mut tags = vec![KIND_IDEA.to_string(), status_tag.to_string()];
    let mut has_scope = false;
    if let Some(node) = existing {
        for tag in &node.tags {
            if tag == KIND_IDEA || tag.starts_with("status:") {
                continue;
            }
            if tag.starts_with("scope:") {
                has_scope = true;
            }
            if !tags.contains(tag) {
                tags.push(tag.clone());
            }
        }
    }
    if !has_scope && !tags.iter().any(|t| t == scope_tag) {
        tags.push(scope_tag.to_string());
    }
    tags
}

fn idea_scope_tag(existing: Option<&Node>) -> String {
    if let Some(node) = existing {
        if let Some(tag) = node.tags.iter().find(|t| t.starts_with("scope:")) {
            return tag.clone();
        }
        if let Some(sc) = node.body.get("scope").and_then(Value::as_str).map(str::trim) {
            if !sc.is_empty() {
                return format!("scope:{sc}");
            }
        }
    }
    format!("scope:{DEFAULT_IDEA_SCOPE}")
}

fn is_resolved_idea(node: &Node) -> bool {
    node.has_tag(IDEA_STATUS_DISMISSED)
        || node.has_tag(IDEA_STATUS_PROMOTED)
        || node.has_tag("status:closed")
        || node.has_tag("status:done")
        || node.has_tag("status:rejected")
}

struct IdeaSnapshot {
    resolved_keys: HashSet<String>,
    open_ideas: Vec<Value>,
}

fn load_idea_snapshot(store: &Store, agent_filter: Option<&str>) -> Result<IdeaSnapshot, ApiErr> {
    let nodes = store
        .node_query(NodeQuery {
            tags: vec![KIND_IDEA.into()],
            limit: Some(500),
            ..Default::default()
        })
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut resolved_keys = HashSet::new();
    let mut open_ideas = Vec::new();
    for n in nodes {
        if n.deleted {
            continue;
        }
        let key = idea_key_of(&n);
        if is_resolved_idea(&n) {
            resolved_keys.insert(key);
            continue;
        }
        if let Some(agent) = agent_filter {
            if let Some(na) = n.body.get("agent_id").and_then(Value::as_str) {
                if !na.is_empty() && na != agent {
                    continue;
                }
            }
        }
        let title = n
            .body
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        let kind = n
            .body
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("guardrail");
        let rationale = n
            .body
            .get("rationale")
            .or_else(|| n.body.get("summary"))
            .and_then(Value::as_str)
            .unwrap_or(&title);
        let action_hint = n
            .body
            .get("action_hint")
            .and_then(Value::as_str)
            .unwrap_or("");
        let confidence = n
            .body
            .get("confidence")
            .and_then(Value::as_u64)
            .unwrap_or(70);
        let signal_kinds = n
            .body
            .get("signal_kinds")
            .cloned()
            .unwrap_or_else(|| json!([]));
        open_ideas.push(json!({
            "idea_id": n.id,
            "key": key,
            "kind": kind,
            "title": title,
            "rationale": rationale,
            "action_hint": action_hint,
            "confidence": confidence,
            "signal_kinds": signal_kinds,
            "dismissed": false,
        }));
    }
    Ok(IdeaSnapshot {
        resolved_keys,
        open_ideas,
    })
}

fn annotate_and_count(
    report: &mut Value,
    snapshot: &IdeaSnapshot,
    include_dismissed: bool,
) -> (usize, usize) {
    let mut active_count = 0usize;
    let mut dismissed_count = 0usize;
    let mut seen_keys = HashSet::new();

    for (field, prefix, kind_field) in [
        ("suggestions", "suggestion", "kind"),
        ("tips", "tip", "category"),
    ] {
        if let Some(arr) = report.get_mut(field).and_then(Value::as_array_mut) {
            let mut kept = Vec::with_capacity(arr.len());
            for mut item in arr.drain(..) {
                let kind = item
                    .get(kind_field)
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let title = item.get("title").and_then(Value::as_str).unwrap_or("");
                let key = item
                    .get("key")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| stable_idea_key(prefix, kind, title));
                let is_dismissed = snapshot.resolved_keys.contains(&key);
                seen_keys.insert(key.clone());
                if let Some(obj) = item.as_object_mut() {
                    if let Ok(iid) = idea_node_id(&key) {
                        obj.entry("idea_id".to_string())
                            .or_insert_with(|| Value::String(iid));
                    }
                    obj.insert("key".into(), Value::String(key));
                    obj.insert("dismissed".into(), Value::Bool(is_dismissed));
                }
                if is_dismissed {
                    dismissed_count += 1;
                    if include_dismissed {
                        kept.push(item);
                    }
                } else {
                    active_count += 1;
                    kept.push(item);
                }
            }
            *arr = kept;
        }
    }
    for idea in &snapshot.open_ideas {
        if let Some(k) = idea.get("key").and_then(Value::as_str) {
            if seen_keys.insert(k.to_string()) {
                let target_field = if k.starts_with("tip_") {
                    "tips"
                } else {
                    "suggestions"
                };
                if let Some(arr) = report.get_mut(target_field).and_then(Value::as_array_mut) {
                    active_count += 1;
                    arr.push(idea.clone());
                }
            }
        }
    }
    (active_count, dismissed_count)
}

pub(crate) async fn handle_get_friction(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let agent_id = q
        .get("agent_id")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(500)
        .clamp(1, 5000);
    let max_suggestions = q
        .get("max_suggestions")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(5)
        .clamp(1, 10);
    let max_tips = q
        .get("max_tips")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(3)
        .clamp(1, 6);
    let min_confidence = q
        .get("min_confidence")
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(55)
        .min(100);
    let include_dismissed = q
        .get("include_dismissed")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);

    let store_path = target.store_path.clone();
    let has_traces = traces_db_path_for_store(&store_path).is_file();

    let (mut report, rpc_available) = if !has_traces {
        (empty_friction_report(agent_id.as_deref()), true)
    } else {
        let params = json!({
            "agent_id": agent_id,
            "store_path": impromptu_store::redact_store_path(&store_path),
            "limit": limit,
            "max_suggestions": max_suggestions,
            "max_tips": max_tips,
            "min_confidence": min_confidence,
        });
        match s
            .plugin_host
            .call_rpc(
                "tape",
                METHOD_TAPE_DIAGNOSE_FRICTION,
                params,
                Some(FRICTION_RPC_TIMEOUT),
            )
            .await
        {
            Ok(val) => (val, true),
            Err(err) => {
                eprintln!(
                    "[ui/api_friction] tape/diagnose_friction RPC unavailable for {}: {}",
                    target.store_id, err
                );
                (empty_friction_report(agent_id.as_deref()), false)
            }
        }
    };

    let store = target.store.clone();
    let agent_filter = agent_id.clone();
    let snapshot = blocking(move || load_idea_snapshot(&store, agent_filter.as_deref())).await?;
    let (active_count, dismissed_count) =
        annotate_and_count(&mut report, &snapshot, include_dismissed);
    let mut dismissed_keys: Vec<String> = snapshot.resolved_keys.into_iter().collect();
    dismissed_keys.sort();

    Ok(json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "store_id": target.store_id,
            "rpc_available": rpc_available,
            "active_count": active_count,
            "dismissed_count": dismissed_count,
            "dismissed_keys": dismissed_keys,
            "report": report,
        }),
    ))
}

#[derive(Debug, Deserialize)]
struct FrictionDismissReq {
    key: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    undismiss: bool,
}

pub(crate) async fn handle_post_friction_dismiss(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let val = parse_req_json(&body, "friction dismiss")?;
    let sid = extract_store_id_param(&q, Some(&val))?;
    let req: FrictionDismissReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid friction dismiss JSON: {e}")))?;
    let key = req.key.trim().to_string();
    let node_id = parse_idea_id(&key)?;

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let now_ms = epoch_now_ms();
        let dismissed = !req.undismiss;
        let caller = impromptu_store::human_caller();
        let existing = target
            .store
            .node_get(&node_id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .filter(|n| !n.deleted);
        let scope_tag = idea_scope_tag(existing.as_ref());
        let status_tag = if dismissed {
            IDEA_STATUS_DISMISSED
        } else {
            IDEA_STATUS_OPEN
        };
        let mut idea_body = existing
            .as_ref()
            .and_then(|n| n.body.as_object().cloned())
            .unwrap_or_default();
        let kind_val = req
            .kind
            .or_else(|| {
                idea_body
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "insight".into());
        let title_val = req
            .title
            .or_else(|| {
                idea_body
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        let fp = if title_val.trim().is_empty() {
            normalize_fingerprint(&key)
        } else {
            normalize_fingerprint(&format!("{kind_val} {title_val}"))
        };
        idea_body.insert("key".into(), Value::String(key.clone()));
        idea_body.insert("fingerprint".into(), Value::String(fp));
        idea_body.insert("kind".into(), Value::String(kind_val));
        idea_body.insert("title".into(), Value::String(title_val));
        idea_body.insert(
            "reason".into(),
            Value::String(req.reason.unwrap_or_default()),
        );
        idea_body.insert("updated_ms".into(), json!(now_ms));

        let caller_handle = Handle::parse(&caller.principal)
            .unwrap_or_else(|_| Handle::Node(caller.principal.clone()));
        let edge_op = if dismissed {
            CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: node_id.clone(),
                dst: caller_handle,
                kind: Some(EDGE_IDEA_DISMISSED_BY.into()),
            }
        } else {
            CommitOp::DeleteEdge {
                actor: caller.principal.clone(),
                src: node_id.clone(),
                dst: caller_handle,
                kind: Some(EDGE_IDEA_DISMISSED_BY.into()),
            }
        };

        let tags = build_idea_tags(existing.as_ref(), status_tag, &scope_tag);
        let owner = existing
            .as_ref()
            .map(|n| n.owner.as_str())
            .filter(|o| !o.trim().is_empty())
            .unwrap_or(caller.principal.as_str())
            .to_string();

        target
            .store
            .commit_as(
                &caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(node_id.clone()),
                        tags,
                        owner,
                        body: Value::Object(idea_body),
                    },
                    edge_op,
                ],
            )
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "node_id": node_id,
                "key": key,
                "status": status_tag.strip_prefix("status:").unwrap_or(status_tag),
                "dismissed": dismissed,
            }),
        ))
    })
    .await
}

#[derive(Debug, Deserialize)]
struct FrictionCrystallizeReq {
    title: String,
    rationale: String,
    #[serde(default)]
    action_hint: Option<String>,
    #[serde(default)]
    suggestion_kind: Option<String>,
    #[serde(default)]
    signal_kinds: Vec<String>,
    #[serde(default)]
    dismiss_key: Option<String>,
}

pub(crate) async fn handle_post_friction_crystallize(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let val = parse_req_json(&body, "friction crystallize")?;
    let sid = extract_store_id_param(&q, Some(&val))?;
    let req: FrictionCrystallizeReq = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid friction crystallize JSON: {e}")))?;

    let title = req.title.trim().to_string();
    let rationale = req.rationale.trim().to_string();
    if title.is_empty() || title.len() > 240 {
        return Err(ApiErr::bad("crystallize requires non-empty title (<= 240 chars)"));
    }
    if rationale.is_empty() || rationale.len() > 4000 {
        return Err(ApiErr::bad(
            "crystallize requires non-empty rationale (<= 4000 chars)",
        ));
    }
    let promote_pair = req
        .dismiss_key
        .as_deref()
        .map(|k| Ok::<(String, String), ApiErr>((k.trim().to_string(), parse_idea_id(k)?)))
        .transpose()?;

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let now_ms = epoch_now_ms();
        let action_hint = req.action_hint.unwrap_or_default();
        let suggestion_kind = req.suggestion_kind.unwrap_or_else(|| "decision".into());
        let decision_body = json!({
            "title": title,
            "summary": rationale,
            "rationale": rationale,
            "action_hint": action_hint,
            "suggestion_kind": suggestion_kind,
            "signal_kinds": req.signal_kinds,
            "source": "friction_diagnosis",
            "created_ms": now_ms,
        });

        // Combine the `decision` node, promoted `idea` status transition, `promoted_to` edge,
        // and `decision.created` event into a single atomic `commit_as` transaction, preserving
        // all existing non-`status:*` tags and `owner` on the promoted `idea` node.
        let caller = impromptu_store::human_caller();
        let decision_id = impromptu_store::next_node_id(now_ms);
        let mut ops = vec![CommitOp::PutNode {
            id: Some(decision_id.clone()),
            tags: vec![KIND_DECISION.into()],
            owner: caller.principal.clone(),
            body: decision_body,
        }];
        let mut promoted_idea_id = None;
        if let Some((ref ikey, ref idea_id)) = promote_pair {
            let existing = target
                .store
                .node_get(idea_id)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
                .filter(|n| !n.deleted);
            let scope_tag = idea_scope_tag(existing.as_ref());
            let idea_tags = build_idea_tags(existing.as_ref(), IDEA_STATUS_PROMOTED, &scope_tag);
            let idea_owner = existing
                .as_ref()
                .map(|n| n.owner.as_str())
                .filter(|o| !o.trim().is_empty())
                .unwrap_or(caller.principal.as_str())
                .to_string();
            let mut idea_body = existing
                .as_ref()
                .and_then(|n| n.body.as_object().cloned())
                .unwrap_or_default();
            idea_body.insert("key".into(), Value::String(ikey.clone()));
            idea_body.insert(
                "fingerprint".into(),
                Value::String(normalize_fingerprint(&format!("{suggestion_kind} {title}"))),
            );
            idea_body.insert("kind".into(), Value::String(suggestion_kind));
            idea_body.insert("title".into(), Value::String(title.clone()));
            idea_body.insert("rationale".into(), Value::String(rationale));
            idea_body.insert("promoted_to".into(), Value::String(decision_id.clone()));
            idea_body.insert("updated_ms".into(), json!(now_ms));

            ops.push(CommitOp::PutNode {
                id: Some(idea_id.clone()),
                tags: idea_tags,
                owner: idea_owner,
                body: Value::Object(idea_body),
            });
            ops.push(CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: idea_id.clone(),
                dst: Handle::Node(decision_id.clone()),
                kind: Some(EDGE_IDEA_PROMOTED_TO.into()),
            });
            promoted_idea_id = Some(idea_id.clone());
        }

        ops.push(CommitOp::EmitEvent {
            kind: "decision.created".into(),
            actor: caller.principal.clone(),
            target: format!("node:{decision_id}"),
            payload: json!({
                "node_id": decision_id,
                "idea_id": promoted_idea_id,
                "title": title,
                "source": "friction_diagnosis",
            }),
        });

        let res = target
            .store
            .commit_as(&caller, &[], &ops)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let decision_node = res
            .nodes
            .into_iter()
            .find(|n| n.id == decision_id)
            .ok_or_else(|| {
                ApiErr(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "missing decision node".into(),
                )
            })?;

        Ok((
            StatusCode::CREATED,
            json!({
                "ok": true,
                "store_id": target.store_id,
                "node": decision_node,
                "idea_id": promoted_idea_id,
                "dismissed_key": promote_pair.map(|(k, _)| k),
            }),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_key_is_deterministic_and_valid_idea_node_id() {
        let k1 = stable_idea_key("suggestion", "decision", "Pin model routing");
        let k2 = stable_idea_key("suggestion", "decision", "  pin model routing ");
        assert_eq!(k1, k2);
        assert!(parse_idea_id(&k1).is_ok());
        assert!(parse_idea_id("../bad").is_err());
    }
}
