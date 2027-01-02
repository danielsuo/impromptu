//! Pure zero-I/O fail-closed `agent_command` provenance, principal revocation, active human Owner,
//! and single-read pinned `one_way` approval verification helpers over `&dyn StoreBackend`.

use super::approval::{
    any_voter_node_revoked, is_mutating_node_event, load_voter_nodes, query_all_target_events,
    resolve_voter_status, verify_one_way_approval_inner, PinnedApprovalChecks, VoterStatus,
};
use super::backend::StoreBackend;
use super::events::{AgentCommandError, AgentCommandNode, CommandContext, E_APPROVAL_REQUIRED};
use super::policy::PolicyRole;
use super::seam::StoreBackendExt;
use super::wire::{is_human_principal, StoreEvent, StoreEventKind, STORE_PRINCIPAL};
use crate::redact::{redact_json, redact_secrets};
use crate::tool::DoorClass;
use serde_json::Value;
use std::collections::BTreeSet;

const STATUS_TAG_PREFIX: &str = "status:";

fn err_approval(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, redact_secrets(&msg.into()))
}

fn redact_err(mut err: AgentCommandError) -> AgentCommandError {
    err.message = redact_secrets(&err.message);
    if let Some(details) = err.details.as_deref_mut() {
        *details = redact_json(details);
    }
    err
}

/// Verifies that neither `principal` nor its ASCII-lowercase alias node is deleted or tagged with
/// any baseline revocation tag (trimmed, ASCII case-insensitive).
///
/// Errors use [`E_APPROVAL_REQUIRED`] and are scrubbed via [`redact_secrets`] while preserving
/// non-secret backend error markers such as `E_PERMISSION_DENIED`.
pub fn verify_principal_not_revoked(
    backend: &dyn StoreBackend,
    principal: &str,
) -> Result<(), AgentCommandError> {
    let p = principal.trim();
    if p.is_empty() {
        return Err(err_approval("principal must not be empty"));
    }
    let (exact, lower) = load_voter_nodes(backend, p).map_err(redact_err)?;
    if any_voter_node_revoked(exact.as_ref(), lower.as_ref(), &[]) {
        return Err(err_approval(format!("principal '{p}' is disabled/revoked")));
    }
    Ok(())
}

/// Verifies that `principal` is an active, non-revoked human Store `Owner` under uniform
/// `store_members` / [`super::policy::StoreRoster`] semantics (DDL-free, zero `policy:rbac` reads
/// when `store_members` is populated, and fail-closed on empty rosters).
///
/// Explicitly rostered exact `human:owner` is accepted; unrostered principals and non-canonical
/// case variants (such as `human:OWNER`) are rejected. Errors use [`E_APPROVAL_REQUIRED`] and are
/// scrubbed via [`redact_secrets`] while preserving backend error substrings such as
/// `E_PERMISSION_DENIED` so callers can remap authorization denials.
pub fn verify_active_human_owner(
    backend: &dyn StoreBackend,
    principal: &str,
) -> Result<(), AgentCommandError> {
    let p = principal.trim();
    if !is_human_principal(p) {
        return Err(err_approval(format!(
            "principal '{p}' is not a canonical human:* principal"
        )));
    }
    match resolve_voter_status(backend, p).map_err(redact_err)? {
        VoterStatus::Active(PolicyRole::Owner) => Ok(()),
        VoterStatus::Revoked => Err(err_approval(format!(
            "human principal '{p}' is disabled/revoked"
        ))),
        VoterStatus::Active(_) | VoterStatus::Inactive => Err(err_approval(format!(
            "human principal '{p}' is not an active Store Owner"
        ))),
    }
}

fn pinned_command_fields(body: &Value) -> [Value; 5] {
    [
        body.get("op").cloned().unwrap_or(Value::Null),
        body.get("door").cloned().unwrap_or(Value::Null),
        body.get("params").cloned().unwrap_or(Value::Null),
        body.get("approval").cloned().unwrap_or(Value::Null),
        body.get("client_op_id").cloned().unwrap_or(Value::Null),
    ]
}

