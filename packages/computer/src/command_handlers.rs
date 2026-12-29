//! `agent_command` handlers for `packages/computer` (`computer.sessions.list`,
//! `computer.session.refresh_frame`, `computer.session.a11y`, `computer.session.action`,
//! `computer.session.stop`, `computer.approval.decide`).
//!
//! Reuses [`SessionManager`] and `host::approval` tenancy/owner checks with zero duplication,
//! uploads captured frames into Store blobs (`/api/v1/blobs/<sha256>`), verifies server-stamped
//! `cmd.owner` + `StoreEvent` provenance so peer `agent:*` callers cannot spoof human approvals
//! or control other agents' sessions, and enforces `DoorClass::OneWay` + `op` + `params_sha256`
//! human approval pinning on mutating/destructive operations.

use crate::contract::{
    ActArgs, ActKind, ControlAction, HostStopParams, LiveA11yParams, LiveFrameParams,
    NavigateAction, NavigateArgs, ScreenshotArgs, SessionState, SnapshotArgs, TakeoverInputKind,
    TakeoverInputParams,
};
use crate::framing::sanitize_untrusted_text;
use crate::host::approval::{
    is_active_multi_user_owner, read_store_tenancy, ANSWER_APPROVE, ANSWER_DENY,
    ATTENTION_DECISION, EVENT_DECISION_RESOLVED, INBOX_KIND_DECISION_REQUEST, STATUS_RESPONDED,
    TAG_ATTENTION_PREFIX, TAG_INBOX, TAG_STATUS_RESPONDED, TAG_TASK, TRIGGER_HOST_OPEN,
    TRIGGER_SAFETY_DECISION,
};
use crate::imaging::ImageEncoding;
use crate::rendezvous::is_valid_session_id;
use crate::session::{CallContext, SessionManager, SessionSummary};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use impromptu_core::agent::Part;
use impromptu_core::redact::redact_secrets;
use impromptu_core::state::{
    canonical_caller_principal, is_human_principal, resolve_command_backend, sha256_hex_json,
    AgentCommandError, AgentCommandNode, AgentCommandResult,
    Caller, CommandContext, CommandHandler, CommandHandlerRegistry, CommitError, CommitMeta,
    CommitOp, CommitPrivilege, CommitProvenance, EventFilter, EventQuery, Node, NodeQuery,
    OneWayApprovalVerifier, Precondition, StoreBackend, StoreBackendExt, StoreEvent,
    StoreEventKind, StoreFileAction, StoreFileResult, DEFAULT_HUMAN_PRINCIPAL,
    E_APPROVAL_REQUIRED, E_HANDLER_FAILED, E_INVALID_COMMAND, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::sync::Arc;
use zeroize::Zeroizing;

pub const OP_COMPUTER_SESSIONS_LIST: &str = "computer.sessions.list";
pub const OP_COMPUTER_SESSION_REFRESH_FRAME: &str = "computer.session.refresh_frame";
pub const OP_COMPUTER_SESSION_A11Y: &str = "computer.session.a11y";
pub const OP_COMPUTER_SESSION_ACTION: &str = "computer.session.action";
pub const OP_COMPUTER_SESSION_STOP: &str = "computer.session.stop";
pub const OP_COMPUTER_APPROVAL_DECIDE: &str = "computer.approval.decide";

const BLOB_DIR_PREFIX: &str = "blobs";
const BLOB_NODE_PREFIX: &str = "blob:";
const BLOB_REF_TAG: &str = "blob_ref";
const STATUS_PENDING: &str = "pending";
const TAG_STATUS_PREFIX: &str = "status:";
const TAG_STATUS_PENDING: &str = "status:pending";
const MAX_FRAME_BLOB_BYTES: usize = 8 * 1024 * 1024;
const MAX_APPROVALS_LIST: usize = 50;
const MAX_APPROVALS_SCAN: usize = 200;
const MAX_ACTION_LOG_SUMMARY: usize = 20;
const MAX_INPUT_BATCH: usize = 16;

/// Host runtime dependencies supplied to `computer.*` [`CommandHandler`]s.
#[derive(Clone)]
pub struct ComputerCommandRuntime {
    pub manager: SessionManager,
    pub approval_verifier: Arc<dyn OneWayApprovalVerifier>,
}

impl ComputerCommandRuntime {
    pub fn new(
        manager: SessionManager,
        approval_verifier: Arc<dyn OneWayApprovalVerifier>,
    ) -> Self {
        Self {
            manager,
            approval_verifier,
        }
    }
}

fn err_invalid(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_INVALID_COMMAND, msg)
}

fn err_failed(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_HANDLER_FAILED, msg)
}

const REVOKED_PRINCIPAL_TAGS: &[&str] = &[
    "status:suspended",
    "role:revoked",
    "rbac:denied",
    "status:revoked",
    "revoked",
    "disabled",
    "status:disabled",
];

fn err_approval(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, redact_secrets(&msg.into()))
}

