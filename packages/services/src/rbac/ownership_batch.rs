//! Pure zero-I/O multi-user `--` handle grammar and immutable direct `owned_by` batch validation
//! for standalone OOP `impromptu-rbac` (kept byte-for-byte aligned with
//! `impromptu_store::policy::validate_handles_and_ownership_batch_async` and parity-tested in
//! `#[cfg(test)]` until post-W5.1 deduplication into `impromptu_core::state`).

use crate::elevations::REVOKED_PRINCIPAL_TAGS;
use impromptu_core::state::{
    actor_has_fork_marker, can_act_in_owner_namespace, controller_of_state,
    effective_controller_state, immediate_parent_agents, is_multi_user_state, is_store_principal,
    parse_owned_agent_id, validate_member_id, validate_team_agent_id, CommitOp, Edge, Handle,
    EDGE_KIND_OWNED_BY, OMITTED_ACTOR, OWNER_HANDLE_DELIM, STORE_META_NODE_ID,
};
use impromptu_core::{state_get_typed, StateFn};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct OwnershipBatchCtx<'a> {
    pub caller: &'a str,
    pub is_system: bool,
    pub is_store_owner: bool,
    pub multi_user_cfg: bool,
    pub roster_humans: &'a BTreeSet<String>,
    pub meta: &'a Value,
    pub state: &'a Option<StateFn>,
}

async fn validate_owned_by_put_async(
    caller: &str,
    is_system: bool,
    src: &str,
    dst: &Handle,
    staged: &mut BTreeMap<String, String>,
    state: &Option<StateFn>,
) -> Result<(), String> {
    let bare = src.strip_prefix("agent:").ok_or_else(|| {
        format!(
            "edge '{EDGE_KIND_OWNED_BY}' source '{src}' must be a user-owned 'agent:<owner>--<name>' principal"
        )
    })?;
    let (owner, _) = parse_owned_agent_id(bare, true).map_err(|e| {
        format!("edge '{EDGE_KIND_OWNED_BY}' forbidden on '{src}': {e}")
    })?;
    let expected_dst = format!("human:{owner}");
    let actual_dst = dst.as_str();
    if actual_dst != expected_dst {
        return Err(format!(
            "edge '{EDGE_KIND_OWNED_BY}' on '{src}' is immutable and must target '{expected_dst}', got '{actual_dst}'"
        ));
    }
    if !is_system && !can_act_in_owner_namespace(caller, owner) {
        return Err(format!(
            "caller '{caller}' cannot bind '{EDGE_KIND_OWNED_BY}' for '{src}' (requires '{expected_dst}' or delegated 'agent:{owner}--*')"
        ));
    }
    if let Some(prev) = staged.get(src) {
        if prev != &expected_dst {
            return Err(format!(
                "edge '{EDGE_KIND_OWNED_BY}' on '{src}' is immutable and cannot be repointed from '{prev}' to '{expected_dst}'"
            ));
        }
    }
    if state.is_some() {
        let key = format!("edges?src={src}&kind={EDGE_KIND_OWNED_BY}");
        let existing = state_get_typed::<Vec<Edge>>(state, &key)
            .await
            .map_err(|e| {
                format!("failed to verify existing '{EDGE_KIND_OWNED_BY}' edge on '{src}': {e}")
            })?
            .unwrap_or_default();
        for edge in existing {
            if edge.dst.trim() != expected_dst {
                return Err(format!(
                    "edge '{EDGE_KIND_OWNED_BY}' on '{src}' is immutable and cannot be repointed from '{}' to '{expected_dst}'",
                    edge.dst
                ));
            }
        }
    }
    staged.insert(src.to_string(), expected_dst);
    Ok(())
}