fn required_put_body<'a>(ev: &'a StoreEvent, cmd_id: &str) -> Result<&'a Value, AgentCommandError> {
    if ev.payload.get("body_omitted").and_then(Value::as_bool) == Some(true) {
        return Err(err_approval(format!(
            "command '{cmd_id}' NodePut event has body_omitted=true"
        )));
    }
    ev.payload
        .get("body")
        .filter(|b| b.is_object())
        .ok_or_else(|| err_approval(format!("command '{cmd_id}' NodePut event missing body")))
}

fn body_claimed_by(body: &Value) -> Result<Option<&str>, &'static str> {
    match body.get("claimed_by") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim()).filter(|t| !t.is_empty())),
        Some(_) => Err("claimed_by must be a string or null"),
    }
}

fn non_status_tags_from_slice(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .filter(|t| !t.starts_with(STATUS_TAG_PREFIX))
        .cloned()
        .collect()
}

fn required_event_non_status_tags(
    ev: &StoreEvent,
    cmd_id: &str,
) -> Result<BTreeSet<String>, AgentCommandError> {
    let arr = ev.payload.get("tags").and_then(Value::as_array).ok_or_else(|| {
        err_approval(format!(
            "command '{cmd_id}' event '{}' missing tags array",
            ev.kind
        ))
    })?;
    let mut out = BTreeSet::new();
    for item in arr {
        let tag = item.as_str().ok_or_else(|| {
            err_approval(format!(
                "command '{cmd_id}' event '{}' has non-string tag",
                ev.kind
            ))
        })?;
        if !tag.starts_with(STATUS_TAG_PREFIX) {
            out.insert(tag.to_string());
        }
    }
    Ok(out)
}

fn is_status_only_tag_delta(ev: &StoreEvent) -> bool {
    let Some(arr) = ev.payload.get("delta").and_then(Value::as_array) else {
        return false;
    };
    !arr.is_empty()
        && arr
            .iter()
            .all(|item| item.as_str().is_some_and(|t| t.starts_with(STATUS_TAG_PREFIX)))
}

fn is_allowed_pre_claim_actor(owner: &str, actor: &str, door: DoorClass) -> bool {
    if actor.is_empty() || actor != actor.trim() {
        return false;
    }
    if actor == owner {
        return true;
    }
    !is_human_principal(owner)
        && owner != STORE_PRINCIPAL
        && door == DoorClass::OneWay
        && is_human_principal(actor)
}

fn event_owner_matches(ev: &StoreEvent, owner: &str) -> bool {
    ev.payload.get("owner").and_then(Value::as_str).map(str::trim) == Some(owner)
}