fn parse_params_object(params: &Value) -> Result<&Map<String, Value>, AgentCommandError> {
    params
        .as_object()
        .ok_or_else(|| err_invalid("command params must be a JSON object"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn query_target_events_bounded(
    store: &dyn StoreBackend,
    target_id: &str,
) -> Result<Vec<StoreEvent>, AgentCommandError> {
    const PAGE_LIMIT: usize = 500;
    const MAX_PAGES: usize = 20;
    let mut out = Vec::new();
    let mut since_seq = 0u64;
    for _ in 0..MAX_PAGES {
        let batch = store
            .events_query(EventQuery {
                since_seq,
                any_of: vec![EventFilter {
                    targets: vec![target_id.to_string()],
                    ..Default::default()
                }],
                limit: Some(PAGE_LIMIT),
                ..Default::default()
            })
            .map_err(|e| err_approval(format!("command provenance lookup failed: {e}")))?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            if last.seq <= since_seq {
                return Err(err_approval(format!(
                    "event history for '{target_id}' did not advance seq ({} <= {since_seq})",
                    last.seq
                )));
            }
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(err_approval(format!(
        "event history for '{target_id}' exceeded maximum bounded pages"
    )))
}

fn node_is_deleted_or_revoked(node: &Node) -> bool {
    node.deleted
        || node.tags.iter().any(|tag| {
            let clean = tag.trim();
            REVOKED_PRINCIPAL_TAGS
                .iter()
                .any(|rev| clean.eq_ignore_ascii_case(rev))
        })
}

fn verify_principal_not_revoked(
    store: &dyn StoreBackend,
    principal: &str,
) -> Result<(), AgentCommandError> {
    let p = principal.trim();
    if p.is_empty() {
        return Err(err_approval("principal must not be empty"));
    }
    let exact = store
        .node_get(p)
        .map_err(|e| err_approval(format!("actor lookup failed: {e}")))?;
    let lc = p.to_ascii_lowercase();
    let lower = if lc != p {
        store
            .node_get(&lc)
            .map_err(|e| err_approval(format!("actor lookup failed: {e}")))?
    } else {
        None
    };
    if exact.as_ref().is_some_and(node_is_deleted_or_revoked)
        || lower.as_ref().is_some_and(node_is_deleted_or_revoked)
    {
        return Err(err_approval(format!("principal '{p}' is disabled/revoked")));
    }
    Ok(())
}

fn verify_active_human_owner(
    store: &dyn StoreBackend,
    principal: &str,
) -> Result<(), AgentCommandError> {
    let p = principal.trim();
    if !is_human_principal(p) {
        return Err(err_approval(format!(
            "principal '{p}' is not a canonical human:* principal"
        )));
    }
    verify_principal_not_revoked(store, p)?;
    let tenancy = read_store_tenancy(store)
        .map_err(|e| err_approval(format!("tenancy lookup failed: {e}")))?;
    if tenancy.multi_user {
        if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err(err_approval(
                "multi-user Store forbids implicit human:owner principal",
            ));
        }
        let ok = is_active_multi_user_owner(store, tenancy, p)
            .map_err(|e| err_approval(format!("owner authorization failed: {e}")))?;
        if !ok {
            return Err(err_approval(format!(
                "human principal '{p}' is not an active Store Owner"
            )));
        }
    }
    Ok(())
}

fn pinned_command_fields(body: &Value) -> (Value, Value, Value, Value, Value) {
    (
        body.get("op").cloned().unwrap_or(Value::Null),
        body.get("door").cloned().unwrap_or(Value::Null),
        body.get("params").cloned().unwrap_or(Value::Null),
        body.get("approval").cloned().unwrap_or(Value::Null),
        body.get("client_op_id").cloned().unwrap_or(Value::Null),
    )
}

fn required_put_body<'a>(
    ev: &'a StoreEvent,
    cmd_id: &str,
) -> Result<&'a Value, AgentCommandError> {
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
        .filter(|t| !t.starts_with("status:"))
        .cloned()
        .collect()
}

fn required_event_non_status_tags(
    ev: &StoreEvent,
    cmd_id: &str,
) -> Result<BTreeSet<String>, AgentCommandError> {
    let arr = ev
        .payload
        .get("tags")
        .and_then(Value::as_array)
        .ok_or_else(|| {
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
        if !tag.starts_with("status:") {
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
            .all(|item| item.as_str().is_some_and(|t| t.starts_with("status:")))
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

fn verify_non_human_session_owner(
    owner: &str,
    session_id: Option<&str>,
    host_agent: &str,
    manager: &SessionManager,
) -> Result<(), AgentCommandError> {
    let owner = owner.trim();
    if is_human_principal(owner) {
        return Ok(());
    }
    if let Some(sid) = session_id {
        if let Some(sess_owner) = manager.session_owner(sid) {
            if sess_owner != owner {
                return Err(err_approval(format!(
                    "caller '{owner}' cannot control computer session '{sid}' owned by '{sess_owner}'"
                )));
            }
        } else if manager.session_summary(sid).is_some() && owner != host_agent {
            return Err(err_approval(format!(
                "caller '{owner}' cannot control host-owned computer session '{sid}'"
            )));
        }
    }
    Ok(())
}

/// Loads `ctx.command_id`, verifies server-stamped `StoreEvent` provenance for `cmd.owner`
/// (preventing peer `agent:*` spoofing or pre-claim/claim-time tampering), adjusts `cmd.version`
/// to the verified `pre_claim_version` for downstream `verify_one_way_approval`, and enforces
/// `cmd.owner` authorization against the Store and any targeted computer session.
fn load_and_verify_command(
    ctx: &CommandContext,
    expected_op: &str,
    expected_params: &Value,
    session_id: Option<&str>,
    manager: &SessionManager,
) -> Result<AgentCommandNode, AgentCommandError> {
    let store_arc = resolve_command_backend(&ctx.store);
    let ctx_store = store_arc.as_ref();
    let node = ctx_store
        .node_get(&ctx.command_id)
        .map_err(|e| err_approval(format!("command lookup failed: {e}")))?
        .filter(|n| !n.deleted)
        .ok_or_else(|| err_approval(format!("command '{}' not found", ctx.command_id)))?;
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
    verify_principal_not_revoked(ctx_store, &owner)?;

    let events = query_target_events_bounded(ctx_store, &cmd.id)?;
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
        || create_ev
            .payload
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            != Some(owner.as_str())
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

    // Track the latest pre-claim version and ensure executor lifecycle commits never alter
    // pinned `(op, door, params, approval, client_op_id)`, owner, claimed_by, or non-status tags.
    let mut pre_claim_version = 1u64;
    let mut pre_claim_pinned = pinned_command_fields(create_body);
    let mut pre_claim_non_status_tags = required_event_non_status_tags(create_ev, &cmd.id)?;
    let executor_actor = ctx.agent_principal.trim();
    let mut in_post_claim = false;
    let mut saw_claim_put = false;

    for &(ev, ver) in &mutating[1..] {
        if !in_post_claim {
            let is_put = ev.kind == StoreEventKind::NodePut.as_str();
            let is_claimed_put = if is_put {
                let body = required_put_body(ev, &cmd.id)?;
                body_claimed_by(body)
                    .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?
                    .is_some()
            } else {
                false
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
                if is_put {
                    if ev
                        .payload
                        .get("owner")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        != Some(owner.as_str())
                    {
                        return Err(err_approval(format!(
                            "command '{}' owner changed before claim",
                            cmd.id
                        )));
                    }
                    let body = required_put_body(ev, &cmd.id)?;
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
            if ev
                .payload
                .get("owner")
                .and_then(Value::as_str)
                .map(str::trim)
                != Some(owner.as_str())
            {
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
    let live_claimed_by = body_claimed_by(&node.body)
        .map_err(|e| err_approval(format!("command '{}' {e}", cmd.id)))?;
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

    if is_human_principal(&owner) {
        verify_active_human_owner(ctx_store, &owner)?;
    } else {
        verify_non_human_session_owner(&owner, session_id, &ctx.agent_principal, manager)?;
    }

    cmd.version = pre_claim_version;
    Ok(cmd)
}

fn require_owner_min_approver_role(
    lookup_id: &str,
    body: &Value,
) -> Result<(), AgentCommandError> {
    let policy_obj = match body.get("approval_policy").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(v.as_object().ok_or_else(|| {
            err_approval(format!(
                "approval node '{lookup_id}' approval_policy must be a JSON object"
            ))
        })?),
    };
    for raw in [
        body.get("min_approver_role"),
        policy_obj.and_then(|obj| obj.get("min_approver_role")),
    ]
    .into_iter()
    .flatten()
    .filter(|v| !v.is_null())
    {
        let role_str = raw.as_str().ok_or_else(|| {
            err_approval(format!(
                "approval node '{lookup_id}' min_approver_role must be a string"
            ))
        })?;
        let trimmed = role_str.trim();
        if !trimmed.eq_ignore_ascii_case("owner") {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' min_approver_role '{trimmed}' must be 'owner'"
            )));
        }
    }
    Ok(())
}

fn approval_nodes_match(pre: Option<&Node>, post: Option<&Node>) -> bool {
    match (pre, post) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.deleted == b.deleted
                && a.version == b.version
                && a.owner == b.owner
                && a.tags == b.tags
                && a.body == b.body
        }
        _ => false,
    }
}

/// Verifies `DoorClass::OneWay` human approval (`verify_one_way_approval`) bracketed by
/// `pre`/`post` approval-node reads, plus mandatory `command_id`/`cmd_id`, `op`, `params_sha256`,
/// and `min_approver_role == "owner"` pinning on any referenced Store approval/inbox node, as well
/// as active Store Owner status for trimmed `approved_by`.
fn verify_pinned_one_way_approval(
    ctx: &CommandContext,
    cmd: &AgentCommandNode,
    expected_op: &str,
    params: &Value,
    verifier: &dyn OneWayApprovalVerifier,
) -> Result<String, AgentCommandError> {
    let store_arc = resolve_command_backend(&ctx.store);
    let ctx_store = store_arc.as_ref();
    if ctx.door != DoorClass::OneWay || cmd.door != DoorClass::OneWay {
        return Err(err_approval(format!(
            "command '{}' op '{expected_op}' requires door='one_way'",
            cmd.id
        )));
    }
    if ctx.op.trim() != expected_op || cmd.op != expected_op || &cmd.params != params {
        return Err(err_approval(format!(
            "command '{}' op/params do not match executed '{expected_op}'",
            cmd.id
        )));
    }

    let pre_lookup = cmd.approval.as_ref().map(|appr| {
        let ref_id = appr.approval_ref.trim();
        let lookup_id = ref_id.strip_prefix("node:").unwrap_or(ref_id);
        ctx_store.node_get(lookup_id)
    });

    // Keep passing raw `&ctx.store` so `StoreOneWayApprovalVerifier` matches the
    // raw-backend pointer binding in `store_for_command_backend`.
    verifier
        .verify_one_way_approval(&ctx.store, cmd, ctx.now_ms)
        .map_err(|mut e| {
            e.message = redact_secrets(&e.message);
            e
        })?;

    let appr = cmd
        .approval
        .as_ref()
        .ok_or_else(|| err_approval("missing verified human approval"))?;
    let approved_by = appr.approved_by.trim();
    verify_active_human_owner(ctx_store, approved_by)?;

    let ref_id = appr.approval_ref.trim();
    let lookup_id = ref_id.strip_prefix("node:").unwrap_or(ref_id);
    let ref_is_store_node = ref_id.starts_with("inbox:")
        || ref_id.starts_with("approval:")
        || ref_id.starts_with("node:");
    let pre_anode = pre_lookup
        .ok_or_else(|| err_approval("missing verified human approval"))?
        .map_err(|e| err_approval(format!("approval node lookup failed: {e}")))?;

    if let Some(ref anode) = pre_anode {
        if anode.deleted {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' is deleted"
            )));
        }
        let target_cmd = anode
            .body
            .get("command_id")
            .or_else(|| anode.body.get("cmd_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                err_approval(format!(
                    "approval node '{lookup_id}' is missing mandatory command_id"
                ))
            })?;
        if target_cmd != cmd.id {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' targets '{target_cmd}', not '{}'",
                cmd.id
            )));
        }
        let op_pinned = anode
            .body
            .get("op")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if op_pinned != Some(expected_op) {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' must pin op '{expected_op}'"
            )));
        }
        let expected_sha = sha256_hex_json(params);
        let psha = anode
            .body
            .get("params_sha256")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                err_approval(format!(
                    "approval node '{lookup_id}' missing mandatory params_sha256 pin"
                ))
            })?;
        if !psha.eq_ignore_ascii_case(&expected_sha) {
            return Err(err_approval(format!(
                "approval node '{lookup_id}' params_sha256 mismatch"
            )));
        }
        require_owner_min_approver_role(lookup_id, &anode.body)?;
    }

    let post_anode = ctx_store
        .node_get(lookup_id)
        .map_err(|e| err_approval(format!("approval node lookup failed: {e}")))?;
    if !approval_nodes_match(pre_anode.as_ref(), post_anode.as_ref()) {
        return Err(err_approval(format!(
            "approval node '{lookup_id}' changed during verification"
        )));
    }
    if post_anode.is_none()
        && (ref_is_store_node
            || !is_human_principal(&cmd.owner)
            || cmd.owner.trim() != approved_by)
    {
        return Err(err_approval(format!(
            "missing required Store approval node '{lookup_id}'"
        )));
    }
    Ok(approved_by.to_string())
}