fn commit_op_actor(op: &CommitOp) -> Option<&str> {
    match op {
        CommitOp::PutNode { .. } => None,
        CommitOp::PatchNode { actor, .. }
        | CommitOp::DeleteNode { actor, .. }
        | CommitOp::AddTags { actor, .. }
        | CommitOp::RemoveTags { actor, .. }
        | CommitOp::PutEdge { actor, .. }
        | CommitOp::DeleteEdge { actor, .. }
        | CommitOp::EmitEvent { actor, .. }
        | CommitOp::TablePut { actor, .. }
        | CommitOp::TablePatch { actor, .. }
        | CommitOp::TableDelete { actor, .. } => Some(actor.trim()),
    }
}

fn check_owned_namespace_actor(caller: &str, claimed: &str, label: &str) -> Result<(), String> {
    if claimed.is_empty() || claimed == OMITTED_ACTOR {
        return Ok(());
    }
    if let Some(bare) = claimed.strip_prefix("agent:") {
        if bare.contains(OWNER_HANDLE_DELIM) {
            let (owner, _) = parse_owned_agent_id(bare, true)?;
            if !can_act_in_owner_namespace(caller, owner) {
                return Err(format!(
                    "caller '{caller}' cannot act as {label} '{claimed}' outside 'human:{owner}' namespace"
                ));
            }
        }
    }
    Ok(())
}

async fn fetch_live_actor_json(
    state: &Option<StateFn>,
    id: &str,
) -> Result<Option<Value>, String> {
    let Some(sf) = state.as_ref() else {
        return Ok(None);
    };
    let val = sf(format!("node:{id}")).await?;
    Ok(val.filter(|n| n.get("deleted").and_then(Value::as_bool) != Some(true)))
}

fn actor_json_tags(node: &Value) -> Vec<String> {
    node.get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_string())
        .collect()
}

async fn check_parent_ownership_inheritance(
    id: &str,
    tags: &[String],
    meta: Option<&Value>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), String> {
    for parent in immediate_parent_agents(tags, meta) {
        if let Some(parent_ctrl) = effective_controller_state(state, &parent, ops).await? {
            let child_ctrl = controller_of_state(state, id, ops).await?;
            if child_ctrl.as_deref() != Some(parent_ctrl.as_str()) {
                return Err(format!(
                    "child agent '{id}' of '{parent}' must carry direct '{EDGE_KIND_OWNED_BY}' edge to '{parent_ctrl}'"
                ));
            }
        }
    }
    Ok(())
}

