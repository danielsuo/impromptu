//! Typed message reaction and pluggable reaction-catalog HTTP endpoints for `store-ui`.
//!
//! - `GET /api/nodes/{id}/reactions` — grouped, deterministically ordered reactions on a node.
//! - `POST /api/nodes/{id}/reactions` — idempotent `add`/`remove` or CAS-retried `toggle`.
//! - `DELETE /api/nodes/{id}/reactions` — idempotent removal of the caller's reaction.
//! - `GET /api/reactions/catalog` — merged default Unicode quick palette + plugin catalog items.

use crate::api::{resolve_ui_trusted_context, run_json_for_store};
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::multistore::{extract_and_strip_store_id, extract_store_id_param, resolve_target_store};
use crate::server::{parse_req_json, req_str, ApiErr, AppState};
use crate::ServerConfig;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_store::backend::DEFAULT_HUMAN_PRINCIPAL;
use impromptu_store::{Caller, CommitError, CommitOp, SqlVal};
use impromptu_swarm::{
    apply_reaction_as_actor, list_reaction_catalog, reaction_row_pk, reactions_for_messages,
    validate_reaction_key, ReactReq, ReactionAction, TABLE_MESSAGE_REACTIONS,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

fn is_generic_human_handle(handle: &str) -> bool {
    matches!(handle, "" | "human" | "owner" | "local" | "user" | "you")
}

fn is_multi_user_server(cfg: &ServerConfig) -> bool {
    impromptu_services::Rbac::from_config_path(cfg.config_path.as_deref())
        .map_or(true, |r| matches!(r.config.tenancy, Some(impromptu_services::TenancyMode::MultiUser { .. })))
}

pub(crate) fn allowed_reaction_actors(
    cfg: &ServerConfig,
    headers: &HeaderMap,
    caller: &Caller,
    rbac_caller: &str,
) -> Vec<String> {
    let mut out = vec![caller.principal.clone()];
    if !rbac_caller.is_empty() && !out.iter().any(|a| a == rbac_caller) {
        out.push(rbac_caller.to_string());
    }
    if caller.principal == DEFAULT_HUMAN_PRINCIPAL && !is_multi_user_server(cfg) {
        if let Some(clean) = crate::sanitize_human_user(&crate::resolve_request_human_user(cfg, headers)) {
            if !is_generic_human_handle(&clean) {
                let p = format!("human:{clean}");
                if !out.iter().any(|a| a == &p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

pub(crate) fn primary_reaction_actor(
    cfg: &ServerConfig,
    headers: &HeaderMap,
    caller: &Caller,
    rbac_caller: &str,
) -> String {
    if caller.principal == DEFAULT_HUMAN_PRINCIPAL && !is_multi_user_server(cfg) {
        if let Some(clean) = crate::sanitize_human_user(&crate::resolve_request_human_user(cfg, headers)) {
            if !is_generic_human_handle(&clean) {
                return format!("human:{clean}");
            }
        }
    }
    if !rbac_caller.is_empty() { rbac_caller.to_string() } else { caller.principal.clone() }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PostReactionBody {
    reaction: String,
    #[serde(default)]
    action: Option<ReactionAction>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    image_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DeleteReactionBody {
    reaction: Option<String>,
}

fn map_reaction_err(err: CommitError) -> ApiErr {
    match err {
        CommitError::Validation(ref msg) if msg.ends_with("' not found") => {
            ApiErr::not_found(msg.clone())
        }
        other => other.into(),
    }
}

pub(crate) async fn handle_get_node_reactions(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let node_id = req_str("node id", &raw_id)?;
    let sid = extract_store_id_param(&q, None)?;
    let viewer = primary_reaction_actor(&s.cfg, &headers, &caller, &caller.principal);
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let exists = target.store.node_get(&node_id)?.is_some_and(|n| !n.deleted);
        if !exists {
            return Err(ApiErr::not_found(format!("message '{node_id}' not found")));
        }
        let mut map = reactions_for_messages(
            &target.store,
            std::slice::from_ref(&node_id),
            Some(&viewer),
        )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let reactions = map.remove(&node_id).unwrap_or_default();
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "message_id": node_id,
                "viewer": viewer,
                "reactions": reactions,
            }),
        ))
    })
    .await
}

pub(crate) async fn handle_post_node_reaction(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot react to messages".into(),
        ));
    }
    let node_id = req_str("node id", &raw_id)?;
    let mut val: Value = parse_req_json(&b, "reaction")?;
    let sid = extract_and_strip_store_id(&q, &mut val)?;
    let body: PostReactionBody = serde_json::from_value(val)
        .map_err(|e| ApiErr::bad(format!("invalid reaction JSON: {e}")))?;
    let (key, _) = validate_reaction_key(&body.reaction).map_err(ApiErr::bad)?;

    let target = resolve_target_store(&s, sid.as_deref())?;
    if caller.principal.trim().eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
        && (is_multi_user_server(&s.cfg) || target.store.is_multi_user().unwrap_or(true))
    {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: explicit canonical principal is required on multi-user store".into(),
        ));
    }
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let rbac_caller = tctx.acting_principal().to_string();
    let actor = primary_reaction_actor(&s.cfg, &headers, &caller, &rbac_caller);

    let probe_pk = SqlVal::Text(reaction_row_pk(&node_id, &actor, &key));
    let probe_op = if body.action == Some(ReactionAction::Remove) {
        CommitOp::TableDelete {
            table: TABLE_MESSAGE_REACTIONS.into(),
            pk: probe_pk,
            actor: caller.principal.clone(),
            silent: false,
        }
    } else {
        CommitOp::TablePut {
            table: TABLE_MESSAGE_REACTIONS.into(),
            pk: probe_pk,
            values: BTreeMap::new(),
            actor: caller.principal.clone(),
            silent: false,
        }
    };
    let sf = target.store.scoped_state_fn(&rbac_caller);
    rbac.validate_commit(&rbac_caller, &[probe_op], &Value::Null, &Some(sf))
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;

    let req = ReactReq {
        store: None,
        message_id: node_id,
        reaction: key,
        action: body.action,
        label: body.label,
        image_url: body.image_url,
    };
    let resp = run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let outcome =
            apply_reaction_as_actor(&target.store, &caller, &actor, req).map_err(map_reaction_err)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "message_id": outcome.message_id,
                "reaction_key": outcome.reaction_key,
                "actor": outcome.actor,
                "reacted": outcome.reacted,
                "changed": outcome.changed,
                "reactions": outcome.reactions,
            }),
        ))
    })
    .await?;
    s.read_cache.invalidate_state();
    Ok(resp)
}