fn store_frame_blob(
    store: &dyn StoreBackend,
    caller: &Caller,
    bytes: &[u8],
    mime_type: &str,
    filename: &str,
) -> Result<String, AgentCommandError> {
    if bytes.is_empty() {
        return Err(err_failed("captured frame is empty"));
    }
    if bytes.len() > MAX_FRAME_BLOB_BYTES {
        return Err(err_failed("captured frame exceeds 8 MiB blob limit"));
    }
    let sha = sha256_hex(bytes);
    let node_id = format!("{BLOB_NODE_PREFIX}{sha}");
    let rel_path = format!("{BLOB_DIR_PREFIX}/{sha}");

    if let Some(existing) = store
        .node_get(&node_id)
        .map_err(|e| err_failed(format!("blob lookup failed: {e}")))?
        .filter(|n| !n.deleted)
    {
        if !existing.has_tag(BLOB_REF_TAG) {
            return Err(err_failed(format!(
                "existing node '{node_id}' is not a blob_ref"
            )));
        }
        store
            .checked_file_action(
                &rel_path,
                StoreFileAction::Write {
                    data: bytes.to_vec(),
                    overwrite: false,
                },
            )
            .map_err(|e| err_failed(format!("store blob write failed: {e}")))?;
        return Ok(sha);
    }

    match store.checked_file_action(
        &rel_path,
        StoreFileAction::Write {
            data: bytes.to_vec(),
            overwrite: false,
        },
    ) {
        Ok(StoreFileResult::Written { .. }) => {}
        Ok(_) => return Err(err_failed("unexpected store file_action result")),
        Err(e) => return Err(err_failed(format!("store blob write failed: {e}"))),
    }

    let now_ms = store.now_ms();
    let pointer_body = json!({
        "id": sha,
        "path": rel_path,
        "mime_type": mime_type,
        "filename": filename,
        "size_bytes": i64::try_from(bytes.len()).unwrap_or(i64::MAX),
        "created_ms": now_ms,
    });
    let commit_res = store.commit_with_meta(
        &caller.principal,
        &[Precondition::NodeVersion {
            id: node_id.clone(),
            expected: 0,
        }],
        &[CommitOp::PutNode {
            id: Some(node_id),
            tags: vec![BLOB_REF_TAG.to_string()],
            owner: OMITTED_ACTOR.to_string(),
            body: pointer_body,
        }],
        &CommitMeta::default(),
    );
    match commit_res {
        Ok(_) | Err(CommitError::PreconditionFailed(_)) => Ok(sha),
        Err(e) => Err(err_failed(format!("blob_ref commit failed: {e}"))),
    }
}

fn compact_session_json(summary: &SessionSummary) -> Result<Value, AgentCommandError> {
    let mut val =
        serde_json::to_value(summary).map_err(|e| err_failed(format!("serialize session: {e}")))?;
    if let Some(Value::Array(log)) = val.get_mut("action_log") {
        if log.len() > MAX_ACTION_LOG_SUMMARY {
            let drop_n = log.len() - MAX_ACTION_LOG_SUMMARY;
            log.drain(..drop_n);
        }
    }
    Ok(val)
}