pub(crate) async fn validate_handles_and_ownership_batch_async(
    ctx: &OwnershipBatchCtx<'_>,
    ops: &[CommitOp],
) -> Result<(), String> {
    let OwnershipBatchCtx {
        caller,
        is_system,
        is_store_owner,
        multi_user_cfg,
        roster_humans: _,
        meta,
        state,
    } = *ctx;
    let mut staged_owned_by: BTreeMap<String, String> = BTreeMap::new();
    let mut batch_humans: BTreeSet<String> = BTreeSet::new();
    let mut batch_team_agents: BTreeSet<String> = BTreeSet::new();
    let mut touches_actor = caller
        .strip_prefix("agent:")
        .is_some_and(|b| b.contains(OWNER_HANDLE_DELIM));

    for op in ops {
        if !is_system {
            if let Some(act) = commit_op_actor(op) {
                check_owned_namespace_actor(caller, act, "actor")?;
            }
        }
        match op {
            CommitOp::DeleteEdge { src, kind, .. }
                if kind.as_deref().map(str::trim) == Some(EDGE_KIND_OWNED_BY) =>
            {
                return Err(format!(
                    "edge '{EDGE_KIND_OWNED_BY}' on '{}' is immutable and cannot be deleted",
                    src.trim()
                ));
            }
            CommitOp::PutEdge { src, dst, kind, .. }
                if kind.as_deref().map(str::trim) == Some(EDGE_KIND_OWNED_BY) =>
            {
                validate_owned_by_put_async(
                    caller,
                    is_system,
                    src.trim(),
                    dst,
                    &mut staged_owned_by,
                    state,
                )
                .await?;
            }
            CommitOp::PutNode { id: Some(raw_id), .. } | CommitOp::PatchNode { id: raw_id, .. } => {
                let id = raw_id.trim();
                if id == STORE_META_NODE_ID && !is_system && !is_store_owner {
                    return Err(format!(
                        "caller '{caller}' cannot modify '{STORE_META_NODE_ID}' (owner-only)"
                    ));
                }
                if id.starts_with("store:")
                    && id != STORE_META_NODE_ID
                    && !(is_system && is_store_principal(caller))
                {
                    return Err(format!(
                        "caller '{caller}' cannot modify reserved store node '{id}'"
                    ));
                }
                if let Some(h) = id.strip_prefix("human:") {
                    touches_actor = true;
                    batch_humans.insert(h.to_ascii_lowercase());
                } else if let Some(a) = id.strip_prefix("agent:") {
                    touches_actor = true;
                    if !a.contains(OWNER_HANDLE_DELIM) {
                        batch_team_agents.insert(a.to_ascii_lowercase());
                    }
                }
            }
            CommitOp::DeleteNode { id, .. }
            | CommitOp::AddTags { id, .. }
            | CommitOp::RemoveTags { id, .. } => {
                let id = id.trim();
                if id == STORE_META_NODE_ID && !is_system && !is_store_owner {
                    return Err(format!(
                        "caller '{caller}' cannot modify '{STORE_META_NODE_ID}' (owner-only)"
                    ));
                }
                if id.starts_with("store:")
                    && id != STORE_META_NODE_ID
                    && !(is_system && is_store_principal(caller))
                {
                    return Err(format!(
                        "caller '{caller}' cannot modify reserved store node '{id}'"
                    ));
                }
                if id.starts_with("agent:") || id.starts_with("human:") {
                    touches_actor = true;
                }
            }
            _ => {}
        }
    }

    if !touches_actor {
        return Ok(());
    }

    let is_multi_user = multi_user_cfg || is_multi_user_state(state).await?;

    if !is_system {
        if let Some(bare) = caller.strip_prefix("agent:") {
            if bare.contains(OWNER_HANDLE_DELIM) {
                let (owner, _) = parse_owned_agent_id(bare, true)?;
                for key in ["session_principal", "delegated_by", "controller"] {
                    if let Some(bound) = meta
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !can_act_in_owner_namespace(bound, owner) {
                            return Err(format!(
                                "session '{bound}' ({key}) cannot commit as '{caller}' (requires 'human:{owner}' or delegated 'agent:{owner}--*')"
                            ));
                        }
                    }
                }
                if is_multi_user && state.is_some() {
                    let expected = format!("human:{owner}");
                    let bound = controller_of_state(state, caller, ops).await?;
                    if bound.as_deref() != Some(expected.as_str()) {
                        return Err(format!(
                            "user-owned agent '{caller}' cannot commit without direct '{EDGE_KIND_OWNED_BY}' edge to '{expected}'"
                        ));
                    }
                }
            }
        }
    }

    let batch = ActorWriteBatch {
        ctx,
        is_multi_user,
        staged_owned_by: &staged_owned_by,
        batch_humans: &batch_humans,
        batch_team_agents: &batch_team_agents,
        ops,
    };
    for op in ops {
        match op {
            CommitOp::PutNode { id: Some(raw_id), tags, owner: node_owner, body } => {
                validate_actor_write_op_async(
                    &batch,
                    raw_id.trim(),
                    tags,
                    Some(node_owner.trim()),
                    body,
                    false,
                )
                .await?;
            }
            CommitOp::PatchNode { id, patch, .. } => {
                validate_actor_write_op_async(&batch, id.trim(), &[], None, patch, true).await?;
            }
            CommitOp::DeleteNode { id, .. } => {
                let id = id.trim();
                if let Some(bare) = id.strip_prefix("agent:") {
                    if bare.contains(OWNER_HANDLE_DELIM) {
                        let (owner, _) = parse_owned_agent_id(bare, true)?;
                        if !is_system
                            && !is_store_owner
                            && !can_act_in_owner_namespace(caller, owner)
                        {
                            return Err(format!(
                                "caller '{caller}' cannot delete '{id}' outside 'human:{owner}' namespace"
                            ));
                        }
                    }
                }
            }
            CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
                let id = id.trim();
                if let Some(bare) = id.strip_prefix("agent:") {
                    if bare.contains(OWNER_HANDLE_DELIM) {
                        let (owner, _) = parse_owned_agent_id(bare, true)?;
                        let owner_admin_tag = is_store_owner
                            && tags.iter().all(|t| {
                                let lc = t.trim().to_ascii_lowercase();
                                lc.starts_with("role:")
                                    || lc == "offline"
                                    || REVOKED_PRINCIPAL_TAGS.contains(&lc.as_str())
                            });
                        if !is_system
                            && !owner_admin_tag
                            && !can_act_in_owner_namespace(caller, owner)
                        {
                            return Err(format!(
                                "caller '{caller}' cannot retag '{id}' outside 'human:{owner}' namespace"
                            ));
                        }
                    }
                    if matches!(op, CommitOp::AddTags { .. }) {
                        check_parent_ownership_inheritance(id, tags, None, ops, state).await?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

struct ActorWriteBatch<'a> {
    ctx: &'a OwnershipBatchCtx<'a>,
    is_multi_user: bool,
    staged_owned_by: &'a BTreeMap<String, String>,
    batch_humans: &'a BTreeSet<String>,
    batch_team_agents: &'a BTreeSet<String>,
    ops: &'a [CommitOp],
}

async fn validate_actor_write_op_async(
    batch: &ActorWriteBatch<'_>,
    id: &str,
    tags: &[String],
    node_owner: Option<&str>,
    body: &Value,
    is_patch: bool,
) -> Result<(), String> {
    let OwnershipBatchCtx { caller, is_system, roster_humans, state, .. } = *batch.ctx;
    if let Some(bare) = id.strip_prefix("human:") {
        if bare.contains(OWNER_HANDLE_DELIM) {
            return Err(format!(
                "invalid human principal '{id}': '{OWNER_HANDLE_DELIM}' is reserved for user-owned agent handles"
            ));
        }
        if batch.is_multi_user && fetch_live_actor_json(state, id).await?.is_none() {
            validate_member_id(bare)?;
            if batch.batch_team_agents.contains(&bare.to_ascii_lowercase())
                || fetch_live_actor_json(state, &format!("agent:{bare}")).await?.is_some()
            {
                return Err(format!(
                    "human principal '{id}' collides with existing team agent 'agent:{bare}'"
                ));
            }
        }
        return Ok(());
    }
    let Some(bare) = id.strip_prefix("agent:") else {
        return Ok(());
    };
    let has_controller = if is_patch {
        body.get("controller").is_some_and(|v| !v.is_null())
    } else {
        body.get("controller").is_some()
    };
    if has_controller {
        return Err(format!(
            "agent node '{id}' must not set duplicated body.controller; use immutable '{EDGE_KIND_OWNED_BY}' edge"
        ));
    }
    let existing = fetch_live_actor_json(state, id).await?;
    if let Some(own) = node_owner {
        if !is_system && existing.is_none() {
            check_owned_namespace_actor(caller, own, "owner")?;
        }
    }
    let is_fork = actor_has_fork_marker(tags, body.get("meta"))
        || existing.as_ref().is_some_and(|n| {
            actor_has_fork_marker(&actor_json_tags(n), n.pointer("/body/meta"))
        });
    if bare.contains(OWNER_HANDLE_DELIM) {
        let (owner, _) = parse_owned_agent_id(bare, is_fork)?;
        if !is_system && !can_act_in_owner_namespace(caller, owner) {
            return Err(format!(
                "caller '{caller}' cannot register or modify '{id}' (requires 'human:{owner}' or delegated 'agent:{owner}--*')"
            ));
        }
        let expected = format!("human:{owner}");
        let has_edge = batch.staged_owned_by.get(id).map(String::as_str) == Some(expected.as_str())
            || (state.is_some()
                && controller_of_state(state, id, &[]).await?.as_deref()
                    == Some(expected.as_str()));
        if !has_edge {
            return Err(format!(
                "user-owned agent '{id}' requires an atomic direct '{EDGE_KIND_OWNED_BY}' edge to '{expected}'"
            ));
        }
    } else if batch.is_multi_user && existing.is_none() {
        validate_team_agent_id(bare, is_fork)?;
        let low = bare.to_ascii_lowercase();
        if batch.batch_humans.contains(&low)
            || roster_humans.contains(&low)
            || fetch_live_actor_json(state, &format!("human:{bare}")).await?.is_some()
        {
            return Err(format!("team agent '{id}' collides with existing human 'human:{bare}'"));
        }
    }
    check_parent_ownership_inheritance(id, tags, body.get("meta"), batch.ops, state).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[tokio::test]
    async fn ownership_batch_validator_matches_impromptu_store_byte_for_byte() {
        let mut store_map: BTreeMap<String, Value> = BTreeMap::new();
        store_map.insert(
            format!("node:{STORE_META_NODE_ID}"),
            json!({ "id": STORE_META_NODE_ID, "deleted": false, "body": { "multi_user": true } }),
        );
        store_map.insert(
            "edges?src=agent:alice--bot&kind=owned_by".into(),
            json!([{ "src": "agent:alice--bot", "dst": "human:alice", "kind": "owned_by" }]),
        );
        let shared = Arc::new(store_map);
        let sf: StateFn = Arc::new(move |k: String| {
            let m = Arc::clone(&shared);
            Box::pin(async move { Ok(m.get(&k).cloned()) })
        });
        let state = Some(sf);
        let roster: BTreeSet<String> = ["alice".to_string()].into_iter().collect();

        let cases: Vec<(&str, bool, bool, Value, Vec<CommitOp>)> = vec![
            (
                "human:alice",
                false,
                false,
                json!({}),
                vec![
                    CommitOp::PutNode {
                        id: Some("agent:alice--w1".into()),
                        tags: vec!["agent".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutEdge {
                        src: "agent:alice--w1".into(),
                        dst: Handle::Human("alice".into()),
                        kind: Some(EDGE_KIND_OWNED_BY.into()),
                        actor: "human:alice".into(),
                    },
                ],
            ),
            (
                "human:bob",
                false,
                false,
                json!({}),
                vec![CommitOp::PutNode {
                    id: Some("agent:alice--w1".into()),
                    tags: vec!["agent".into()],
                    owner: "human:bob".into(),
                    body: json!({}),
                }],
            ),
            (
                "human:alice",
                false,
                false,
                json!({}),
                vec![CommitOp::DeleteEdge {
                    src: "agent:alice--bot".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                    actor: "human:alice".into(),
                }],
            ),
            (
                "human:bob",
                false,
                false,
                json!({}),
                vec![CommitOp::PatchNode {
                    id: STORE_META_NODE_ID.into(),
                    patch: json!({"x": 1}),
                    actor: "human:bob".into(),
                }],
            ),
            (
                "agent:alice--bot",
                false,
                false,
                json!({"session_principal": "human:bob"}),
                vec![CommitOp::EmitEvent {
                    kind: "test".into(),
                    actor: "agent:alice--bot".into(),
                    target: "t".into(),
                    payload: json!({}),
                }],
            ),
            (
                "human:alice",
                false,
                true,
                json!({}),
                vec![CommitOp::PutNode {
                    id: Some("agent:alice".into()),
                    tags: vec!["agent".into()],
                    owner: "human:alice".into(),
                    body: json!({}),
                }],
            ),
            (
                "human:alice",
                false,
                false,
                json!({}),
                vec![CommitOp::PutNode {
                    id: Some("agent:alice--c".into()),
                    tags: vec!["agent".into()],
                    owner: "human:alice".into(),
                    body: json!({"controller": "human:alice"}),
                }],
            ),
            (
                "human:owner_a",
                false,
                true,
                json!({}),
                vec![CommitOp::AddTags {
                    id: "agent:alice--bot".into(),
                    tags: vec!["disabled".into()],
                    actor: "human:owner_a".into(),
                }],
            ),
        ];

        for (caller, is_system, is_store_owner, meta, ops) in &cases {
            let ours = validate_handles_and_ownership_batch_async(
                &OwnershipBatchCtx {
                    caller,
                    is_system: *is_system,
                    is_store_owner: *is_store_owner,
                    multi_user_cfg: true,
                    roster_humans: &roster,
                    meta,
                    state: &state,
                },
                ops,
            )
            .await;
            let theirs = impromptu_store::policy::validate_handles_and_ownership_batch_async(
                &impromptu_store::policy::OwnershipBatchCtx {
                    caller,
                    is_system: *is_system,
                    is_store_owner: *is_store_owner,
                    multi_user_cfg: true,
                    roster_humans: &roster,
                    meta,
                    state: &state,
                },
                ops,
            )
            .await;
            assert_eq!(ours, theirs, "parity drift for caller={caller} ops={ops:?}");
        }

        // Byte-for-byte parity and exact allow/deny matrix for `store:meta` vs non-meta `store:*`.
        let store_callers = [
            ("store", true, true),
            ("system", true, true),
            ("store", false, false),
            ("STORE", true, true),
            ("human:alice", false, true),
            ("human:bob", false, false),
            ("agent:lead", false, false),
        ];
        let store_ids = [
            STORE_META_NODE_ID,
            "store:owner_pin",
            "store:meta2",
            "store:",
            " store:owner_pin ",
        ];
        let empty_meta = json!({});
        for (caller, is_system, is_store_owner) in store_callers {
            for id in store_ids {
                let is_meta = id.trim() == STORE_META_NODE_ID;
                let want_ok = if is_meta {
                    is_system || is_store_owner
                } else {
                    is_system && caller == "store"
                };
                let ops = [
                    CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["system".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "v": 1 }),
                    },
                    CommitOp::PatchNode {
                        id: id.into(),
                        patch: json!({ "v": 2 }),
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::DeleteNode {
                        id: id.into(),
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::AddTags {
                        id: id.into(),
                        tags: vec!["extra".into()],
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::RemoveTags {
                        id: id.into(),
                        tags: vec!["system".into()],
                        actor: OMITTED_ACTOR.into(),
                    },
                ];
                for op in ops {
                    let slice = std::slice::from_ref(&op);
                    let ours = validate_handles_and_ownership_batch_async(
                        &OwnershipBatchCtx {
                            caller,
                            is_system,
                            is_store_owner,
                            multi_user_cfg: true,
                            roster_humans: &roster,
                            meta: &empty_meta,
                            state: &state,
                        },
                        slice,
                    )
                    .await;
                    let theirs = impromptu_store::policy::validate_handles_and_ownership_batch_async(
                        &impromptu_store::policy::OwnershipBatchCtx {
                            caller,
                            is_system,
                            is_store_owner,
                            multi_user_cfg: true,
                            roster_humans: &roster,
                            meta: &empty_meta,
                            state: &state,
                        },
                        slice,
                    )
                    .await;
                    assert_eq!(
                        ours, theirs,
                        "parity drift for ({caller}, {is_system}, {is_store_owner}) id={id:?} op={op:?}"
                    );
                    assert_eq!(
                        ours.is_ok(),
                        want_ok,
                        "unexpected verdict for ({caller}, {is_system}, {is_store_owner}) id={id:?}: {ours:?}"
                    );
                }
            }
        }
    }
}