pub(crate) async fn handle_delete_node_reaction(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    b: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if untrusted {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot remove reactions".into(),
        ));
    }
    let node_id = req_str("node id", &raw_id)?;
    let (sid, body_reaction) = if b.iter().all(u8::is_ascii_whitespace) {
        (extract_store_id_param(&q, None)?, None)
    } else {
        let mut val: Value = parse_req_json(&b, "reaction")?;
        let sid = extract_and_strip_store_id(&q, &mut val)?;
        let parsed: DeleteReactionBody = serde_json::from_value(val)
            .map_err(|e| ApiErr::bad(format!("invalid reaction JSON: {e}")))?;
        (sid, parsed.reaction)
    };
    let raw_reaction = q
        .get("reaction")
        .cloned()
        .or(body_reaction)
        .ok_or_else(|| ApiErr::bad("reaction is required"))?;
    let (key, _) = validate_reaction_key(&raw_reaction).map_err(ApiErr::bad)?;

    let target = resolve_target_store(&s, sid.as_deref())?;
    if caller.principal.trim().eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
        && (is_multi_user_server(&s.cfg) || target.store.is_multi_user().unwrap_or(true))
    {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: explicit canonical principal is required on multi-user store".into(),
        ));
    }
    let (rbac, tctx) = resolve_ui_trusted_context(&s.cfg, untrusted, &caller)?;
    let rbac_caller = tctx.acting_principal().to_string();
    let actor = primary_reaction_actor(&s.cfg, &headers, &caller, &rbac_caller);

    let probe_op = CommitOp::TableDelete {
        table: TABLE_MESSAGE_REACTIONS.into(),
        pk: SqlVal::Text(reaction_row_pk(&node_id, &actor, &key)),
        actor: caller.principal.clone(),
        silent: false,
    };
    let sf = target.store.scoped_state_fn(&rbac_caller);
    rbac.validate_commit(&rbac_caller, &[probe_op], &Value::Null, &Some(sf))
        .await
        .map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))?;

    let req = ReactReq {
        store: None,
        message_id: node_id,
        reaction: key,
        action: Some(ReactionAction::Remove),
        label: None,
        image_url: None,
    };
    let resp = run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let outcome =
            apply_reaction_as_actor(&target.store, &caller, &actor, req).map_err(map_reaction_err)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "message_id": outcome.message_id,
                "reaction_key": outcome.reaction_key,
                "actor": outcome.actor,
                "reacted": outcome.reacted,
                "changed": outcome.changed,
                "reactions": outcome.reactions,
            }),
        ))
    })
    .await?;
    s.read_cache.invalidate_state();
    Ok(resp)
}

pub(crate) async fn handle_get_reaction_catalog(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let sid = extract_store_id_param(&q, None)?;
    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let catalog = list_reaction_catalog(&target.store)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "quick": catalog.quick,
                "quick_provider": catalog.quick_provider,
                "providers": catalog.providers,
                "items": catalog.items,
            }),
        ))
    })
    .await
}