fn is_computer_approval_trigger(trigger: &str) -> bool {
    matches!(trigger, TRIGGER_HOST_OPEN | TRIGGER_SAFETY_DECISION)
}

fn list_pending_computer_approvals(store: &dyn StoreBackend, now_ms: i64) -> Result<Vec<Value>, AgentCommandError> {
    let nodes = store
        .node_query(NodeQuery {
            tags: vec![TAG_INBOX.to_string(), "status:pending".to_string()],
            limit: Some(MAX_APPROVALS_SCAN),
            ..Default::default()
        })
        .map_err(|e| err_failed(format!("query pending approvals: {e}")))?;
    let mut out = Vec::new();
    for n in nodes {
        if out.len() >= MAX_APPROVALS_LIST {
            break;
        }
        if n.deleted {
            continue;
        }
        if n.body.get("inbox_kind").and_then(Value::as_str) != Some(INBOX_KIND_DECISION_REQUEST) {
            continue;
        }
        let Some(meta) = n.body.get("metadata").and_then(Value::as_object) else {
            continue;
        };
        let Some(trigger) = meta.get("trigger").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if !is_computer_approval_trigger(trigger) {
            continue;
        }
        let expires_at_ms = meta.get("expires_at_ms").and_then(Value::as_i64).unwrap_or(0);
        if expires_at_ms <= 0 || expires_at_ms < now_ms {
            continue;
        }
        out.push(json!({
            "approval_id": n.id,
            "trigger": trigger,
            "session_id": meta.get("session_id").cloned().unwrap_or(Value::Null),
            "tool": meta.get("tool").and_then(Value::as_str).unwrap_or(""),
            "principal": meta.get("principal").and_then(Value::as_str).unwrap_or(""),
            "title": n.body.get("title").and_then(Value::as_str).unwrap_or("Confirm computer action"),
            "prompt": n.body.get("prompt").and_then(Value::as_str).unwrap_or(""),
            "expires_at_ms": expires_at_ms,
            "created_at": n.body.get("created_at").and_then(Value::as_i64).unwrap_or(0),
            "node_version": n.version,
        }));
    }
    Ok(out)
}

fn require_valid_session_id(obj: &Map<String, Value>) -> Result<String, AgentCommandError> {
    let sid = obj
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err_invalid("params must include non-empty 'session_id'"))?;
    if !is_valid_session_id(sid) {
        return Err(err_invalid(format!("invalid session_id '{sid}'")));
    }
    Ok(sid.to_string())
}

fn optional_valid_session_id(
    obj: &Map<String, Value>,
) -> Result<Option<String>, AgentCommandError> {
    match obj.get("session_id") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let sid = v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| err_invalid("session_id must be a non-empty string"))?;
            if !is_valid_session_id(sid) {
                return Err(err_invalid(format!("invalid session_id '{sid}'")));
            }
            Ok(Some(sid.to_string()))
        }
    }
}

fn resolve_authorized_sessions_for_caller(
    manager: &SessionManager,
    cmd_owner: &str,
    host_agent: &str,
) -> Vec<SessionSummary> {
    let is_human = is_human_principal(cmd_owner);
    manager
        .list_summaries()
        .into_iter()
        .filter(|s| {
            if is_human {
                return true;
            }
            match manager.session_owner(&s.session_id) {
                Some(owner) => owner == cmd_owner,
                None => cmd_owner == host_agent,
            }
        })
        .collect()
}

/// `computer.sessions.list` (`DoorClass::Read`).
pub struct ComputerSessionsListHandler {
    runtime: Arc<ComputerCommandRuntime>,
}

impl CommandHandler for ComputerSessionsListHandler {
    fn op(&self) -> &str {
        OP_COMPUTER_SESSIONS_LIST
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let store_arc = resolve_command_backend(&ctx.store);
            let ctx_store = store_arc.as_ref();
            let obj = parse_params_object(&params)?;
            let filter_sid = optional_valid_session_id(obj)?;
            let cmd = load_and_verify_command(
                ctx,
                OP_COMPUTER_SESSIONS_LIST,
                &params,
                filter_sid.as_deref(),
                &self.runtime.manager,
            )?;
            let mut sessions = Vec::new();
            for s in resolve_authorized_sessions_for_caller(
                &self.runtime.manager,
                &cmd.owner,
                &ctx.agent_principal,
            ) {
                if filter_sid.as_deref().is_some_and(|want| s.session_id != want) {
                    continue;
                }
                sessions.push(compact_session_json(&s)?);
            }
            let approvals = if is_human_principal(&cmd.owner) {
                list_pending_computer_approvals(ctx_store, ctx.now_ms)?
            } else {
                Vec::new()
            };
            Ok(json!({
                "ok": true,
                "sessions": sessions,
                "approvals": approvals,
            }))
        })
    }
}

/// `computer.session.refresh_frame` (`DoorClass::Read`).
///
/// Captures a live frame for `session_id` (or falls back to listing authorized sessions when
/// `session_id` is omitted), uploads PNG/WebP bytes into Store blobs, and returns the
/// `/api/v1/blobs/<sha256>` reference without returning raw base64 payloads.
pub struct ComputerSessionRefreshFrameHandler {
    runtime: Arc<ComputerCommandRuntime>,
}

impl CommandHandler for ComputerSessionRefreshFrameHandler {
    fn op(&self) -> &str {
        OP_COMPUTER_SESSION_REFRESH_FRAME
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let store_arc = resolve_command_backend(&ctx.store);
            let ctx_store = store_arc.as_ref();
            let obj = parse_params_object(&params)?;
            let opt_sid = optional_valid_session_id(obj)?;
            let cmd = load_and_verify_command(
                ctx,
                OP_COMPUTER_SESSION_REFRESH_FRAME,
                &params,
                opt_sid.as_deref(),
                &self.runtime.manager,
            )?;
            let Some(sid) = opt_sid else {
                let mut sessions = Vec::new();
                for s in resolve_authorized_sessions_for_caller(
                    &self.runtime.manager,
                    &cmd.owner,
                    &ctx.agent_principal,
                ) {
                    sessions.push(compact_session_json(&s)?);
                }
                let approvals = if is_human_principal(&cmd.owner) {
                    list_pending_computer_approvals(ctx_store, ctx.now_ms)?
                } else {
                    Vec::new()
                };
                return Ok(json!({
                    "ok": true,
                    "sessions": sessions,
                    "approvals": approvals,
                }));
            };

            let format = match obj
                .get("format")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                None | Some("png") => ImageEncoding::Png,
                Some("webp") => ImageEncoding::Webp,
                Some(other) => {
                    return Err(err_invalid(format!(
                        "unsupported image format '{other}': expected 'png' or 'webp'"
                    )))
                }
            };
            let max_width = obj
                .get("max_width")
                .and_then(Value::as_u64)
                .map(|n| u32::try_from(n).unwrap_or(4096));
            let max_height = obj
                .get("max_height")
                .and_then(Value::as_u64)
                .map(|n| u32::try_from(n).unwrap_or(4096));

