//! Hermetic Store wire-contract fixtures for `inbox` `decision_request` nodes
//! and `store_members` rows, keeping `packages/computer` tests free of sibling
//! `impromptu_services` dependencies.

use impromptu_core::state::{
    canonical_caller_principal, normalize_tags, validate_non_empty, Caller, ColSpec, ColType,
    CommitMeta, CommitOp, CommitPrivilege, CommitProvenance, Node, Precondition, SqlVal, TableSpec,
};
use impromptu_store::backend::{resolve_store_members_caller_auth, store_members_is_populated};
use impromptu_store::policy::is_multi_user_store;
use impromptu_store::{Store, PERMISSION_DENIED_PREFIX};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

const DECISION_REQUESTED_EVENT: &str = "decision.requested";
pub const DECISION_RESOLVED_EVENT: &str = "decision.resolved";
const REVOKED_ACTOR_TAGS: &[&str] =
    &["disabled", "status:suspended", "role:revoked", "rbac:denied"];

static NEXT_DECISION_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct DecisionInboxReq {
    pub question: String,
    pub title: Option<String>,
    pub context: Option<String>,
    pub options: Vec<String>,
    pub requested_by: String,
    pub target_handles: Vec<String>,
    pub metadata: Option<Value>,
}

pub fn create_decision_inbox_node(
    store: &Store,
    req: DecisionInboxReq,
) -> Result<(String, u64), String> {
    let question = validate_non_empty("decision question", &req.question)?.to_string();
    let requested_by =
        canonical_caller_principal(validate_non_empty("decision requested_by", &req.requested_by)?)?;
    let id = format!(
        "inbox_decision_{}",
        NEXT_DECISION_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let created_at = store.now_ms();
    let explicit_handles = req.target_handles.clone();
    let handles = if req.target_handles.is_empty() {
        vec!["role:human".to_string(), requested_by.clone()]
    } else {
        req.target_handles
    };

    let mut body = Map::new();
    body.insert("inbox_kind".into(), json!("decision_request"));
    body.insert("status".into(), json!("pending"));
    body.insert("attention_reason".into(), json!("decision"));
    body.insert("blocked_kind".into(), json!("decision_request"));
    body.insert("request_id".into(), json!(id));
    body.insert("decision_kind".into(), json!("choice"));
    body.insert("prompt".into(), json!(question));
    body.insert("principal".into(), json!(requested_by));
    body.insert("requested_by".into(), json!(requested_by));
    body.insert("created_at".into(), json!(created_at));
    if !req.options.is_empty() {
        body.insert("options".into(), json!(req.options));
    }
    if let Some(t) = req.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        body.insert("title".into(), json!(t));
    }
    if let Some(c) = req
        .context
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body.insert("context".into(), json!(c));
    }
    if let Some(m) = req.metadata.filter(|v| !v.is_null()) {
        body.insert("metadata".into(), m);
    }
    if !explicit_handles.is_empty() {
        body.insert("handles".into(), json!(explicit_handles));
    }

    let mut ev_payload = body.clone();
    ev_payload.entry("node_id").or_insert_with(|| json!(id));
    if !handles.is_empty() && !ev_payload.contains_key("handles") {
        let mut hs = handles;
        let node_h = format!("node:{id}");
        if !hs.iter().any(|h| h == &node_h) {
            hs.push(node_h);
        }
        ev_payload.insert("handles".into(), json!(hs));
    }

    let tags = normalize_tags(&[
        "inbox".to_string(),
        "status:pending".to_string(),
        "attention:decision".to_string(),
    ])?;
    let pre = [Precondition::NodeVersion {
        id: id.clone(),
        expected: 0,
    }];
    let ops = [
        CommitOp::PutNode {
            id: Some(id.clone()),
            tags,
            owner: requested_by.clone(),
            body: Value::Object(body),
        },
        CommitOp::EmitEvent {
            kind: DECISION_REQUESTED_EVENT.into(),
            actor: requested_by.clone(),
            target: id.clone(),
            payload: Value::Object(ev_payload),
        },
    ];
    let res = store
        .commit_as(&Caller::new(&requested_by), &pre, &ops)
        .map_err(String::from)?;
    Ok((id, res.head_seq))
}