/// Loads `ctx.command_id`, verifies contiguous server-stamped [`StoreEvent`] provenance for
/// `cmd.owner`, and sets `cmd.version` to the verified pre-claim version without reading the
/// owner's actor node (so callers can map actor/role/revocation denials to their own error code).
///
/// Enforces `cmd.op == expected_op`, `cmd.params == *expected_params`, `cmd.door == ctx.door`,
/// bounded (`500 x 20`) strictly advancing event pagination, non-padded event actors, pinned
/// `(op, door, params, approval, client_op_id)`, `body_omitted: true` rejection, canonical
/// non-empty `status:`-only `"delta"` on post-claim tag mutations, and live `body`/`tags`/
/// `claimed_by` agreement. All returned errors are scrubbed via [`redact_secrets`].
pub fn load_and_verify_command_provenance(
    backend: &dyn StoreBackend,
    ctx: &CommandContext,
    expected_op: &str,
    expected_params: &Value,
) -> Result<AgentCommandNode, AgentCommandError> {
    let node = backend
        .node_get(&ctx.command_id)
        .map_err(|e| err_approval(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            err_approval(format!(
                "command '{}' ({expected_op}) missing Store command node",
                ctx.command_id
            ))
        })?;
    let mut cmd = AgentCommandNode::from_node_and_edges(&node, &[]).map_err(err_approval)?;
    let owner = cmd.owner.trim().to_string();
    if owner.is_empty() {
        return Err(err_approval(format!("command '{}' has empty owner", cmd.id)));
    }
    if cmd.op != expected_op || &cmd.params != expected_params {
        return Err(err_approval(format!(
            "command '{}' body does not match executed op/params",
            cmd.id
        )));
    }
    if cmd.door != ctx.door {
        return Err(err_approval(format!(
            "command '{}' door '{}' does not match context door '{}'",
            cmd.id,
            cmd.door.as_str(),
            ctx.door.as_str()
        )));
    }

    let events = query_all_target_events(backend, &cmd.id).map_err(redact_err)?;
    let mut mutating: Vec<(&StoreEvent, u64)> = Vec::new();
    for ev in &events {
        if !is_mutating_node_event(ev) {
            continue;
        }
        if ev.kind == StoreEventKind::NodeDeleted.as_str() {
            return Err(err_approval(format!(
                "command '{}' has NodeDeleted event in provenance history",
                cmd.id
            )));
        }
        if ev.actor.is_empty() || ev.actor != ev.actor.trim() {
            return Err(err_approval(format!(
                "command '{}' has non-canonical actor in '{}' event",
                cmd.id, ev.kind
            )));
        }
        let Some(ver) = ev.payload.get("version").and_then(Value::as_u64) else {
            return Err(err_approval(format!(
                "command '{}' has unversioned '{}' mutation event",
                cmd.id, ev.kind
            )));
        };
        if ver > cmd.version {
            return Err(err_approval(format!(
                "command '{}' has mutation event v{ver} past loaded v{}",
                cmd.id, cmd.version
            )));
        }
        mutating.push((ev, ver));
    }
    mutating.sort_by_key(|(ev, ver)| (*ver, ev.seq));
    let has_contiguous_versions = !mutating.is_empty()
        && mutating.len() as u64 == cmd.version
        && mutating
            .iter()
            .enumerate()
            .all(|(idx, (_, ver))| *ver == (idx as u64) + 1);
    if !has_contiguous_versions {
        return Err(err_approval(format!(
            "command '{}' lacks complete server-stamped commit provenance through v{}",
            cmd.id, cmd.version
        )));
    }

    let (create_ev, create_ver) = mutating[0];
    if create_ver != 1
        || create_ev.kind != StoreEventKind::NodePut.as_str()
        || create_ev.actor != owner
        || !event_owner_matches(create_ev, &owner)
    {
        return Err(err_approval(format!(
            "command '{}' ({expected_op}) lacks version-1 NodePut by '{owner}'",
            cmd.id
        )));
    }
    let create_body = required_put_body(create_ev, &cmd.id)?;
    if body_claimed_by(create_body)
        .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?
        .is_some()
    {
        return Err(err_approval(format!(
            "command '{}' version-1 NodePut must not be pre-claimed",
            cmd.id
        )));
    }

    let mut pre_claim_version = 1u64;
    let mut pre_claim_pinned = pinned_command_fields(create_body);
    let mut pre_claim_non_status_tags = required_event_non_status_tags(create_ev, &cmd.id)?;
    let executor_actor = ctx.agent_principal.trim();
    let mut in_post_claim = false;
    let mut saw_claim_put = false;

    for &(ev, ver) in &mutating[1..] {
        if !in_post_claim {
            let is_put = ev.kind == StoreEventKind::NodePut.as_str();
            let put_body = if is_put { Some(required_put_body(ev, &cmd.id)?) } else { None };
            let is_claimed_put = match put_body {
                Some(body) => body_claimed_by(body)
                    .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?
                    .is_some(),
                None => false,
            };
            let is_executor_status_tag = !is_put
                && !executor_actor.is_empty()
                && ev.actor == executor_actor
                && is_status_only_tag_delta(ev);
            let is_executor_claim_put =
                is_claimed_put && !executor_actor.is_empty() && ev.actor == executor_actor;
            if is_executor_claim_put || is_executor_status_tag {
                in_post_claim = true;
            } else if is_claimed_put {
                return Err(err_approval(format!(
                    "command '{}' claimed_by set by non-executor actor '{}'",
                    cmd.id, ev.actor
                )));
            } else {
                if !is_allowed_pre_claim_actor(&owner, &ev.actor, cmd.door) {
                    return Err(err_approval(format!(
                        "command '{}' was mutated by unauthorized actor before claim",
                        cmd.id
                    )));
                }
                if let Some(body) = put_body {
                    if !event_owner_matches(ev, &owner) {
                        return Err(err_approval(format!(
                            "command '{}' owner changed before claim",
                            cmd.id
                        )));
                    }
                    pre_claim_pinned = pinned_command_fields(body);
                }
                pre_claim_non_status_tags = required_event_non_status_tags(ev, &cmd.id)?;
                pre_claim_version = ver;
                continue;
            }
        }

        if executor_actor.is_empty() || ev.actor != executor_actor {
            return Err(err_approval(format!(
                "command '{}' was mutated by non-executor actor '{}' during execution",
                cmd.id, ev.actor
            )));
        }
        if ev.kind == StoreEventKind::NodePut.as_str() {
            if !event_owner_matches(ev, &owner) {
                return Err(err_approval(format!(
                    "command '{}' owner changed during claim/run",
                    cmd.id
                )));
            }
            let body = required_put_body(ev, &cmd.id)?;
            let claimed_by = body_claimed_by(body)
                .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?;
            if claimed_by != Some(executor_actor) {
                return Err(err_approval(format!(
                    "command '{}' executor altered claimed_by during claim/run",
                    cmd.id
                )));
            }
            if pinned_command_fields(body) != pre_claim_pinned {
                return Err(err_approval(format!(
                    "command '{}' executor altered pinned command fields during claim/run",
                    cmd.id
                )));
            }
            if required_event_non_status_tags(ev, &cmd.id)? != pre_claim_non_status_tags {
                return Err(err_approval(format!(
                    "command '{}' executor altered non-status tags during claim/run",
                    cmd.id
                )));
            }
            saw_claim_put = true;
        } else if ev.kind == StoreEventKind::NodeTagsAdded.as_str()
            || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
        {
            if !is_status_only_tag_delta(ev)
                || required_event_non_status_tags(ev, &cmd.id)? != pre_claim_non_status_tags
            {
                return Err(err_approval(format!(
                    "command '{}' executor altered non-status tags during claim/run",
                    cmd.id
                )));
            }
        } else {
            return Err(err_approval(format!(
                "command '{}' unexpected event kind '{}' during claim/run",
                cmd.id, ev.kind
            )));
        }
    }

    if in_post_claim && !saw_claim_put {
        return Err(err_approval(format!(
            "command '{}' has executor status tag mutation without claim NodePut",
            cmd.id
        )));
    }
    let live_claimed_by =
        body_claimed_by(&node.body).map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?;
    let expected_claimed_by = in_post_claim.then_some(executor_actor);
    if live_claimed_by != expected_claimed_by {
        return Err(err_approval(format!(
            "command '{}' live claimed_by does not match provenance",
            cmd.id
        )));
    }
    if pinned_command_fields(&node.body) != pre_claim_pinned {
        return Err(err_approval(format!(
            "command '{}' live body does not match pinned pre-claim provenance",
            cmd.id
        )));
    }
    if non_status_tags_from_slice(&node.tags) != pre_claim_non_status_tags {
        return Err(err_approval(format!(
            "command '{}' live non-status tags do not match pre-claim provenance",
            cmd.id
        )));
    }

    cmd.version = pre_claim_version;
    Ok(cmd)
}