            let caller = Caller::raw(cmd.owner.clone());
            if is_human_principal(&cmd.owner) {
                let live = self
                    .runtime
                    .manager
                    .handle_live_frame(LiveFrameParams {
                        session_id: sid.clone(),
                        format: Some(format),
                        max_width,
                        max_height,
                        actor: Some(cmd.owner.clone()),
                    })
                    .await
                    .map_err(err_failed)?;
                let b64 = Zeroizing::new(live.data_base64);
                let bytes = Zeroizing::new(
                    B64.decode(b64.as_bytes())
                        .map_err(|e| err_failed(format!("decode captured frame base64: {e}")))?,
                );
                let ext = if live.mime_type == "image/webp" {
                    "webp"
                } else {
                    "png"
                };
                let fname = format!("{sid}-seq-{}.{ext}", live.frame_seq);
                let sha = store_frame_blob(ctx_store, &caller, &bytes, &live.mime_type, &fname)?;
                let blob_url = format!("/api/v1/blobs/{sha}");
                return Ok(json!({
                    "ok": true,
                    "session_id": live.session_id,
                    "frame_seq": live.frame_seq,
                    "mime_type": live.mime_type,
                    "width": live.width,
                    "height": live.height,
                    "state": live.state,
                    "backend": live.backend,
                    "tainted": live.tainted,
                    "cursor_norm": live.cursor_norm,
                    "target": live.target,
                    "blob_sha256": sha,
                    "blob_id": format!("{BLOB_NODE_PREFIX}{sha}"),
                    "blob_url": blob_url,
                    "frame_url": blob_url,
                }));
            }

            let draw_cursor = obj
                .get("draw_cursor")
                .and_then(Value::as_bool);
            let outcome = self
                .runtime
                .manager
                .handle_screenshot(
                    ScreenshotArgs {
                        session_id: Some(sid.clone()),
                        format: Some(format),
                        draw_cursor,
                        display_id: None,
                    },
                    &CallContext {
                        principal: Some(cmd.owner.clone()),
                        turn: 0,
                        cancel: ctx.cancellation.clone(),
                        is_subagent: false,
                    },
                )
                .await
                .map_err(err_failed)?;
            let (mime_type, b64_data) = outcome
                .parts
                .into_iter()
                .find_map(|p| match p {
                    Part::InlineData {
                        mime_type,
                        data_base64,
                    } => Some((mime_type, data_base64)),
                    _ => None,
                })
                .ok_or_else(|| err_failed("screenshot produced no inline image bytes"))?;
            let bytes = Zeroizing::new(
                B64.decode(b64_data.as_bytes())
                    .map_err(|e| err_failed(format!("decode screenshot base64: {e}")))?,
            );
            let ext = if mime_type == "image/webp" {
                "webp"
            } else {
                "png"
            };
            let fname = format!("{sid}-agent.{ext}");
            let sha = store_frame_blob(ctx_store, &caller, &bytes, &mime_type, &fname)?;
            let blob_url = format!("/api/v1/blobs/{sha}");
            let mut receipt: Value =
                serde_json::from_str(&outcome.text).unwrap_or_else(|_| json!({ "session_id": sid }));
            if let Some(m) = receipt.as_object_mut() {
                m.insert("ok".into(), json!(true));
                m.insert("blob_sha256".into(), json!(sha));
                m.insert("blob_id".into(), json!(format!("{BLOB_NODE_PREFIX}{sha}")));
                m.insert("blob_url".into(), json!(blob_url.clone()));
                m.insert("frame_url".into(), json!(blob_url));
            }
            Ok(receipt)
        })
    }
}

/// `computer.session.a11y` (`DoorClass::Read`).
pub struct ComputerSessionA11yHandler {
    runtime: Arc<ComputerCommandRuntime>,
}

impl CommandHandler for ComputerSessionA11yHandler {
    fn op(&self) -> &str {
        OP_COMPUTER_SESSION_A11Y
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::Read
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let obj = parse_params_object(&params)?;
            let sid = require_valid_session_id(obj)?;
            let cmd = load_and_verify_command(
                ctx,
                OP_COMPUTER_SESSION_A11Y,
                &params,
                Some(&sid),
                &self.runtime.manager,
            )?;
            let interactive_only = obj
                .get("interactive_only")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_nodes = obj
                .get("max_nodes")
                .and_then(Value::as_u64)
                .map(|n| usize::try_from(n).unwrap_or(400).clamp(1, 400));

            if is_human_principal(&cmd.owner) {
                let a11y = self
                    .runtime
                    .manager
                    .handle_live_a11y(LiveA11yParams {
                        session_id: sid,
                        interactive_only,
                        max_nodes,
                        actor: Some(cmd.owner),
                    })
                    .await
                    .map_err(err_failed)?;
                let val = serde_json::to_value(&a11y)
                    .map_err(|e| err_failed(format!("serialize a11y: {e}")))?;
                return Ok(json!({ "ok": true, "a11y": val }));
            }

            let outcome = self
                .runtime
                .manager
                .handle_snapshot(
                    SnapshotArgs {
                        session_id: Some(sid.clone()),
                        interactive_only,
                        max_nodes,
                        max_bytes: None,
                    },
                    &CallContext {
                        principal: Some(cmd.owner),
                        turn: 0,
                        cancel: ctx.cancellation.clone(),
                        is_subagent: false,
                    },
                )
                .await
                .map_err(err_failed)?;
            let (header_line, tree_body) = outcome
                .text
                .split_once('\n')
                .unwrap_or((outcome.text.as_str(), ""));
            let header: Value = serde_json::from_str(header_line).unwrap_or_else(|_| json!({}));
            Ok(json!({
                "ok": true,
                "a11y": {
                    "session_id": sid,
                    "available": true,
                    "node_count": header.get("node_count").and_then(Value::as_u64).unwrap_or(0),
                    "truncated": header.get("truncated").and_then(Value::as_bool).unwrap_or(false),
                    "tree_text": sanitize_untrusted_text(tree_body),
                    "action_log": [],
                }
            }))
        })
    }
}

fn parse_control_action(raw: &str) -> Result<ControlAction, AgentCommandError> {
    match raw.trim() {
        "pause" => Ok(ControlAction::Pause),
        "takeover" => Ok(ControlAction::Takeover),
        "resume" => Ok(ControlAction::Resume),
        "stop" | "close" => Ok(ControlAction::Close),
        "revoke" => Ok(ControlAction::Revoke),
        other => Err(err_invalid(format!("unsupported control action '{other}'"))),
    }
}

/// `computer.session.action` (`DoorClass::OneWay` + `op`/`params_sha256` human approval pinned).
///
/// Supports session control (`pause`, `takeover`, `resume`, `stop`/`close`, `revoke`,
/// `pause_all`), interactive human takeover input (`events` / `takeover_input`), `act`
/// (`click`, `type`, `key`, `scroll`, ...), and `navigate` (`goto`, `back`, ...).
pub struct ComputerSessionActionHandler {
    runtime: Arc<ComputerCommandRuntime>,
}