fn is_active_owner(store: &Store, has_members: bool, principal: &str) -> Result<bool, String> {
    let actor_node = store.node_get(principal)?.filter(|n| !n.deleted);
    if actor_node
        .as_ref()
        .is_some_and(|n| REVOKED_ACTOR_TAGS.iter().any(|t| n.has_tag(t)))
    {
        return Ok(false);
    }
    if let Some(auth) = resolve_store_members_caller_auth(store.backend().as_ref(), principal)? {
        return Ok(auth.multi_user
            && auth.privilege == CommitPrivilege::Owner
            && auth.provenance == Some(CommitProvenance::Directive));
    }
    if has_members {
        return Ok(false);
    }
    Ok(actor_node.is_some_and(|n| n.has_tag("role:owner")))
}

pub fn resolve_decision_inbox_node(
    store: &Store,
    caller: &Caller,
    node_id: &str,
    answer: Option<&str>,
    cancelled: bool,
) -> Result<Node, String> {
    if !caller.is_human() {
        return Err("only human callers may resolve decision requests".into());
    }
    let node = store
        .node_get(node_id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("decision inbox item '{node_id}' not found"))?;
    let has_members = store_members_is_populated(store.backend().as_ref())?;
    let multi_user = has_members || is_multi_user_store(store)?;
    let is_owner = multi_user && is_active_owner(store, has_members, &caller.principal)?;
    if multi_user && !is_owner {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}only an active Store Owner may resolve computer approval '{node_id}'"
        ));
    }
    let resolved_at_ms = store.now_ms();
    let mut body = node
        .body
        .as_object()
        .cloned()
        .ok_or_else(|| "inbox body must be object".to_string())?;
    let requester = body
        .get("requested_by")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (status, clean_answer, response_val) = if cancelled {
        ("cancelled", None, json!({ "cancelled": true }))
    } else {
        let ans = answer
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "decision response requires non-empty 'answer'".to_string())?
            .to_string();
        body.insert("answer".into(), json!(ans));
        let resp = json!({ "text": ans, "value": ans });
        ("responded", Some(ans), resp)
    };
    body.insert("status".into(), json!(status));
    body.insert("resolved_by".into(), json!(caller.principal));
    body.insert("resolved_at".into(), json!(resolved_at_ms));
    body.insert("response".into(), response_val.clone());

    let mut raw_tags: Vec<String> = node
        .tags
        .iter()
        .filter(|t| !t.starts_with("status:") && !t.starts_with("attention:"))
        .cloned()
        .collect();
    raw_tags.push(format!("status:{status}"));
    let next_tags = normalize_tags(&raw_tags)?;

    let mut handles = vec![format!("node:{}", node.id)];
    if let Some(ref req_by) = requester {
        if let Ok(canon) = canonical_caller_principal(req_by) {
            handles.push(canon);
        }
    }
    let ev_payload = json!({
        "node_id": node.id,
        "request_id": node.id,
        "status": status,
        "cancelled": cancelled,
        "answer": clean_answer,
        "response": response_val,
        "resolved_by": caller.principal,
        "resolved_at": resolved_at_ms,
        "handles": handles,
    });
    let pre = [Precondition::NodeVersion {
        id: node.id.clone(),
        expected: node.version,
    }];
    let ops = [
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: Value::Object(body),
        },
        CommitOp::EmitEvent {
            kind: DECISION_RESOLVED_EVENT.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: ev_payload,
        },
    ];
    let meta = if multi_user && is_owner {
        CommitMeta {
            provenance: Some(CommitProvenance::Directive),
            caller_privilege: Some(CommitPrivilege::Owner),
            ..Default::default()
        }
    } else {
        CommitMeta::default()
    };
    store
        .commit_with_meta(caller, &pre, &ops, meta)
        .map_err(|e| e.to_string())?;
    store
        .node_get(&node.id)?
        .ok_or_else(|| format!("node '{}' missing after commit", node.id))
}

pub fn seed_store_member(store: &Store, principal: &str, role: &str, status: &str) {
    store
        .ensure_table_spec(&TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: vec![],
            versioned: true,
        })
        .expect("ensure store_members");
    store
        .backend()
        .commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text(principal.into())),
                    ("role".into(), SqlVal::Text(role.into())),
                    ("status".into(), SqlVal::Text(status.into())),
                ]),
                actor: "human:alice".into(),
                silent: false,
            }],
            &CommitMeta::default(),
        )
        .expect("seed store_members row");
}