/// Verifies `DoorClass::OneWay` human approval for an already-verified [`AgentCommandNode`] using
/// a single `node_get` of the referenced approval node (eliminating second-read TOCTOU), and
/// returns the trimmed `approved_by` principal.
///
/// Enforces `ctx.door == cmd.door == DoorClass::OneWay`, `cmd.id == ctx.command_id`,
/// `ctx.op.trim() == cmd.op == expected_op`, `cmd.params == *expected_params`, mandatory
/// `command_id`/`cmd_id`, non-empty `op` and `params_sha256` pins, and `min_role_floor` against
/// `policy.min_approver_role` plus both raw non-null `body.min_approver_role` and
/// `body.approval_policy.min_approver_role`. Inline human approvals require
/// `min_role_floor.max(PolicyRole::Owner)`. All returned errors are scrubbed via
/// [`redact_secrets`].
pub fn verify_pinned_one_way_approval(
    backend: &dyn StoreBackend,
    ctx: &CommandContext,
    cmd: &AgentCommandNode,
    expected_op: &str,
    expected_params: &Value,
    min_role_floor: PolicyRole,
) -> Result<String, AgentCommandError> {
    if ctx.door != DoorClass::OneWay || cmd.door != DoorClass::OneWay {
        return Err(err_approval(format!(
            "command '{}' ({expected_op}) requires door='one_way'",
            cmd.id
        )));
    }
    if cmd.id != ctx.command_id {
        return Err(err_approval(format!(
            "command '{}' does not match context command_id '{}'",
            cmd.id, ctx.command_id
        )));
    }
    if ctx.op.trim() != expected_op {
        return Err(err_approval(format!(
            "command '{}' context op '{}' does not match '{expected_op}'",
            cmd.id, ctx.op
        )));
    }
    if cmd.op != expected_op || &cmd.params != expected_params {
        return Err(err_approval(format!(
            "command '{}' op/params do not match executed '{expected_op}'",
            cmd.id
        )));
    }
    verify_one_way_approval_inner(
        backend,
        cmd,
        ctx.now_ms,
        Some(PinnedApprovalChecks { min_role_floor }),
    )
    .map_err(redact_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::redact::REDACTED;
    use serde_json::json;

    fn make_event(kind: &str, payload: Value) -> StoreEvent {
        StoreEvent {
            seq: 1,
            kind: kind.into(),
            actor: "agent:worker".into(),
            target: "cmd:t1".into(),
            payload,
            created_at: 1_000,
            client_op_id: None,
        }
    }

    #[test]
    fn pre_claim_actor_rule_is_strict() {
        assert!(is_allowed_pre_claim_actor("human:alice", "human:alice", DoorClass::TwoWay));
        assert!(!is_allowed_pre_claim_actor("human:alice", "human:bob", DoorClass::OneWay));
        assert!(!is_allowed_pre_claim_actor("human:alice", "agent:w", DoorClass::OneWay));
        assert!(is_allowed_pre_claim_actor("agent:w", "agent:w", DoorClass::TwoWay));
        assert!(is_allowed_pre_claim_actor("agent:w", "human:alice", DoorClass::OneWay));
        assert!(!is_allowed_pre_claim_actor("agent:w", "human:alice", DoorClass::TwoWay));
        assert!(!is_allowed_pre_claim_actor("agent:w", "agent:other", DoorClass::OneWay));
        assert!(!is_allowed_pre_claim_actor(STORE_PRINCIPAL, "human:alice", DoorClass::OneWay));
        assert!(is_allowed_pre_claim_actor(STORE_PRINCIPAL, STORE_PRINCIPAL, DoorClass::OneWay));
        assert!(!is_allowed_pre_claim_actor("agent:w", " human:alice ", DoorClass::OneWay));
        assert!(!is_allowed_pre_claim_actor("agent:w", "agent:w ", DoorClass::TwoWay));
        assert!(!is_allowed_pre_claim_actor("agent:w", "", DoorClass::OneWay));
    }

    #[test]
    fn status_only_tag_delta_rejects_legacy_and_non_status_payloads() {
        let added = StoreEventKind::NodeTagsAdded.as_str();
        assert!(is_status_only_tag_delta(&make_event(
            added,
            json!({ "delta": ["status:claimed", "status:running"] }),
        )));
        for bad in [
            json!({}),
            json!({ "delta": [] }),
            json!({ "delta": "status:running" }),
            json!({ "delta": [42] }),
            json!({ "delta": ["status:running", "door:one_way"] }),
            json!({ "delta": [" status:running"] }),
            json!({ "added": ["status:running"] }),
            json!({ "removed": ["status:queued"] }),
        ] {
            assert!(!is_status_only_tag_delta(&make_event(added, bad.clone())), "bad={bad}");
        }
    }

    #[test]
    fn put_body_claimed_by_and_pinned_fields_enforce_contract() {
        let put = StoreEventKind::NodePut.as_str();
        let omitted = make_event(put, json!({ "body_omitted": true, "body": { "op": "x" } }));
        assert!(required_put_body(&omitted, "cmd:t1").unwrap_err().message.contains("body_omitted"));
        assert!(required_put_body(&make_event(put, json!({ "body": [] })), "cmd:t1").is_err());
        assert!(required_put_body(&make_event(put, json!({})), "cmd:t1").is_err());

        assert_eq!(body_claimed_by(&json!({})), Ok(None));
        assert_eq!(body_claimed_by(&json!({ "claimed_by": null })), Ok(None));
        assert_eq!(body_claimed_by(&json!({ "claimed_by": "  " })), Ok(None));
        assert_eq!(body_claimed_by(&json!({ "claimed_by": " agent:w " })), Ok(Some("agent:w")));
        assert!(body_claimed_by(&json!({ "claimed_by": 7 })).is_err());

        let base = json!({ "op": "a", "door": "two_way", "params": { "k": 1 }, "client_op_id": "c1" });
        let changed = json!({ "op": "a", "door": "two_way", "params": { "k": 1 }, "client_op_id": "c2" });
        assert_ne!(pinned_command_fields(&base), pinned_command_fields(&changed));
        assert_eq!(
            pinned_command_fields(&json!({ "op": "a" })),
            pinned_command_fields(&json!({ "op": "a", "client_op_id": null })),
        );

        assert!(required_event_non_status_tags(&make_event(put, json!({})), "cmd:t1").is_err());
        assert!(
            required_event_non_status_tags(&make_event(put, json!({ "tags": [1] })), "cmd:t1")
                .is_err()
        );
        assert_eq!(
            required_event_non_status_tags(
                &make_event(put, json!({ "tags": ["agent_command", "status:queued"] })),
                "cmd:t1",
            )
            .unwrap(),
            BTreeSet::from(["agent_command".to_string()]),
        );
    }

    #[test]
    fn redact_err_scrubs_secrets_and_preserves_error_markers() {
        let secret = format!("pw_{}", "z".repeat(16));
        let raw = format!("store_members lookup failed: E_PERMISSION_DENIED postgres://u:{secret}@localhost/db");
        let err = AgentCommandError::new(E_APPROVAL_REQUIRED, raw.clone())
            .with_details(json!({ "cause": raw }));
        let scrubbed = redact_err(err);
        assert_eq!(scrubbed.code, E_APPROVAL_REQUIRED);
        assert!(scrubbed.message.contains("E_PERMISSION_DENIED"), "{}", scrubbed.message);
        assert!(!scrubbed.message.contains(&secret), "{}", scrubbed.message);
        assert!(scrubbed.message.contains(REDACTED), "{}", scrubbed.message);
        let cause = scrubbed.details.unwrap()["cause"].as_str().unwrap().to_string();
        assert!(!cause.contains(&secret), "{cause}");
    }
}