impl CommandHandler for ComputerSessionActionHandler {
    fn op(&self) -> &str {
        OP_COMPUTER_SESSION_ACTION
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let obj = parse_params_object(&params)?;
            let opt_sid = optional_valid_session_id(obj)?;
            let cmd = load_and_verify_command(
                ctx,
                OP_COMPUTER_SESSION_ACTION,
                &params,
                opt_sid.as_deref(),
                &self.runtime.manager,
            )?;
            let approved_by = verify_pinned_one_way_approval(
                ctx,
                &cmd,
                OP_COMPUTER_SESSION_ACTION,
                &params,
                self.runtime.approval_verifier.as_ref(),
            )?;

            let kind = obj
                .get("kind")
                .or_else(|| obj.get("mode"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let reason = obj
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if kind == Some("pause_all")
                || obj.get("action").and_then(Value::as_str) == Some("pause_all")
            {
                if !is_human_principal(&cmd.owner) && cmd.owner != approved_by {
                    // Approved by human owner: filter to sessions owned by cmd.owner or all if human.
                }
                let eligible = resolve_authorized_sessions_for_caller(
                    &self.runtime.manager,
                    &cmd.owner,
                    &ctx.agent_principal,
                );
                let mut paused = Vec::new();
                let mut errors = Vec::new();
                for s in eligible {
                    if matches!(s.state, SessionState::Closed | SessionState::Takeover) {
                        continue;
                    }
                    match self
                        .runtime
                        .manager
                        .control(
                            Some(&s.session_id),
                            ControlAction::Pause,
                            Some(reason.unwrap_or("stop_driving")),
                            Some(&approved_by),
                        )
                        .await
                    {
                        Ok(_) => paused.push(s.session_id),
                        Err(e) => errors.push(json!({ "session_id": s.session_id, "error": e })),
                    }
                }
                return Ok(json!({
                    "ok": errors.is_empty(),
                    "paused": paused,
                    "errors": errors,
                }));
            }

            if let Some(events_val) = obj.get("events") {
                let sid = require_valid_session_id(obj)?;
                let arr = events_val
                    .as_array()
                    .ok_or_else(|| err_invalid("takeover 'events' must be an array"))?;
                if arr.is_empty() || arr.len() > MAX_INPUT_BATCH {
                    return Err(err_invalid(format!(
                        "takeover 'events' must have 1..={MAX_INPUT_BATCH} items"
                    )));
                }
                let mut dispatched = 0usize;
                let mut last_cursor = Value::Null;
                for ev in arr {
                    let mut ev_obj = ev
                        .as_object()
                        .ok_or_else(|| err_invalid("each takeover event must be a JSON object"))?
                        .clone();
                    ev_obj.insert("session_id".into(), json!(sid));
                    ev_obj.insert("actor".into(), json!(approved_by));
                    let mut parsed: TakeoverInputParams =
                        serde_json::from_value(Value::Object(ev_obj))
                            .map_err(|e| err_invalid(format!("invalid takeover input event: {e}")))?;
                    let res = self
                        .runtime
                        .manager
                        .handle_takeover_input(parsed.clone())
                        .await;
                    parsed.scrub_secrets();
                    let ok_res = res.map_err(err_failed)?;
                    dispatched += 1;
                    if let Some(c) = ok_res.cursor_norm {
                        last_cursor = json!(c);
                    }
                }
                return Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "dispatched": dispatched,
                    "cursor_norm": last_cursor,
                }));
            }

            if let Some(raw_ctrl) = obj
                .get("control")
                .or_else(|| {
                    (kind == Some("control")).then(|| obj.get("action")).flatten()
                })
                .and_then(Value::as_str)
                .or_else(|| {
                    let a = obj.get("action").and_then(Value::as_str)?;
                    matches!(a.trim(), "pause" | "takeover" | "resume" | "stop" | "close" | "revoke")
                        .then_some(a)
                })
            {
                let sid = require_valid_session_id(obj)?;
                let action = parse_control_action(raw_ctrl)?;
                let summary = self
                    .runtime
                    .manager
                    .control(Some(&sid), action, reason, Some(&approved_by))
                    .await
                    .map_err(err_failed)?;
                return Ok(json!({
                    "ok": true,
                    "session": compact_session_json(&summary)?,
                }));
            }

            if kind == Some("takeover_input")
                || obj.get("action").and_then(Value::as_str) == Some("takeover_input")
            {
                let sid = require_valid_session_id(obj)?;
                let raw_kind = obj
                    .get("input_kind")
                    .or_else(|| {
                        (obj.get("action").and_then(Value::as_str) == Some("takeover_input"))
                            .then(|| obj.get("kind"))
                            .flatten()
                    })
                    .or_else(|| obj.get("action"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| err_invalid("takeover_input requires 'input_kind' or 'events'"))?;
                let tk: TakeoverInputKind = serde_json::from_value(json!(raw_kind))
                    .map_err(|e| err_invalid(format!("invalid takeover input_kind: {e}")))?;
                let mut ev_obj = obj.clone();
                ev_obj.remove("kind");
                ev_obj.remove("mode");
                ev_obj.remove("input_kind");
                ev_obj.remove("action");
                ev_obj.insert("session_id".into(), json!(sid));
                ev_obj.insert("kind".into(), json!(tk));
                ev_obj.insert("actor".into(), json!(approved_by));
                let mut parsed: TakeoverInputParams = serde_json::from_value(Value::Object(ev_obj))
                    .map_err(|e| err_invalid(format!("invalid takeover_input params: {e}")))?;
                let res = self
                    .runtime
                    .manager
                    .handle_takeover_input(parsed.clone())
                    .await;
                parsed.scrub_secrets();
                let ok_res = res.map_err(err_failed)?;
                return serde_json::to_value(ok_res)
                    .map_err(|e| err_failed(format!("serialize takeover result: {e}")));
            }

            if let Some(raw_nav) = obj
                .get("navigate")
                .and_then(Value::as_str)
                .or_else(|| {
                    let a = obj.get("action").and_then(Value::as_str)?;
                    matches!(
                        a.trim(),
                        "goto" | "back" | "forward" | "reload" | "list_tabs" | "new_tab" | "switch_tab" | "close_tab"
                    )
                    .then_some(a)
                })
            {
                let sid = require_valid_session_id(obj)?;
                let action: NavigateAction = serde_json::from_value(json!(raw_nav.trim()))
                    .map_err(|e| err_invalid(format!("invalid navigate action: {e}")))?;
                let mut args = NavigateArgs::default_for(action);
                args.session_id = Some(sid);
                args.url = obj.get("url").and_then(Value::as_str).map(str::to_string);
                args.tab_id = obj.get("tab_id").and_then(Value::as_str).map(str::to_string);
                let outcome = self
                    .runtime
                    .manager
                    .handle_navigate(
                        args,
                        &CallContext {
                            principal: Some(cmd.owner),
                            turn: 0,
                            cancel: ctx.cancellation.clone(),
                            is_subagent: false,
                        },
                    )
                    .await
                    .map_err(err_failed)?;
                let mut val: Value =
                    serde_json::from_str(&outcome.text).unwrap_or_else(|_| json!({}));
                if let Some(m) = val.as_object_mut() {
                    m.insert("ok".into(), json!(true));
                }
                return Ok(val);
            }

            let raw_act = obj
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| err_invalid("computer.session.action requires 'action', 'control', or 'events'"))?;
            let act_kind: ActKind = serde_json::from_value(json!(raw_act.trim()))
                .map_err(|e| err_invalid(format!("unsupported computer action '{raw_act}': {e}")))?;
            let sid = require_valid_session_id(obj)?;
            let mut act_obj = obj.clone();
            act_obj.remove("kind");
            act_obj.remove("mode");
            act_obj.insert("action".into(), json!(act_kind));
            act_obj.insert("session_id".into(), json!(sid));
            let args: ActArgs = serde_json::from_value(Value::Object(act_obj))
                .map_err(|e| err_invalid(format!("invalid computer.session.action args: {e}")))?;
            let outcome = self
                .runtime
                .manager
                .handle_act(
                    args,
                    &CallContext {
                        principal: Some(cmd.owner),
                        turn: 0,
                        cancel: ctx.cancellation.clone(),
                        is_subagent: false,
                    },
                )
                .await
                .map_err(err_failed)?;
            let mut val: Value = serde_json::from_str(&outcome.text).unwrap_or_else(|_| json!({}));
            if let Some(m) = val.as_object_mut() {
                m.insert("ok".into(), json!(true));
            }
            Ok(val)
        })
    }
}

/// `computer.session.stop` (`DoorClass::OneWay` + `op`/`params_sha256` human approval pinned).
pub struct ComputerSessionStopHandler {
    runtime: Arc<ComputerCommandRuntime>,
}

impl CommandHandler for ComputerSessionStopHandler {
    fn op(&self) -> &str {
        OP_COMPUTER_SESSION_STOP
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let obj = parse_params_object(&params)?;
            let opt_sid = optional_valid_session_id(obj)?;
            let cmd = load_and_verify_command(
                ctx,
                OP_COMPUTER_SESSION_STOP,
                &params,
                opt_sid.as_deref(),
                &self.runtime.manager,
            )?;
            let approved_by = verify_pinned_one_way_approval(
                ctx,
                &cmd,
                OP_COMPUTER_SESSION_STOP,
                &params,
                self.runtime.approval_verifier.as_ref(),
            )?;

            let revoke = obj.get("revoke").and_then(Value::as_bool).unwrap_or(false);
            let reason = obj
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if let Some(sid) = opt_sid {
                let action = if revoke {
                    ControlAction::Revoke
                } else {
                    ControlAction::Close
                };
                let summary = self
                    .runtime
                    .manager
                    .control(Some(&sid), action, reason, Some(&approved_by))
                    .await
                    .map_err(err_failed)?;
                return Ok(json!({
                    "ok": true,
                    "stopped": [sid],
                    "revoked": revoke,
                    "session": compact_session_json(&summary)?,
                }));
            }

            if obj.get("host_only").and_then(Value::as_bool).unwrap_or(false) {
                if !is_human_principal(&cmd.owner) && cmd.owner != ctx.agent_principal {
                    return Err(err_approval(format!(
                        "caller '{}' cannot run host-wide computer.session.stop",
                        cmd.owner
                    )));
                }
                let res = self
                    .runtime
                    .manager
                    .host_stop(HostStopParams {
                        session_id: None,
                        revoke,
                        reason: reason.map(str::to_string),
                        actor: Some(approved_by),
                    })
                    .await
                    .map_err(err_failed)?;
                return Ok(json!({
                    "ok": true,
                    "stopped": res.stopped,
                    "revoked": res.revoked,
                    "pending_approvals_cleared": res.pending_approvals_cleared,
                }));
            }

            let sessions = resolve_authorized_sessions_for_caller(
                &self.runtime.manager,
                &cmd.owner,
                &ctx.agent_principal,
            );
            let mut stopped = Vec::new();
            for s in sessions {
                if s.state == SessionState::Closed {
                    continue;
                }
                let action = if revoke {
                    ControlAction::Revoke
                } else {
                    ControlAction::Close
                };
                self.runtime
                    .manager
                    .control(Some(&s.session_id), action, reason, Some(&approved_by))
                    .await
                    .map_err(err_failed)?;
                stopped.push(s.session_id);
            }
            Ok(json!({
                "ok": true,
                "stopped": stopped,
                "revoked": revoke,
            }))
        })
    }
}

fn is_strictly_pending_approval(inode: &Node) -> bool {
    if inode.body.get("status").and_then(Value::as_str) != Some(STATUS_PENDING) {
        return false;
    }
    let mut saw_pending = false;
    for tag in &inode.tags {
        let norm = tag.trim().to_ascii_lowercase();
        if norm.starts_with(TAG_STATUS_PREFIX) {
            if norm != TAG_STATUS_PENDING {
                return false;
            }
            saw_pending = true;
        }
    }
    saw_pending
}

fn parse_attention_reason(raw: &str) -> Result<&'static str, AgentCommandError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "decision" => Ok(ATTENTION_DECISION),
        "review" => Ok("review"),
        "triage" => Ok("triage"),
        "stalled" => Ok("stalled"),
        other => Err(err_failed(format!(
            "invalid attention_reason '{other}' (expected 'decision', 'review', 'triage', or 'stalled')"
        ))),
    }
}

fn resolve_inbox_attention_reason(
    body: &Map<String, Value>,
    tags: &[String],
) -> Result<&'static str, AgentCommandError> {
    let body_attention = match body.get("attention_reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_attention_reason(s)?),
        Some(_) => return Err(err_failed("inbox attention_reason must be a string")),
    };
    let mut tag_attention: Option<&'static str> = None;
    for tag in tags {
        let norm = tag.trim().to_ascii_lowercase();
        if let Some(rest) = norm.strip_prefix(TAG_ATTENTION_PREFIX) {
            let reason = parse_attention_reason(rest)?;
            if let Some(prev) = tag_attention {
                return Err(err_failed(format!(
                    "multiple attention:* tags ('{TAG_ATTENTION_PREFIX}{prev}' and '{TAG_ATTENTION_PREFIX}{reason}')"
                )));
            }
            tag_attention = Some(reason);
        }
    }
    match (body_attention, tag_attention) {
        (Some(ba), Some(ta)) if ba != ta => Err(err_failed(format!(
            "conflicting inbox attention_reason '{ba}' vs tag '{TAG_ATTENTION_PREFIX}{ta}'"
        ))),
        (Some(ba), _) => Ok(ba),
        (None, Some(ta)) => Ok(ta),
        (None, None) => Ok(ATTENTION_DECISION),
    }
}

/// `computer.approval.decide` (`DoorClass::OneWay` + `op`/`params_sha256` human approval pinned).
///
/// Resolves a pending Store `decision_request` Inbox card for computer-use (`host_session_open`
/// or `safety_decision_require_confirmation`) strictly on behalf of a verified active human
/// Store Owner. Peer `agent:*` callers without a human-signed `OneWay` approval pinning `op` and
/// `params_sha256` are rejected fail-closed.
pub struct ComputerApprovalDecideHandler {
    runtime: Arc<ComputerCommandRuntime>,
}

impl CommandHandler for ComputerApprovalDecideHandler {
    fn op(&self) -> &str {
        OP_COMPUTER_APPROVAL_DECIDE
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::OneWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let store_arc = resolve_command_backend(&ctx.store);
            let ctx_store = store_arc.as_ref();
            let obj = parse_params_object(&params)?;
            let approval_id = obj
                .get("approval_id")
                .or_else(|| obj.get("id"))
                .or_else(|| obj.get("request_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
                .ok_or_else(|| err_invalid("computer.approval.decide requires valid 'approval_id'"))?;

            let raw_decision = obj
                .get("decision")
                .or_else(|| obj.get("answer"))
                .and_then(Value::as_str)
                .map(str::trim)
                .ok_or_else(|| err_invalid("computer.approval.decide requires 'decision' or 'answer'"))?;
            let answer = match raw_decision {
                "approve" | "approved" | "allow" | "allowed" | "allow_once" => ANSWER_APPROVE,
                "deny" | "denied" | "reject" | "rejected" => ANSWER_DENY,
                other => {
                    return Err(err_invalid(format!(
                        "unsupported decision '{other}': expected 'approve' or 'deny'"
                    )))
                }
            };

            let cmd = load_and_verify_command(
                ctx,
                OP_COMPUTER_APPROVAL_DECIDE,
                &params,
                None,
                &self.runtime.manager,
            )?;
            let approved_by = verify_pinned_one_way_approval(
                ctx,
                &cmd,
                OP_COMPUTER_APPROVAL_DECIDE,
                &params,
                self.runtime.approval_verifier.as_ref(),
            )?;

            let inode = ctx_store
                .node_get(approval_id)
                .map_err(|e| err_failed(format!("approval lookup failed: {e}")))?
                .filter(|n| !n.deleted)
                .ok_or_else(|| err_invalid(format!("approval '{approval_id}' not found")))?;

            if !inode.has_tag(TAG_INBOX) || inode.has_tag(TAG_TASK) {
                return Err(err_approval(format!(
                    "node '{approval_id}' is not a computer-use inbox approval"
                )));
            }
            if inode.body.get("inbox_kind").and_then(Value::as_str) != Some(INBOX_KIND_DECISION_REQUEST)
            {
                return Err(err_approval(format!(
                    "node '{approval_id}' is not a decision_request"
                )));
            }
            let trigger = inode
                .body
                .pointer("/metadata/trigger")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !is_computer_approval_trigger(trigger) {
                return Err(err_approval(format!(
                    "node '{approval_id}' is not a computer-use approval"
                )));
            }
            let target_session = inode
                .body
                .pointer("/metadata/session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_valid_session_id(s));
            verify_non_human_session_owner(
                &cmd.owner,
                target_session,
                &ctx.agent_principal,
                &self.runtime.manager,
            )?;

            if !is_strictly_pending_approval(&inode) {
                return Err(err_failed(format!(
                    "approval '{approval_id}' is not pending"
                )));
            }

            if let Some(expected_ver) = obj.get("node_version").and_then(Value::as_u64) {
                if inode.version != expected_ver {
                    return Err(err_failed(format!(
                        "approval '{approval_id}' version mismatch (expected {expected_ver}, got {})",
                        inode.version
                    )));
                }
            }

            let resolved_at_ms = ctx_store.now_ms().max(ctx.now_ms);
            if answer == ANSWER_APPROVE {
                let exp = inode
                    .body
                    .pointer("/metadata/expires_at_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if exp <= 0 || exp < resolved_at_ms {
                    return Err(err_failed("computer-use approval has expired"));
                }
            }

            let mut new_body = inode
                .body
                .as_object()
                .cloned()
                .ok_or_else(|| err_failed("approval node body must be an object"))?;
            let attention_reason = resolve_inbox_attention_reason(&new_body, &inode.tags)?;

            let mut new_tags: Vec<String> = inode
                .tags
                .iter()
                .filter(|t| {
                    let norm = t.trim().to_ascii_lowercase();
                    !norm.starts_with(TAG_STATUS_PREFIX) && !norm.starts_with(TAG_ATTENTION_PREFIX)
                })
                .cloned()
                .collect();
            new_tags.push(TAG_STATUS_RESPONDED.to_string());

            new_body.insert("status".into(), json!(STATUS_RESPONDED));
            new_body.insert("answer".into(), json!(answer));
            new_body.insert(
                "response".into(),
                json!({ "text": answer, "value": answer }),
            );
            new_body.insert("resolved_by".into(), json!(approved_by));
            new_body.insert("resolved_at".into(), json!(resolved_at_ms));
            new_body.insert("attention_reason".into(), json!(attention_reason));

            let requester = new_body
                .get("requested_by")
                .or_else(|| new_body.get("principal"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut handles = vec![format!("node:{approval_id}")];
            if let Some(ref req_by) = requester {
                if let Ok(canon) = canonical_caller_principal(req_by) {
                    if !handles.iter().any(|h| h == &canon) {
                        handles.push(canon);
                    }
                }
            }
            let ev_payload = json!({
                "node_id": approval_id,
                "request_id": approval_id,
                "status": STATUS_RESPONDED,
                "cancelled": false,
                "answer": answer,
                "response": { "text": answer, "value": answer },
                "resolved_by": approved_by,
                "resolved_at": resolved_at_ms,
                "handles": handles,
            });

            let tenancy = read_store_tenancy(ctx_store)
                .map_err(|e| err_failed(format!("tenancy check failed: {e}")))?;
            let meta = if tenancy.multi_user {
                CommitMeta {
                    provenance: Some(CommitProvenance::Directive),
                    caller_privilege: Some(CommitPrivilege::Owner),
                    initiating_principal: Some(approved_by.clone()),
                    ..Default::default()
                }
            } else {
                CommitMeta::default()
            };

            let res = ctx_store
                .commit_with_meta(
                    &approved_by,
                    &[Precondition::NodeVersion {
                        id: approval_id.to_string(),
                        expected: inode.version,
                    }],
                    &[
                        CommitOp::PutNode {
                            id: Some(approval_id.to_string()),
                            tags: new_tags,
                            owner: inode.owner.clone(),
                            body: Value::Object(new_body),
                        },
                        CommitOp::EmitEvent {
                            kind: EVENT_DECISION_RESOLVED.into(),
                            actor: approved_by.clone(),
                            target: approval_id.to_string(),
                            payload: ev_payload,
                        },
                    ],
                    &meta,
                )
                .map_err(|e| err_failed(format!("commit approval decision failed: {e}")))?;

            let updated: Option<Node> = res.nodes.into_iter().find(|n| n.id == approval_id);
            let version = updated.as_ref().map_or(inode.version + 1, |n| n.version);
            Ok(json!({
                "ok": true,
                "approval_id": approval_id,
                "status": STATUS_RESPONDED,
                "answer": answer,
                "resolved_by": approved_by,
                "version": version,
            }))
        })
    }
}

/// Registers all `computer.*` `CommandHandler`s (`computer.sessions.list`,
/// `computer.session.refresh_frame`, `computer.session.a11y`, `computer.session.action`,
/// `computer.session.stop`, `computer.approval.decide`) on `registry`.
pub fn register_computer_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
    runtime: Arc<ComputerCommandRuntime>,
) -> Result<(), String> {
    registry.register(Arc::new(ComputerSessionsListHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(ComputerSessionRefreshFrameHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(ComputerSessionA11yHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(ComputerSessionActionHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(ComputerSessionStopHandler {
        runtime: Arc::clone(&runtime),
    }))?;
    registry.register(Arc::new(ComputerApprovalDecideHandler { runtime }))?;
    Ok(())
}
