//! RBAC-scoped raw-commit validation backing [`crate::inbox::InboxResponseValidator`]:
//! enforces `input_schema`, `accept_media` (including `blob:<sha256>` stored MIME and visibility),
//! `decision_request` answers, immutable prompt/target fields, and `M0.3` target/controller
//! approver scoping with zero extra `store.commit.before` hooks.

use std::collections::{BTreeMap, BTreeSet};

use impromptu_core::StateFn;
use impromptu_core::state::{
    apply_json_merge_patch, approval_vote_node_id, canonical_caller_principal,
    compute_effective_eligible, effective_controller_state, evaluate_approval_tally,
    is_agent_principal, is_human_principal, is_multi_user_state, is_store_principal,
    normalize_tag, normalize_tags, owned_agent_namespace_owner, resolve_put_node_owner,
    sha256_hex_json, ApprovalPolicy, ApprovalRule, ApprovalTallyOutcome, ApprovalVerdict,
    ApprovalVoteBody, CommitError, CommitOp, CommitPrivilege, CommitProvenance,
    CommitValidateContext, Edge, Handle, Node, PolicyRole, Precondition, StoreBackend,
    StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL, PERMISSION_DENIED_PREFIX,
};
use serde_json::Value;

use crate::computer_approval::{
    is_actor_node_disabled_or_revoked, is_computer_approval_inbox_body,
    is_computer_approval_trigger,
};
use crate::elevations::{tenancy_has_human_member_or_above, REVOKED_PRINCIPAL_TAGS};
use crate::inbox::{
    parse_review_verdict, validate_decision_answer, CollectedHumanTargets, InboxItemKind,
    InboxItemStatus, InboxNode, DECISION_RESOLVED_EVENT, EDGE_KIND_AWAITS_READ, INBOX_KIND_DIGEST,
    INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND, TOOL_ACCESS_RESOLVED_EVENT,
};
use crate::input_bridge::INPUT_RESPONDED_EVENT;

use super::commit_checks::{
    check_tool_access_approver_state, encode_query_component, fetch_table_row_by_pk,
    lookup_store_member_if_populated, parse_inbox_prompt_constraints,
    resolve_inbox_human_authority, to_policy_role, validate_inbox_input_response_state,
};
use super::members::{
    caller_commit_meta_for_tenancy, is_store_owner_caller, load_members_from_state, StoreMember,
    StoreMemberRole, StoreMemberStatus, STORE_MEMBERS_TABLE,
};
use super::{json_node_has_any_tag, PrincipalRole, TenancyMode};

const INBOX_PROMPT_FIELDS: &[&str] = &[
    "input_schema",
    "accept_media",
    "options",
    "choices",
    "decision_kind",
    "handles",
    "target_handles",
    "principal",
    "agent",
    "required_approvals",
    "approvers",
    "approval_policy",
    "rule",
    "quorum_count",
    "min_approver_role",
    "candidate_approvers",
    "proposed_by",
    "proposed_controller",
    "op",
    "params_sha256",
    "command_id",
];

const INBOX_FLAT_RESPONSE_FIELDS: &[&str] = &["value", "data", "text", "parts", "media"];

const INBOX_TALLY_FIELDS: &[&str] = &[
    "approvals",
    "approved_by_list",
    "approval_count",
    "rejections",
    "reject_count",
    "eligible_count",
    "rejection_reason",
];

const INBOX_TOUCH_EXTRA_FIELDS: &[&str] = &[
    "status",
    "response",
    "answer",
    "verdict",
    "decision",
    "approval",
    "inbox_kind",
    "blocked_kind",
    "kind",
    "overridden_target",
    "metadata",
];

const DECISION_MUTABLE_ENVELOPE_FIELDS: &[&str] = &[
    "inbox_kind",
    "status",
    "attention_reason",
    "blocked_kind",
    "required_approvals",
    "verdict",
    "decision",
    "approval",
    "answer",
    "response",
    "resolved_by",
    "resolved_at",
    "overridden_target",
];

fn touches_inbox_body(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        INBOX_TOUCH_EXTRA_FIELDS
            .iter()
            .chain(INBOX_FLAT_RESPONSE_FIELDS)
            .chain(INBOX_PROMPT_FIELDS)
            .chain(INBOX_TALLY_FIELDS)
            .any(|k| o.contains_key(*k))
    })
}

fn body_has_command_id(body: &Value) -> bool {
    body.get("command_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn resolve_decision_op_and_params_sha(
    node_body: &Value,
    policy: &ApprovalPolicy,
) -> (String, String) {
    let op = policy
        .op
        .clone()
        .unwrap_or_else(|| "decision.resolve".to_string());
    let params_sha = policy.params_sha256.clone().unwrap_or_else(|| {
        let mut stripped = node_body.clone();
        if let Some(obj) = stripped.as_object_mut() {
            for k in DECISION_MUTABLE_ENVELOPE_FIELDS
                .iter()
                .chain(INBOX_TALLY_FIELDS)
            {
                obj.remove(*k);
            }
        }
        sha256_hex_json(&stripped)
    });
    (op, params_sha)
}

fn immutable_prompt_err(nid: &str) -> CommitError {
    CommitError::Validation(format!(
        "cannot alter immutable prompt/target fields on inbox item '{nid}'"
    ))
}

pub(super) fn norm_tag_eq(raw: &str, expected: &str) -> bool {
    match normalize_tag(raw) {
        Ok(n) => n == expected,
        Err(_) => raw.trim().eq_ignore_ascii_case(expected),
    }
}

pub(super) fn has_inbox_tag(tags: &[String]) -> bool {
    tags.iter()
        .any(|t| norm_tag_eq(t, INBOX_NODE_KIND) || norm_tag_eq(t, INBOX_KIND_DIGEST))
}

fn is_domain_exemption_tag(raw: &str) -> bool {
    norm_tag_eq(raw, "task") || norm_tag_eq(raw, "goal") || norm_tag_eq(raw, "knowledge")
}

fn has_domain_exemption_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| is_domain_exemption_tag(t))
}

fn is_status_tag(raw: &str) -> bool {
    match normalize_tag(raw) {
        Ok(n) => n.starts_with("status:"),
        Err(_) => raw.trim().to_ascii_lowercase().starts_with("status:"),
    }
}

fn is_verdict_tag(raw: &str) -> bool {
    match normalize_tag(raw) {
        Ok(n) => n.starts_with("verdict:"),
        Err(_) => raw.trim().to_ascii_lowercase().starts_with("verdict:"),
    }
}

pub(super) fn has_single_verdict_tag(tags: &[String], expected: ApprovalVerdict) -> bool {
    let has_approve = tags
        .iter()
        .any(|t| norm_tag_eq(t, ApprovalVerdict::Approve.tag_str()));
    let has_reject = tags
        .iter()
        .any(|t| norm_tag_eq(t, ApprovalVerdict::Reject.tag_str()));
    has_approve != has_reject
        && tags.iter().any(|t| norm_tag_eq(t, expected.tag_str()))
        && !tags
            .iter()
            .any(|t| is_verdict_tag(t) && !norm_tag_eq(t, expected.tag_str()))
}

fn node_has_tag_ci(node: &Node, tag: &str) -> bool {
    let want = tag.trim();
    !want.is_empty() && node.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(want))
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct HumanActorNodeFlags {
    pub(crate) blocked: bool,
    pub(crate) is_owner: bool,
    pub(crate) is_admin: bool,
    pub(crate) is_member: bool,
    pub(crate) is_guest: bool,
}

impl HumanActorNodeFlags {
    pub(crate) fn is_guest_only(self) -> bool {
        self.is_guest && !self.is_owner && !self.is_admin
    }

    fn multi_user_tag_role(self) -> (PolicyRole, bool) {
        if self.is_owner {
            (PolicyRole::Owner, true)
        } else if self.is_admin {
            (PolicyRole::Admin, true)
        } else if self.is_guest {
            (PolicyRole::Guest, false)
        } else if self.is_member {
            (PolicyRole::Member, true)
        } else {
            (PolicyRole::Guest, false)
        }
    }
}

/// Reads `node:{clean}` and its distinct lowercase alias from `store`, failing closed on read
/// errors and flagging `deleted` or any trimmed ASCII case-insensitive `REVOKED_PRINCIPAL_TAGS`.
/// Positive role tags come only from the exact node; `blocked` and `role:guest` fold both.
pub(crate) fn read_human_actor_flags_in_store(
    store: &dyn StoreBackend,
    clean: &str,
) -> Result<HumanActorNodeFlags, String> {
    let mut flags = HumanActorNodeFlags::default();
    let lc = clean.to_ascii_lowercase();
    let alias = (lc != clean).then_some(lc.as_str());
    for (id, is_exact) in [(clean, true)].into_iter().chain(alias.map(|a| (a, false))) {
        let Some(n) = store.node_get(id)? else {
            continue;
        };
        if n.deleted || REVOKED_PRINCIPAL_TAGS.iter().any(|t| node_has_tag_ci(&n, t)) {
            flags.blocked = true;
        }
        if is_exact {
            flags.is_owner = node_has_tag_ci(&n, "role:owner");
            flags.is_admin = node_has_tag_ci(&n, "role:admin");
            flags.is_member = node_has_tag_ci(&n, "role:member");
        }
        flags.is_guest |= node_has_tag_ci(&n, "role:guest");
    }
    Ok(flags)
}

async fn fold_actor_node_state(
    sf: &StateFn,
    id: &str,
    is_exact: bool,
    flags: &mut HumanActorNodeFlags,
) -> Result<(), String> {
    let Some(val) = sf(format!("node:{id}")).await? else {
        return Ok(());
    };
    if !val.is_object() {
        return Err(format!("invalid actor node '{id}': expected JSON object"));
    }
    if val.get("deleted").and_then(Value::as_bool) == Some(true)
        || json_node_has_any_tag(&val, REVOKED_PRINCIPAL_TAGS)
    {
        flags.blocked = true;
    }
    if is_exact {
        flags.is_owner = json_node_has_any_tag(&val, &["role:owner"]);
        flags.is_admin = json_node_has_any_tag(&val, &["role:admin"]);
        flags.is_member = json_node_has_any_tag(&val, &["role:member"]);
    }
    flags.is_guest |= json_node_has_any_tag(&val, &["role:guest"]);
    Ok(())
}

/// Async `StateFn` counterpart of [`read_human_actor_flags_in_store`]; rejects non-object payloads
/// and records `NodeVersion` pins for `node:{clean}` (and its distinct lowercase alias).
pub(super) async fn read_human_actor_flags_state(
    sf: &StateFn,
    clean: &str,
) -> Result<HumanActorNodeFlags, String> {
    let mut flags = HumanActorNodeFlags::default();
    fold_actor_node_state(sf, clean, true, &mut flags).await?;
    let lc = clean.to_ascii_lowercase();
    if lc != clean {
        fold_actor_node_state(sf, &lc, false, &mut flags).await?;
    }
    Ok(flags)
}

fn is_active_approver_role(role: PrincipalRole) -> bool {
    matches!(
        role,
        PrincipalRole::Member | PrincipalRole::Admin | PrincipalRole::Owner
    )
}

pub(super) fn fold_approver_role(
    prev: Option<(PolicyRole, bool)>,
    next: (PolicyRole, bool),
) -> (PolicyRole, bool) {
    match prev {
        None => next,
        Some((pr, pa)) => {
            let active = pa && next.1;
            (if active { pr.min(next.0) } else { PolicyRole::Guest }, active)
        }
    }
}

pub(super) fn member_approver_role(m: &StoreMember) -> Result<(PolicyRole, bool), String> {
    let status = m.parsed_status()?;
    let role = m.parsed_role()?;
    if m.principal.trim().eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
        || status != StoreMemberStatus::Active
        || role == StoreMemberRole::Guest
    {
        return Ok((PolicyRole::Guest, false));
    }
    Ok((to_policy_role(role.to_principal_role()), true))
}

pub(super) fn fallback_approver_role(
    clean: &str,
    tenancy: Option<&TenancyMode>,
    is_mu: bool,
    flags: HumanActorNodeFlags,
) -> (PolicyRole, bool) {
    if flags.blocked || (is_mu && clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)) {
        return (PolicyRole::Guest, false);
    }
    match tenancy {
        Some(TenancyMode::MultiUser { owners, members }) => {
            if clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
                (PolicyRole::Guest, false)
            } else if owners.iter().any(|o| o.trim().eq_ignore_ascii_case(clean)) {
                (PolicyRole::Owner, true)
            } else if let Some(r) = members
                .iter()
                .filter(|(k, _)| k.trim().eq_ignore_ascii_case(clean))
                .map(|(_, r)| *r)
                .min()
            {
                if is_active_approver_role(r) {
                    (to_policy_role(r), true)
                } else {
                    (PolicyRole::Guest, false)
                }
            } else {
                (PolicyRole::Guest, false)
            }
        }
        Some(TenancyMode::SingleUser { owner }) => {
            if !owner.trim().eq_ignore_ascii_case(clean) {
                (PolicyRole::Guest, false)
            } else if is_mu {
                if flags.is_guest_only() {
                    (PolicyRole::Guest, false)
                } else {
                    (PolicyRole::Member, true)
                }
            } else {
                (PolicyRole::Owner, true)
            }
        }
        None if is_mu => flags.multi_user_tag_role(),
        None => (PolicyRole::Owner, true),
    }
}

pub(super) fn inbox_approval_proposer<'a>(
    node: &'a Node,
    policy: &'a ApprovalPolicy,
) -> Option<&'a str> {
    let body_str = |k: &str| {
        node.body
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    policy
        .proposed_by
        .as_deref()
        .or_else(|| body_str("principal"))
        .or_else(|| body_str("agent"))
        .or_else(|| is_agent_principal(&node.owner).then_some(node.owner.as_str()))
}

pub(super) fn reconcile_proposed_controller(
    resolved_ctrl: Option<String>,
    policy: &ApprovalPolicy,
) -> Result<Option<String>, String> {
    if let (Some(ref rc), Some(ref pc)) = (&resolved_ctrl, &policy.proposed_controller) {
        if !rc.eq_ignore_ascii_case(pc.trim()) {
            return Err(format!(
                "proposed_controller '{pc}' disagrees with effective controller '{rc}'"
            ));
        }
    }
    Ok(resolved_ctrl.or_else(|| {
        policy
            .proposed_controller
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    }))
}

pub(super) fn requires_non_empty_eligible(
    policy: &ApprovalPolicy,
    proposed_ctrl: Option<&str>,
    is_mu: bool,
) -> bool {
    is_mu
        || !policy.candidate_approvers.is_empty()
        || proposed_ctrl.is_some()
        || policy.rule != ApprovalRule::First
        || policy.quorum_count.unwrap_or(1) > 1
}

pub(super) fn build_effective_eligible(
    policy: &ApprovalPolicy,
    member_rows: &[StoreMember],
    tenancy: Option<&TenancyMode>,
    proposed_ctrl: Option<&str>,
    is_mu: bool,
) -> Result<Vec<String>, String> {
    let mut candidates = policy.candidate_approvers.clone();
    let fill_from_roster = candidates.is_empty() && is_mu;
    if !member_rows.is_empty() {
        let mut folded: BTreeMap<String, (PolicyRole, bool)> = BTreeMap::new();
        for m in member_rows {
            let resolved = member_approver_role(m)?;
            if fill_from_roster {
                let lc = m.principal.trim().to_ascii_lowercase();
                let next = fold_approver_role(folded.get(&lc).copied(), resolved);
                folded.insert(lc, next);
            }
        }
        for (lc, (role, active)) in folded {
            if active && role >= policy.min_approver_role {
                candidates.push(lc);
            }
        }
    } else if fill_from_roster {
        if let Some(TenancyMode::MultiUser { owners, members }) = tenancy {
            for o in owners {
                candidates.push(o.trim().to_ascii_lowercase());
            }
            let mut folded: BTreeMap<String, PrincipalRole> = BTreeMap::new();
            for (m, &r) in members {
                folded
                    .entry(m.trim().to_ascii_lowercase())
                    .and_modify(|cur| *cur = (*cur).min(r))
                    .or_insert(r);
            }
            for (lc, r) in folded {
                if is_active_approver_role(r) && to_policy_role(r) >= policy.min_approver_role {
                    candidates.push(lc);
                }
            }
        }
    }
    if is_mu {
        candidates.retain(|c| !c.trim().eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL));
    }
    Ok(compute_effective_eligible(&candidates, proposed_ctrl, is_mu))
}

fn looks_inbox_id(id: &str) -> bool {
    id.starts_with("inbox-") || id.starts_with("inbox:") || id.starts_with("inbox_")
}

fn is_guarded_inbox_kind(kind: InboxItemKind) -> bool {
    matches!(
        kind,
        InboxItemKind::InputRequest
            | InboxItemKind::DecisionRequest
            | InboxItemKind::ToolAccessRequest
            | InboxItemKind::ReviewRequest
            | InboxItemKind::Digest
    )
}

fn non_null_field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k).filter(|x| !x.is_null())
}

fn body_has_guarded_inbox_kind(body: &Value) -> bool {
    if let Some(raw) = non_null_field(body, "inbox_kind") {
        return raw
            .as_str()
            .and_then(|s| InboxItemKind::parse(s).ok())
            .is_some_and(is_guarded_inbox_kind);
    }
    non_null_field(body, "kind")
        .and_then(Value::as_str)
        .is_some_and(|s| {
            let lc = s.trim().to_ascii_lowercase();
            // Knowledge ADRs use `kind: "decision"` without `inbox_kind`.
            lc != "decision" && InboxItemKind::parse(&lc).is_ok_and(is_guarded_inbox_kind)
        })
}

fn is_inbox_guard_target(node: &Node) -> bool {
    InboxNode::is_inbox_or_digest_node(node)
        || (has_inbox_tag(&node.tags) && body_has_guarded_inbox_kind(&node.body))
}

fn fallback_inbox_kind(tags: &[String]) -> Option<InboxItemKind> {
    if tags.iter().any(|t| norm_tag_eq(t, INBOX_KIND_DIGEST))
        && !tags.iter().any(|t| norm_tag_eq(t, INBOX_NODE_KIND))
    {
        Some(InboxItemKind::Digest)
    } else {
        Some(InboxItemKind::InputRequest)
    }
}

fn parse_guarded_inbox_node(node: &Node) -> Result<InboxNode, CommitError> {
    InboxNode::from_body_compat(&node.body, &node.tags, fallback_inbox_kind(&node.tags))
        .map_err(|e| CommitError::Validation(format!("inbox node '{}': {e}", node.id)))
}

fn is_cancelled_payload(v: &Value) -> bool {
    v.get("cancelled").and_then(Value::as_bool) == Some(true)
        || v.get("status").and_then(Value::as_str).is_some_and(|s| {
            matches!(s.trim().to_ascii_lowercase().as_str(), "cancelled" | "canceled")
        })
}

fn is_requester_owner(caller: &str, owner: &str) -> bool {
    let o = owner.trim();
    !o.is_empty() && (o == caller || canonical_caller_principal(o).is_ok_and(|c| c == caller))
}

fn is_clean_terminal_aod_body(body: &Value, status: InboxItemStatus) -> bool {
    let dec_ok = match non_null_field(body, "decision") {
        None => true,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case(status.as_str()),
        Some(_) => false,
    };
    dec_ok
        && ["grant_kind", "one_shot", "grant_id", "expires_at"]
            .iter()
            .all(|k| non_null_field(body, k).is_none())
}

fn extract_decision_answer(body: &Value) -> Option<&str> {
    body.get("answer")
        .or_else(|| body.pointer("/response/value"))
        .or_else(|| body.pointer("/response/text"))
        .and_then(Value::as_str)
}

fn collect_event_inbox_ids(target: &str, payload: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in [
        Some(target),
        payload.get("inbox_node_id").and_then(Value::as_str),
        payload.get("node_id").and_then(Value::as_str),
        payload.get("request_id").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    {
        let trimmed = raw.trim();
        let bare = trimmed.strip_prefix("node:").unwrap_or(trimmed).trim();
        if !bare.is_empty() {
            out.insert(bare.to_string());
        }
    }
    out
}

pub(crate) async fn read_state_node(
    state: &Option<StateFn>,
    id: &str,
) -> Result<Option<Node>, CommitError> {
    let Some(sf) = state.as_ref() else {
        return Err(CommitError::Backend(format!(
            "cannot inspect node '{id}' without state"
        )));
    };
    let Some(val) = sf(format!("node:{id}")).await.map_err(CommitError::Backend)? else {
        return Ok(None);
    };
    let n: Node = serde_json::from_value(val)
        .map_err(|e| CommitError::Backend(format!("invalid node '{id}': {e}")))?;
    Ok((!n.deleted).then_some(n))
}

fn is_tool_access_decision(inbox: &InboxNode) -> bool {
    inbox.inbox_kind == InboxItemKind::DecisionRequest
        && inbox
            .blocked_kind
            .trim()
            .eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST)
}

fn is_computer_approval_decision(kind: InboxItemKind, body: &Value) -> bool {
    kind == InboxItemKind::DecisionRequest
        && (is_computer_approval_inbox_body(body)
            || body
                .pointer("/metadata/trigger")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(is_computer_approval_trigger))
}

async fn resolve_guarded_human_authority(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    state: &Option<StateFn>,
) -> Result<(bool, bool, bool), CommitError> {
    let (is_owner, is_admin, multi_user) =
        resolve_inbox_human_authority(ctx, tenancy, state).await?;
    let caller = ctx.caller.principal.trim();
    if multi_user && caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Err(CommitError::PermissionDenied(format!(
            "{PERMISSION_DENIED_PREFIX}caller '{caller}' is not an active non-guest store member"
        )));
    }
    if state.is_some() {
        if let Some(node) = read_state_node(state, caller).await? {
            if is_actor_node_disabled_or_revoked(&node) {
                return Err(CommitError::PermissionDenied(format!(
                    "{PERMISSION_DENIED_PREFIX}caller '{caller}' is disabled, suspended, or revoked"
                )));
            }
            if multi_user
                && !is_owner
                && !is_admin
                && !matches!(tenancy, Some(TenancyMode::MultiUser { .. }))
                && node_has_tag_ci(&node, "role:guest")
                && lookup_store_member_if_populated(state, caller)
                    .await
                    .map_err(CommitError::Backend)?
                    .is_none()
            {
                return Err(CommitError::PermissionDenied(format!(
                    "{PERMISSION_DENIED_PREFIX}caller '{caller}' is not an active non-guest store member"
                )));
            }
        }
    }
    Ok((is_owner, is_admin, multi_user))
}

async fn validate_new_computer_approval_agent(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    caller: &str,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let deny = || {
        CommitError::PermissionDenied(format!(
            "{PERMISSION_DENIED_PREFIX}caller '{caller}' cannot create this inbox item on multi-user store"
        ))
    };
    if ctx.auth.provenance == Some(CommitProvenance::UntrustedData)
        || ctx.meta.provenance == Some(CommitProvenance::UntrustedData)
    {
        return Err(deny());
    }
    if state.is_none() {
        return Err(CommitError::Backend(
            "cannot verify multi-user inbox creator without state".into(),
        ));
    }
    let eff_ctrl = effective_controller_state(state, caller, ops)
        .await
        .map_err(CommitError::Backend)?;
    let ns_ctrl =
        owned_agent_namespace_owner(caller).filter(|c| eff_ctrl.as_deref() != Some(c.as_str()));
    let probe = eff_ctrl.as_deref().or(ns_ctrl.as_deref()).unwrap_or(caller);
    let probe_entry = lookup_store_member_if_populated(state, probe)
        .await
        .map_err(CommitError::Backend)?;
    let has_members = probe_entry.is_some();
    // Non-human callers default ctx.auth.multi_user to false without pre-resolved auth.
    let multi_user = has_members
        || ctx.auth.multi_user
        || matches!(tenancy, Some(TenancyMode::MultiUser { .. }))
        || is_multi_user_state(state).await.map_err(CommitError::Backend)?;
    if !multi_user {
        return Ok(());
    }
    if !is_agent_principal(caller)
        || read_state_node(state, caller)
            .await?
            .is_some_and(|n| is_actor_node_disabled_or_revoked(&n))
    {
        return Err(deny());
    }
    for ctrl in [eff_ctrl.as_deref(), ns_ctrl.as_deref()].into_iter().flatten() {
        if ctrl.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Err(deny());
        }
        if has_members {
            let entry = if ctrl == probe {
                probe_entry.clone()
            } else {
                lookup_store_member_if_populated(state, ctrl)
                    .await
                    .map_err(CommitError::Backend)?
            };
            let Some(Some(m)) = entry else {
                return Err(deny());
            };
            let role = m.parsed_role().map_err(CommitError::Backend)?;
            let status = m.parsed_status().map_err(CommitError::Backend)?;
            if status != StoreMemberStatus::Active || role == StoreMemberRole::Guest {
                return Err(deny());
            }
        } else if let Some(t @ TenancyMode::MultiUser { .. }) = tenancy {
            if !tenancy_has_human_member_or_above(t, ctrl) {
                return Err(deny());
            }
        }
        if let Some(cn) = read_state_node(state, ctrl).await? {
            if is_actor_node_disabled_or_revoked(&cn)
                || (!has_members
                    && !matches!(tenancy, Some(TenancyMode::MultiUser { .. }))
                    && cn.has_tag("role:guest"))
            {
                return Err(deny());
            }
        }
    }
    Ok(())
}

async fn check_inbox_target_state(
    node: &Node,
    caller: &str,
    (is_owner, is_admin, multi_user): (bool, bool, bool),
    overridden_target: Option<&str>,
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let mut targets = CollectedHumanTargets::default();
    if let Some(sf) = state.as_ref() {
        let q = format!(
            "edges?src={}&kind={EDGE_KIND_AWAITS_READ}",
            encode_query_component(&node.id)
        );
        if let Some(val) = sf(q).await.map_err(CommitError::Backend)? {
            let edges: Vec<Edge> = serde_json::from_value(val)
                .map_err(|e| CommitError::Backend(format!("invalid awaits edges: {e}")))?;
            targets.collect(edges.iter().map(|e| e.dst.as_str()));
        }
    }
    if targets.is_empty() {
        for key in ["handles", "target_handles"] {
            if let Some(arr) = node.body.get(key).and_then(Value::as_array) {
                targets.collect(arr.iter().filter_map(Value::as_str));
            }
        }
    }
    let direct_match = targets.is_empty()
        || targets.role_human
        || targets.humans.contains(&caller.to_ascii_lowercase())
        || (targets.role_owner && is_owner)
        || (targets.role_admin && (is_owner || is_admin));
    if !direct_match {
        let want = targets.formatted();
        if !(is_owner && overridden_target.map(str::trim) == Some(want.as_str())) {
            return Err(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}caller '{caller}' is not a listed target for inbox item '{}' (targeted to [{want}]; Store Owner must record overridden_target='{want}')",
                node.id
            )));
        }
    }
    // Keep the Owner-only check after target matching and free of trigger details.
    if !is_owner && is_computer_approval_inbox_body(&node.body) {
        let eff_mu = if multi_user {
            true
        } else {
            is_multi_user_state(state).await.map_err(CommitError::Backend)?
        };
        if eff_mu {
            return Err(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}caller '{caller}' cannot resolve inbox item '{}' (requires active Store Owner)",
                node.id
            )));
        }
    }
    Ok(())
}

struct NewInboxNodeReq<'a> {
    ctx: &'a CommitValidateContext,
    tenancy: Option<&'a TenancyMode>,
    nid: Option<&'a str>,
    owner: &'a str,
    tags: &'a [String],
    body: &'a Value,
    ops: &'a [CommitOp],
    state: &'a Option<StateFn>,
}

struct StagedInboxNode {
    tags: Vec<String>,
    body: Value,
    owner: String,
    exists: bool,
    deleted: bool,
}

fn effective_staged_owner(raw_owner: &str, caller: &str, existing_owner: Option<&str>) -> String {
    let trimmed = raw_owner.trim();
    if trimmed.is_empty() {
        existing_owner.unwrap_or(caller).to_string()
    } else {
        resolve_put_node_owner(trimmed, caller, existing_owner).to_string()
    }
}

async fn validate_new_inbox_node(req: NewInboxNodeReq<'_>) -> Result<(), CommitError> {
    let NewInboxNodeReq {
        ctx,
        tenancy,
        nid,
        owner,
        tags,
        body,
        ops,
        state,
    } = req;
    if has_domain_exemption_tag(tags) {
        if body_has_guarded_inbox_kind(body) {
            return Err(CommitError::Validation(
                "cannot combine task/goal/knowledge tag with a guarded inbox_kind".into(),
            ));
        }
        return Ok(());
    }
    let inbox = InboxNode::from_body_compat(body, tags, fallback_inbox_kind(tags))
        .map_err(CommitError::Validation)?;
    if inbox.inbox_kind == InboxItemKind::InputRequest {
        parse_inbox_prompt_constraints(body)?;
    }
    let caller = ctx.caller.principal.trim();
    let mut resolved_auth = None;
    if is_computer_approval_decision(inbox.inbox_kind, body) {
        if is_human_principal(caller) {
            let auth = resolve_guarded_human_authority(ctx, tenancy, state).await?;
            if auth.2 && !auth.0 {
                return Err(CommitError::PermissionDenied(format!(
                    "{PERMISSION_DENIED_PREFIX}caller '{caller}' cannot create or resolve this inbox item (requires active Store Owner)"
                )));
            }
            resolved_auth = Some(auth);
        } else if inbox.status.is_pending() {
            validate_new_computer_approval_agent(ctx, tenancy, caller, ops, state).await?;
        }
    }
    if inbox.status.is_pending() || !is_guarded_inbox_kind(inbox.inbox_kind) {
        return Ok(());
    }
    let auth = match resolved_auth {
        Some(a) => a,
        None => resolve_guarded_human_authority(ctx, tenancy, state).await?,
    };
    let display_id = nid.unwrap_or("<new>");
    let synthetic = matches!(
        inbox.inbox_kind,
        InboxItemKind::ToolAccessRequest | InboxItemKind::DecisionRequest
    )
    .then(|| Node {
        id: display_id.to_string(),
        tags: tags.to_vec(),
        owner: owner.to_string(),
        body: body.clone(),
        version: 0,
        updated_at: 0,
        deleted: false,
    });
    let mut decision_quorum = None;
    if let Some(ref syn) = synthetic {
        match inbox.inbox_kind {
            InboxItemKind::ToolAccessRequest => {
                check_tool_access_approver_state(syn, caller, auth, ops, state).await?;
            }
            InboxItemKind::DecisionRequest => {
                if is_tool_access_decision(&inbox) {
                    check_tool_access_approver_state(syn, caller, auth, ops, state).await?;
                }
                decision_quorum = check_decision_caller_state(DecisionCallerCheck {
                    nid: display_id,
                    node: syn,
                    caller,
                    auth_multi_user: auth.2,
                    tenancy,
                    ops,
                    state,
                })
                .await?;
            }
            _ => {}
        }
    }
    if matches!(
        inbox.status,
        InboxItemStatus::Cancelled | InboxItemStatus::Expired
    ) {
        return Ok(());
    }
    match inbox.inbox_kind {
        InboxItemKind::InputRequest => {
            let raw = non_null_field(body, "response").unwrap_or(body);
            validate_inbox_input_response_state(raw, body, caller, auth, state).await?;
        }
        InboxItemKind::DecisionRequest => {
            let explicit_or_multi = if let Some((ref policy, sf, ref elig)) = decision_quorum {
                let Some(explicit_id) = nid else {
                    return Err(CommitError::Validation(
                        "terminal decision_request with approval policy requires explicit node id"
                            .into(),
                    ));
                };
                validate_decision_quorum_state(DecisionQuorumCheck {
                    approver: ApproverCheckCtx {
                        nid: explicit_id,
                        policy,
                        elig,
                        tenancy,
                        sf,
                        state,
                    },
                    prev_body: None,
                    next_body: body,
                    next_status: inbox.status,
                    ops,
                })
                .await?;
                true
            } else {
                false
            };
            if !explicit_or_multi || inbox.status != InboxItemStatus::Denied {
                let ans = extract_decision_answer(body).ok_or_else(|| {
                    CommitError::Validation("decision response requires non-empty 'answer'".into())
                })?;
                validate_decision_answer(&inbox, ans).map_err(CommitError::Validation)?;
            }
        }
        InboxItemKind::ToolAccessRequest if inbox.status == InboxItemStatus::Approved => {
            let (policy, explicit_or_multi) =
                ApprovalPolicy::from_node_body(body, PolicyRole::Admin)
                    .map_err(CommitError::Validation)?;
            if explicit_or_multi {
                let Some(explicit_id) = nid else {
                    return Err(CommitError::Validation(
                        "approved tool_access_request with approval policy requires explicit node id"
                            .into(),
                    ));
                };
                let next_arr = parse_optional_approvals_array(explicit_id, body)?;
                let Some(ref syn) = synthetic else {
                    return Err(CommitError::Validation(
                        "missing tool_access_request node context".into(),
                    ));
                };
                let (sf, elig) = compute_inbox_eligibility_state(
                    explicit_id,
                    syn,
                    &policy,
                    auth.2,
                    tenancy,
                    ops,
                    state,
                )
                .await?;
                let caller_lc = caller.to_ascii_lowercase();
                if elig.is_vetoed_controller(&caller_lc) {
                    return Err(deny_perm(format!(
                        "E_APPROVAL_REQUIRED controller '{caller_lc}' cannot self-approve '{explicit_id}'"
                    )));
                }
                elig.require_non_empty()?;
                validate_aod_approved_quorum(AodQuorumCheck {
                    approver: ApproverCheckCtx {
                        nid: explicit_id,
                        policy: &policy,
                        elig: &elig,
                        tenancy,
                        sf,
                        state,
                    },
                    prev_body: body,
                    next_body: body,
                    next_arr,
                    ops,
                })
                .await?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) async fn validate_inbox_commit_ops(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let caller = ctx.caller.principal.trim();
    if is_store_principal(caller) {
        return Ok(());
    }
    let deny = |m: String| CommitError::PermissionDenied(format!("permission denied: {m}"));
    validate_approval_vote_ops(ctx, tenancy, ops, state).await?;
    let mut ids = BTreeSet::new();
    let mut strict_ids = BTreeSet::new();
    for op in ops {
        match op {
            CommitOp::PutNode {
                id,
                tags,
                owner,
                body,
            } => {
                let tagged = has_inbox_tag(tags);
                match id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(nid) if !nid.starts_with("state:") => {
                        if tagged || looks_inbox_id(nid) {
                            strict_ids.insert(nid.to_string());
                            ids.insert(nid.to_string());
                        } else if state.is_some() || tags.is_empty() || touches_inbox_body(body) {
                            ids.insert(nid.to_string());
                        }
                    }
                    None if tagged => {
                        let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                        let eff_owner = effective_staged_owner(owner, caller, None);
                        validate_new_inbox_node(NewInboxNodeReq {
                            ctx,
                            tenancy,
                            nid: None,
                            owner: &eff_owner,
                            tags: &norm,
                            body,
                            ops,
                            state,
                        })
                        .await?;
                    }
                    _ => {}
                }
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let nid = id.trim();
                if !nid.is_empty()
                    && !nid.starts_with("state:")
                    && (looks_inbox_id(nid) || touches_inbox_body(patch))
                {
                    if looks_inbox_id(nid) {
                        strict_ids.insert(nid.to_string());
                    }
                    ids.insert(nid.to_string());
                }
            }
            CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
                let nid = id.trim();
                let rel = has_inbox_tag(tags)
                    || has_domain_exemption_tag(tags)
                    || tags.iter().any(|t| is_status_tag(t));
                if !nid.is_empty() && !nid.starts_with("state:") && rel {
                    if has_inbox_tag(tags) || looks_inbox_id(nid) {
                        strict_ids.insert(nid.to_string());
                    }
                    ids.insert(nid.to_string());
                }
            }
            _ => {}
        }
    }

    let mut prev_map: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut staged: BTreeMap<String, StagedInboxNode> = BTreeMap::new();
    for nid in ids {
        if state.is_none() && !strict_ids.contains(&nid) {
            continue;
        }
        let prev = read_state_node(state, &nid).await?;
        if let Some(ref n) = prev {
            if is_inbox_guard_target(n) || has_inbox_tag(&n.tags) || strict_ids.contains(&nid) {
                staged.insert(
                    nid.clone(),
                    StagedInboxNode {
                        tags: n.tags.clone(),
                        body: n.body.clone(),
                        owner: n.owner.clone(),
                        exists: true,
                        deleted: false,
                    },
                );
            }
        } else if strict_ids.contains(&nid) {
            staged.insert(
                nid.clone(),
                StagedInboxNode {
                    tags: Vec::new(),
                    body: Value::Object(Default::default()),
                    owner: caller.to_string(),
                    exists: false,
                    deleted: false,
                },
            );
        }
        prev_map.insert(nid, prev);
    }
    for op in ops {
        match op {
            CommitOp::PutNode {
                id: Some(id),
                tags,
                owner,
                body,
            } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    if s.deleted || !s.exists {
                        if s.deleted {
                            s.tags.clear();
                        }
                        s.owner = effective_staged_owner(owner, caller, None);
                    }
                    let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                    if !norm.is_empty() {
                        s.tags = norm;
                    }
                    s.body = body.clone();
                    s.exists = true;
                    s.deleted = false;
                }
            }
            CommitOp::PatchNode { id, patch, actor } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    if s.deleted || !s.exists {
                        if s.deleted {
                            s.deleted = false;
                            s.tags.clear();
                            s.body = Value::Object(Default::default());
                        }
                        s.owner = effective_staged_owner(actor, caller, None);
                        s.exists = true;
                    }
                    apply_json_merge_patch(&mut s.body, patch).map_err(CommitError::Validation)?;
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    s.deleted = true;
                }
            }
            CommitOp::AddTags { id, tags, .. } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    s.tags.extend(tags.iter().cloned());
                    s.tags = normalize_tags(&s.tags).map_err(CommitError::Validation)?;
                }
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                if let Some(s) = staged.get_mut(id.trim()) {
                    let drop_set = normalize_tags(tags).map_err(CommitError::Validation)?;
                    s.tags.retain(|t| !drop_set.contains(t));
                }
            }
            _ => {}
        }
    }

    for (nid, s) in &staged {
        if s.deleted {
            continue;
        }
        let next_tags = &s.tags;
        let next_body = &s.body;
        let Some(prev) = prev_map.get(nid).and_then(Option::as_ref) else {
            if has_inbox_tag(next_tags) {
                validate_new_inbox_node(NewInboxNodeReq {
                    ctx,
                    tenancy,
                    nid: Some(nid.as_str()),
                    owner: &s.owner,
                    tags: next_tags,
                    body: next_body,
                    ops,
                    state,
                })
                .await?;
            }
            continue;
        };
        if !is_inbox_guard_target(prev) {
            if has_inbox_tag(next_tags) {
                validate_new_inbox_node(NewInboxNodeReq {
                    ctx,
                    tenancy,
                    nid: Some(nid.as_str()),
                    owner: &s.owner,
                    tags: next_tags,
                    body: next_body,
                    ops,
                    state,
                })
                .await?;
            }
            continue;
        }
        let prev_inbox = parse_guarded_inbox_node(prev)?;
        if !is_guarded_inbox_kind(prev_inbox.inbox_kind) {
            continue;
        }
        if !has_inbox_tag(next_tags) {
            return Err(CommitError::Validation(format!(
                "cannot strip inbox tag from '{nid}'"
            )));
        }
        if ["task", "goal", "knowledge"].iter().any(|dt| {
            next_tags.iter().any(|t| norm_tag_eq(t, dt))
                && !prev.tags.iter().any(|t| norm_tag_eq(t, dt))
        }) {
            return Err(CommitError::Validation(format!(
                "cannot add task/goal/knowledge tag to inbox item '{nid}'"
            )));
        }
        if has_domain_exemption_tag(next_tags) && !body_has_guarded_inbox_kind(next_body) {
            return Err(CommitError::Validation(format!(
                "cannot strip inbox_kind from domain-tagged inbox item '{nid}'"
            )));
        }
        let next_inbox =
            InboxNode::from_body_compat(next_body, next_tags, Some(prev_inbox.inbox_kind))
                .map_err(CommitError::Validation)?;
        let cu_meta_changed = (is_computer_approval_decision(prev_inbox.inbox_kind, &prev.body)
            || is_computer_approval_decision(next_inbox.inbox_kind, next_body))
            && non_null_field(&prev.body, "metadata") != non_null_field(next_body, "metadata");
        let req_approvals_changed =
            prev.body.get("required_approvals") != next_body.get("required_approvals");
        let ta_blocked_changed =
            is_tool_access_decision(&prev_inbox) != is_tool_access_decision(&next_inbox);
        let other_prompt_changed = next_inbox.inbox_kind != prev_inbox.inbox_kind
            || cu_meta_changed
            || ta_blocked_changed
            || INBOX_PROMPT_FIELDS
                .iter()
                .filter(|&&k| k != "required_approvals")
                .any(|k| non_null_field(&prev.body, k) != non_null_field(next_body, k));
        let prompt_changed = other_prompt_changed || req_approvals_changed;
        let flat_resp_changed = prev_inbox.inbox_kind == InboxItemKind::InputRequest
            && INBOX_FLAT_RESPONSE_FIELDS
                .iter()
                .any(|k| non_null_field(&prev.body, k) != non_null_field(next_body, k));
        let tally_changed = INBOX_TALLY_FIELDS
            .iter()
            .any(|k| non_null_field(&prev.body, k) != non_null_field(next_body, k));
        let resp_changed = flat_resp_changed
            || tally_changed
            || ["response", "answer", "verdict", "decision", "approval"]
                .iter()
                .any(|k| non_null_field(&prev.body, k) != non_null_field(next_body, k));
        let status_changed = next_inbox.status != prev_inbox.status;
        if !prompt_changed && !resp_changed && !status_changed {
            continue;
        }
        if !is_human_principal(caller) {
            let clean_close = !prompt_changed
                && !flat_resp_changed
                && !tally_changed
                && prev_inbox.status.is_pending()
                && is_requester_owner(caller, &prev.owner)
                && matches!(
                    next_inbox.status,
                    InboxItemStatus::Cancelled | InboxItemStatus::Expired
                )
                && ["response", "answer", "verdict", "approval"]
                    .iter()
                    .all(|k| non_null_field(&prev.body, k) == non_null_field(next_body, k))
                && (prev_inbox.inbox_kind != InboxItemKind::ToolAccessRequest
                    || is_clean_terminal_aod_body(next_body, next_inbox.status))
                && (prev_inbox.inbox_kind == InboxItemKind::ToolAccessRequest
                    || non_null_field(&prev.body, "decision")
                        == non_null_field(next_body, "decision"));
            if clean_close {
                continue;
            }
            return Err(deny(format!(
                "caller '{caller}' cannot resolve or alter inbox item '{nid}'"
            )));
        }
        let auth = resolve_guarded_human_authority(ctx, tenancy, state).await?;
        let ot = next_body.get("overridden_target").and_then(Value::as_str);
        let mut decision_quorum = None;
        match prev_inbox.inbox_kind {
            InboxItemKind::InputRequest => {
                check_inbox_target_state(prev, caller, auth, ot, state).await?;
            }
            InboxItemKind::DecisionRequest => {
                check_inbox_target_state(prev, caller, auth, ot, state).await?;
                if is_tool_access_decision(&prev_inbox) {
                    check_tool_access_approver_state(prev, caller, auth, ops, state).await?;
                }
                decision_quorum = check_decision_caller_state(DecisionCallerCheck {
                    nid,
                    node: prev,
                    caller,
                    auth_multi_user: auth.2,
                    tenancy,
                    ops,
                    state,
                })
                .await?;
            }
            InboxItemKind::ToolAccessRequest => {
                check_tool_access_approver_state(prev, caller, auth, ops, state).await?;
            }
            _ => {}
        }
        if other_prompt_changed {
            return Err(immutable_prompt_err(nid));
        }
        if !prev_inbox.status.is_pending() {
            if req_approvals_changed {
                return Err(immutable_prompt_err(nid));
            }
            return Err(CommitError::Validation(format!(
                "inbox item '{nid}' is already {}",
                prev_inbox.status.as_str()
            )));
        }
        if matches!(
            next_inbox.status,
            InboxItemStatus::Cancelled | InboxItemStatus::Expired
        ) {
            if req_approvals_changed {
                return Err(immutable_prompt_err(nid));
            }
            if decision_quorum.is_some() && tally_changed {
                return Err(CommitError::Validation(format!(
                    "cannot alter approval tally fields when closing decision_request '{nid}'"
                )));
            }
            continue;
        }
        if req_approvals_changed
            && !matches!(
                prev_inbox.inbox_kind,
                InboxItemKind::DecisionRequest | InboxItemKind::ToolAccessRequest
            )
        {
            return Err(immutable_prompt_err(nid));
        }
        match prev_inbox.inbox_kind {
            InboxItemKind::InputRequest => {
                let raw = non_null_field(next_body, "response").unwrap_or(next_body);
                validate_inbox_input_response_state(raw, &prev.body, caller, auth, state).await?;
            }
            InboxItemKind::DecisionRequest => {
                let explicit_or_multi = if let Some((ref policy, sf, ref elig)) = decision_quorum {
                    if req_approvals_changed {
                        let want = parse_allowed_required_approvals_update(
                            nid, &prev.body, next_body, policy,
                        )?;
                        let expected =
                            policy.effective_required_count(elig.eff.len().max(1)) as u64;
                        if want != expected {
                            return Err(immutable_prompt_err(nid));
                        }
                    }
                    validate_decision_quorum_state(DecisionQuorumCheck {
                        approver: ApproverCheckCtx {
                            nid,
                            policy,
                            elig,
                            tenancy,
                            sf,
                            state,
                        },
                        prev_body: Some(&prev.body),
                        next_body,
                        next_status: next_inbox.status,
                        ops,
                    })
                    .await?;
                    true
                } else {
                    if req_approvals_changed {
                        return Err(immutable_prompt_err(nid));
                    }
                    false
                };
                if !explicit_or_multi
                    || !matches!(
                        next_inbox.status,
                        InboxItemStatus::Pending | InboxItemStatus::Denied
                    )
                {
                    let ans = extract_decision_answer(next_body).ok_or_else(|| {
                        CommitError::Validation(
                            "decision response requires non-empty 'answer'".into(),
                        )
                    })?;
                    validate_decision_answer(&prev_inbox, ans).map_err(CommitError::Validation)?;
                }
            }
            InboxItemKind::ReviewRequest => {
                let raw_v = next_body
                    .get("verdict")
                    .or_else(|| next_body.pointer("/response/verdict"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CommitError::Validation("review response requires 'verdict'".into())
                    })?;
                let verdict = parse_review_verdict(raw_v).map_err(CommitError::Validation)?;
                let linked = ["task_id", "target_ref", "node_id"]
                    .iter()
                    .any(|k| non_null_field(&prev.body, k).is_some());
                if verdict == "approve"
                    && !linked
                    && prev.owner.trim().eq_ignore_ascii_case(caller)
                {
                    return Err(deny(format!(
                        "self-approval forbidden on '{nid}': '{caller}' is the review requester"
                    )));
                }
            }
            InboxItemKind::ToolAccessRequest => {
                let (policy, explicit_or_multi) =
                    ApprovalPolicy::from_node_body(&prev.body, PolicyRole::Admin)
                        .map_err(CommitError::Validation)?;
                if !explicit_or_multi {
                    if req_approvals_changed {
                        return Err(immutable_prompt_err(nid));
                    }
                } else {
                    let next_req = if req_approvals_changed {
                        Some(parse_allowed_required_approvals_update(
                            nid, &prev.body, next_body, &policy,
                        )?)
                    } else {
                        None
                    };
                    let next_arr =
                        validate_aod_approvals_append(nid, caller, &prev.body, next_body)?;
                    if next_req.is_some() || next_inbox.status == InboxItemStatus::Approved {
                        let (sf, elig) = compute_inbox_eligibility_state(
                            nid, prev, &policy, auth.2, tenancy, ops, state,
                        )
                        .await?;
                        elig.require_non_empty()?;
                        if let Some(want) = next_req {
                            let expected =
                                policy.effective_required_count(elig.eff.len().max(1)) as u64;
                            if want != expected {
                                return Err(immutable_prompt_err(nid));
                            }
                        }
                        if next_inbox.status == InboxItemStatus::Approved {
                            validate_aod_approved_quorum(AodQuorumCheck {
                                approver: ApproverCheckCtx {
                                    nid,
                                    policy: &policy,
                                    elig: &elig,
                                    tenancy,
                                    sf,
                                    state,
                                },
                                prev_body: &prev.body,
                                next_body,
                                next_arr,
                                ops,
                            })
                            .await?;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    validate_inbox_awaits_edges(ctx, tenancy, ops, state, &mut prev_map).await?;
    validate_inbox_resolution_events(ctx, tenancy, ops, state, &mut prev_map, &staged).await
}

struct InboxEligibilityState {
    member_rows: Vec<StoreMember>,
    eff: Vec<String>,
    proposed_ctrl: Option<String>,
    is_mu: bool,
    req_non_empty: bool,
}

impl InboxEligibilityState {
    fn require_non_empty(&self) -> Result<(), CommitError> {
        if self.req_non_empty && self.eff.is_empty() {
            return Err(CommitError::Validation(
                "E_APPROVAL_REQUIRED: no independent eligible approver after controller self-approval veto"
                    .into(),
            ));
        }
        Ok(())
    }

    fn is_vetoed_controller(&self, principal_lc: &str) -> bool {
        self.is_mu
            && self
                .proposed_ctrl
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(principal_lc))
    }

    fn includes_candidate(&self, principal_lc: &str) -> bool {
        self.eff.is_empty() || self.eff.iter().any(|e| e.eq_ignore_ascii_case(principal_lc))
    }
}

struct ApproverCheckCtx<'a> {
    nid: &'a str,
    policy: &'a ApprovalPolicy,
    elig: &'a InboxEligibilityState,
    tenancy: Option<&'a TenancyMode>,
    sf: &'a StateFn,
    state: &'a Option<StateFn>,
}

struct DecisionCallerCheck<'a> {
    nid: &'a str,
    node: &'a Node,
    caller: &'a str,
    auth_multi_user: bool,
    tenancy: Option<&'a TenancyMode>,
    ops: &'a [CommitOp],
    state: &'a Option<StateFn>,
}

struct AodQuorumCheck<'a> {
    approver: ApproverCheckCtx<'a>,
    prev_body: &'a Value,
    next_body: &'a Value,
    next_arr: Option<&'a [Value]>,
    ops: &'a [CommitOp],
}

struct DecisionQuorumCheck<'a> {
    approver: ApproverCheckCtx<'a>,
    prev_body: Option<&'a Value>,
    next_body: &'a Value,
    next_status: InboxItemStatus,
    ops: &'a [CommitOp],
}

struct VoteSetSpec<'a> {
    kind_label: &'a str,
    verdict: ApprovalVerdict,
    expected_op: &'a str,
    expected_sha: &'a str,
    ops: &'a [CommitOp],
}

fn deny_perm(msg: String) -> CommitError {
    CommitError::PermissionDenied(format!("{PERMISSION_DENIED_PREFIX}{msg}"))
}

fn parse_allowed_required_approvals_update(
    nid: &str,
    prev_body: &Value,
    next_body: &Value,
    policy: &ApprovalPolicy,
) -> Result<u64, CommitError> {
    let prev_absent = non_null_field(prev_body, "required_approvals").is_none();
    let dynamic_rule = matches!(policy.rule, ApprovalRule::Majority | ApprovalRule::Everyone);
    if !prev_absent && !dynamic_rule {
        return Err(immutable_prompt_err(nid));
    }
    next_body
        .get("required_approvals")
        .and_then(Value::as_u64)
        .ok_or_else(|| immutable_prompt_err(nid))
}

fn parse_optional_approvals_array<'a>(
    nid: &str,
    body: &'a Value,
) -> Result<Option<&'a [Value]>, CommitError> {
    match non_null_field(body, "approvals") {
        None => Ok(None),
        Some(Value::Array(arr)) => Ok(Some(arr.as_slice())),
        Some(_) => Err(CommitError::Validation(format!(
            "approvals on '{nid}' must be an array"
        ))),
    }
}

fn validate_aod_approvals_append<'a>(
    nid: &str,
    caller: &str,
    prev_body: &Value,
    next_body: &'a Value,
) -> Result<Option<&'a [Value]>, CommitError> {
    let prev_arr = prev_body.get("approvals").and_then(Value::as_array);
    let prev_arr_len = prev_arr.map_or(0, Vec::len);
    let next_arr = parse_optional_approvals_array(nid, next_body)?;
    if let Some(arr) = next_arr {
        if arr.len() < prev_arr_len {
            return Err(CommitError::Validation(format!(
                "cannot shrink approvals array on '{nid}'"
            )));
        }
        if let Some(pa) = prev_arr {
            if &arr[..pa.len()] != pa.as_slice() {
                return Err(CommitError::Validation(format!(
                    "cannot mutate prior approvals on '{nid}'"
                )));
            }
        }
        for added in &arr[prev_arr_len..] {
            let p = added
                .as_str()
                .or_else(|| added.get("principal").and_then(Value::as_str))
                .map(str::trim)
                .unwrap_or("");
            if !p.eq_ignore_ascii_case(caller) {
                return Err(deny_perm(format!(
                    "caller '{caller}' cannot record approval on behalf of '{p}' on '{nid}'"
                )));
            }
        }
    } else if prev_arr_len > 0 {
        return Err(CommitError::Validation(format!(
            "cannot drop approvals array on '{nid}'"
        )));
    }
    Ok(next_arr)
}

async fn resolve_voter_role_state(
    sf: &StateFn,
    state: &Option<StateFn>,
    voter: &str,
    member_rows: &[StoreMember],
    tenancy: Option<&TenancyMode>,
    is_mu: bool,
) -> Result<(PolicyRole, bool), CommitError> {
    let clean = voter.trim();
    let voter_lc = clean.to_ascii_lowercase();
    let mut flags = read_human_actor_flags_state(sf, clean)
        .await
        .map_err(CommitError::Backend)?;
    let mut pks = BTreeSet::from([clean.to_string()]);
    if voter_lc != clean {
        pks.insert(voter_lc.clone());
    }
    for m in member_rows {
        let pk = m.principal.trim();
        if !pk.is_empty() && pk.eq_ignore_ascii_case(&voter_lc) {
            pks.insert(pk.to_string());
        }
    }
    let mut matched = None;
    for pk in pks {
        if pk != clean && pk != voter_lc {
            fold_actor_node_state(sf, &pk, false, &mut flags)
                .await
                .map_err(CommitError::Backend)?;
        }
        if let Some(val) = fetch_table_row_by_pk(state, STORE_MEMBERS_TABLE, &pk)
            .await
            .map_err(CommitError::Backend)?
        {
            let m: StoreMember = serde_json::from_value(val).map_err(|e| {
                CommitError::Backend(format!("invalid store_members row '{pk}': {e}"))
            })?;
            let resolved = member_approver_role(&m).map_err(CommitError::Backend)?;
            matched = Some(fold_approver_role(matched, resolved));
        }
    }
    if !member_rows.is_empty() || matched.is_some() {
        if flags.blocked || voter_lc.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
            return Ok((PolicyRole::Guest, false));
        }
        return Ok(matched.unwrap_or((PolicyRole::Guest, false)));
    }
    Ok(fallback_approver_role(clean, tenancy, is_mu, flags))
}

fn parse_voter_entry(nid: &str, field: &str, raw: Option<&str>) -> Result<String, CommitError> {
    let clean = raw.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
        CommitError::Validation(format!(
            "{field} on '{nid}' must contain non-empty string principals"
        ))
    })?;
    if !is_human_principal(clean) {
        return Err(CommitError::Validation(format!(
            "{field} entry '{clean}' on '{nid}' must be a canonical human:* principal"
        )));
    }
    Ok(clean.to_ascii_lowercase())
}

fn collect_voter_string_list(
    nid: &str,
    body: &Value,
    field: &str,
    voters: &mut BTreeSet<String>,
    raw_aliases: &mut BTreeSet<String>,
) -> Result<(), CommitError> {
    let Some(raw_list) = non_null_field(body, field) else {
        return Ok(());
    };
    let Some(arr) = raw_list.as_array() else {
        return Err(CommitError::Validation(format!(
            "{field} on '{nid}' must be an array of human:* principals"
        )));
    };
    for item in arr {
        let lc = parse_voter_entry(nid, field, item.as_str())?;
        if let Some(raw) = item.as_str().map(str::trim).filter(|s| *s != lc) {
            raw_aliases.insert(raw.to_string());
        }
        voters.insert(lc);
    }
    Ok(())
}

fn collect_approvals_slice(
    nid: &str,
    arr: Option<&[Value]>,
    voters: &mut BTreeSet<String>,
    raw_aliases: &mut BTreeSet<String>,
) -> Result<(), CommitError> {
    let Some(items) = arr else {
        return Ok(());
    };
    for item in items {
        let raw_opt = item
            .as_str()
            .or_else(|| item.get("principal").and_then(Value::as_str));
        let lc = parse_voter_entry(nid, "approvals", raw_opt)?;
        if let Some(raw) = raw_opt.map(str::trim).filter(|s| *s != lc) {
            raw_aliases.insert(raw.to_string());
        }
        voters.insert(lc);
    }
    Ok(())
}

fn collect_prior_human_entries(body: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (field, allow_obj) in [
        ("approved_by_list", false),
        ("approvals", true),
        ("rejections", false),
    ] {
        let Some(arr) = body.get(field).and_then(Value::as_array) else {
            continue;
        };
        for item in arr {
            let raw = item
                .as_str()
                .or_else(|| allow_obj.then(|| item.get("principal")?.as_str()).flatten());
            if let Some(clean) = raw.map(str::trim).filter(|s| is_human_principal(s)) {
                out.insert(clean.to_ascii_lowercase());
            }
        }
    }
    out
}

async fn compute_inbox_eligibility_state<'a>(
    nid: &str,
    node: &Node,
    policy: &ApprovalPolicy,
    auth_multi_user: bool,
    tenancy: Option<&TenancyMode>,
    ops: &[CommitOp],
    state: &'a Option<StateFn>,
) -> Result<(&'a StateFn, InboxEligibilityState), CommitError> {
    let Some(sf) = state.as_ref() else {
        return Err(CommitError::Backend(format!(
            "cannot verify approval quorum for '{nid}' without state"
        )));
    };
    let member_rows = load_members_from_state(state)
        .await
        .map_err(CommitError::Backend)?;
    let is_mu = if auth_multi_user
        || !member_rows.is_empty()
        || matches!(tenancy, Some(TenancyMode::MultiUser { .. }))
    {
        true
    } else {
        is_multi_user_state(state).await.map_err(CommitError::Backend)?
    };
    let proposer = inbox_approval_proposer(node, policy);
    let resolved_ctrl = match proposer {
        Some(p) if is_agent_principal(p) || owned_agent_namespace_owner(p).is_some() => {
            effective_controller_state(state, p, ops)
                .await
                .map_err(CommitError::Backend)?
        }
        _ => None,
    };
    let proposed_ctrl =
        reconcile_proposed_controller(resolved_ctrl, policy).map_err(CommitError::Validation)?;
    let eff = build_effective_eligible(
        policy,
        &member_rows,
        tenancy,
        proposed_ctrl.as_deref(),
        is_mu,
    )
    .map_err(CommitError::Backend)?;
    let req_non_empty = requires_non_empty_eligible(policy, proposed_ctrl.as_deref(), is_mu);
    Ok((
        sf,
        InboxEligibilityState {
            member_rows,
            eff,
            proposed_ctrl,
            is_mu,
            req_non_empty,
        },
    ))
}

async fn verify_eligible_approver_state(
    ctx: &ApproverCheckCtx<'_>,
    principal: &str,
    label: &str,
) -> Result<(), CommitError> {
    let clean = principal.trim();
    let lc = clean.to_ascii_lowercase();
    let nid = ctx.nid;
    if ctx.elig.is_vetoed_controller(&lc) {
        return Err(deny_perm(format!(
            "E_APPROVAL_REQUIRED controller '{lc}' cannot self-approve '{nid}'"
        )));
    }
    if ctx.elig.is_mu && lc.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Err(deny_perm(format!(
            "{label} '{lc}' is not an eligible multi-user approver for '{nid}'"
        )));
    }
    if !ctx.elig.includes_candidate(&lc) {
        return Err(deny_perm(format!(
            "{label} '{lc}' is not in effective_eligible for '{nid}'"
        )));
    }
    let (role, active) = resolve_voter_role_state(
        ctx.sf,
        ctx.state,
        clean,
        &ctx.elig.member_rows,
        ctx.tenancy,
        ctx.elig.is_mu,
    )
    .await?;
    if !active || role < ctx.policy.min_approver_role {
        return Err(deny_perm(format!(
            "{label} '{lc}' is inactive or lacks required role {} for '{nid}'",
            ctx.policy.min_approver_role.as_str()
        )));
    }
    Ok(())
}

async fn check_raw_voter_aliases(
    sf: &StateFn,
    nid: &str,
    raw_aliases: &BTreeSet<String>,
) -> Result<(), CommitError> {
    for alias in raw_aliases {
        let mut alias_flags = HumanActorNodeFlags::default();
        fold_actor_node_state(sf, alias, false, &mut alias_flags)
            .await
            .map_err(CommitError::Backend)?;
        if alias_flags.blocked {
            return Err(deny_perm(format!(
                "voter '{alias}' is deleted, suspended, or revoked for '{nid}'"
            )));
        }
    }
    Ok(())
}

async fn read_vote_node_state(
    vote_id: &str,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<Option<(Vec<String>, String, Value)>, CommitError> {
    let batch_vote = ops.iter().find_map(|op| match op {
        CommitOp::PutNode {
            id: Some(id),
            tags,
            owner,
            body,
        } if id.trim() == vote_id => Some((tags.clone(), owner.clone(), body.clone())),
        _ => None,
    });
    if batch_vote.is_some() {
        return Ok(batch_vote);
    }
    Ok(read_state_node(state, vote_id)
        .await?
        .map(|vn| (vn.tags, vn.owner, vn.body)))
}

async fn verify_voter_set_state(
    ctx: &ApproverCheckCtx<'_>,
    voters: &BTreeSet<String>,
    spec: &VoteSetSpec<'_>,
) -> Result<(), CommitError> {
    let nid = ctx.nid;
    let kind = spec.kind_label;
    for v in voters {
        verify_eligible_approver_state(ctx, v, "voter").await?;
        let vote_id = approval_vote_node_id(nid, v);
        let Some((vtags, vowner, vbody)) = read_vote_node_state(&vote_id, spec.ops, ctx.state).await?
        else {
            return Err(CommitError::Validation(format!(
                "{kind} '{nid}' missing immutable ApprovalVoteNode '{vote_id}' for '{v}'"
            )));
        };
        let parsed: ApprovalVoteBody = serde_json::from_value(vbody).map_err(|e| {
            CommitError::Validation(format!("invalid ApprovalVoteNode '{vote_id}': {e}"))
        })?;
        if !vowner.trim().eq_ignore_ascii_case(v)
            || !parsed.voter.trim().eq_ignore_ascii_case(v)
            || parsed.approval_id.trim() != nid
            || parsed.verdict != spec.verdict
            || !vtags.iter().any(|t| norm_tag_eq(t, "approval_vote"))
            || !has_single_verdict_tag(&vtags, spec.verdict)
            || parsed.op.trim() != spec.expected_op
            || !parsed
                .params_sha256
                .trim()
                .eq_ignore_ascii_case(spec.expected_sha)
        {
            return Err(CommitError::Validation(format!(
                "{kind} '{nid}' ApprovalVoteNode '{vote_id}' verification failed"
            )));
        }
    }
    Ok(())
}

async fn check_decision_caller_state<'a>(
    c: DecisionCallerCheck<'a>,
) -> Result<Option<(ApprovalPolicy, &'a StateFn, InboxEligibilityState)>, CommitError> {
    let (policy, explicit_or_multi) =
        ApprovalPolicy::from_node_body(&c.node.body, PolicyRole::Owner)
            .map_err(CommitError::Validation)?;
    let has_command_id = body_has_command_id(&c.node.body);
    if !explicit_or_multi && !has_command_id {
        return Ok(None);
    }
    let (sf, elig) = compute_inbox_eligibility_state(
        c.nid,
        c.node,
        &policy,
        c.auth_multi_user,
        c.tenancy,
        c.ops,
        c.state,
    )
    .await?;
    let caller_lc = c.caller.to_ascii_lowercase();
    if elig.is_vetoed_controller(&caller_lc) {
        return Err(deny_perm(format!(
            "E_APPROVAL_REQUIRED controller '{caller_lc}' cannot self-approve '{}'",
            c.nid
        )));
    }
    if !explicit_or_multi {
        return Ok(None);
    }
    elig.require_non_empty()?;
    let approver = ApproverCheckCtx {
        nid: c.nid,
        policy: &policy,
        elig: &elig,
        tenancy: c.tenancy,
        sf,
        state: c.state,
    };
    verify_eligible_approver_state(&approver, c.caller, "caller").await?;
    Ok(Some((policy, sf, elig)))
}

async fn validate_aod_approved_quorum(q: AodQuorumCheck<'_>) -> Result<(), CommitError> {
    let AodQuorumCheck {
        approver,
        prev_body,
        next_body,
        next_arr,
        ops,
    } = q;
    let nid = approver.nid;
    let req_n = approver
        .policy
        .effective_required_count(approver.elig.eff.len().max(1));
    let (expected_op, expected_sha) =
        super::commit_checks::resolve_aod_op_and_params_sha(prev_body, approver.policy);
    let mut voters = BTreeSet::new();
    let mut raw_aliases = BTreeSet::new();
    collect_voter_string_list(nid, next_body, "approved_by_list", &mut voters, &mut raw_aliases)?;
    collect_approvals_slice(nid, next_arr, &mut voters, &mut raw_aliases)?;
    if voters.len() < req_n {
        return Err(CommitError::Validation(format!(
            "tool_access_request '{nid}' requires {req_n} verified human approvals (got {})",
            voters.len()
        )));
    }
    check_raw_voter_aliases(approver.sf, nid, &raw_aliases).await?;
    verify_voter_set_state(
        &approver,
        &voters,
        &VoteSetSpec {
            kind_label: "tool_access_request",
            verdict: ApprovalVerdict::Approve,
            expected_op: &expected_op,
            expected_sha: &expected_sha,
            ops,
        },
    )
    .await
}

fn check_decision_count_field(
    nid: &str,
    prev_body: Option<&Value>,
    next_body: &Value,
    field: &str,
    expected: usize,
) -> Result<(), CommitError> {
    let prev_had = prev_body.and_then(|p| non_null_field(p, field)).is_some();
    match next_body.get(field) {
        Some(raw) if raw.as_u64() == Some(expected as u64) => Ok(()),
        None if !prev_had => Ok(()),
        _ => Err(CommitError::Validation(format!(
            "decision_request '{nid}' {field} must equal {expected}"
        ))),
    }
}

async fn validate_decision_quorum_state(q: DecisionQuorumCheck<'_>) -> Result<(), CommitError> {
    let DecisionQuorumCheck {
        approver,
        prev_body,
        next_body,
        next_status,
        ops,
    } = q;
    let nid = approver.nid;
    let (expected_op, expected_sha) =
        resolve_decision_op_and_params_sha(prev_body.unwrap_or(next_body), approver.policy);
    let mut approves = BTreeSet::new();
    let mut rejects = BTreeSet::new();
    let mut raw_aliases = BTreeSet::new();
    collect_voter_string_list(
        nid,
        next_body,
        "approved_by_list",
        &mut approves,
        &mut raw_aliases,
    )?;
    let next_arr = parse_optional_approvals_array(nid, next_body)?;
    collect_approvals_slice(nid, next_arr, &mut approves, &mut raw_aliases)?;
    collect_voter_string_list(nid, next_body, "rejections", &mut rejects, &mut raw_aliases)?;

    if prev_body.is_some()
        && (!approves.is_empty() || !rejects.is_empty())
        && !resolve_decision_op_and_params_sha(next_body, approver.policy)
            .1
            .eq_ignore_ascii_case(&expected_sha)
    {
        return Err(CommitError::Validation(format!(
            "decision_request '{nid}' body mutation causes params_sha256 mismatch"
        )));
    }
    check_decision_count_field(nid, prev_body, next_body, "approval_count", approves.len())?;
    check_decision_count_field(nid, prev_body, next_body, "reject_count", rejects.len())?;
    let prev_elig_cnt = prev_body.and_then(|p| p.get("eligible_count"));
    if next_body.get("eligible_count") != prev_elig_cnt {
        check_decision_count_field(
            nid,
            prev_body,
            next_body,
            "eligible_count",
            approver.elig.eff.len(),
        )?;
    }
    if let Some(reason) = non_null_field(next_body, "rejection_reason") {
        if next_status != InboxItemStatus::Denied
            || reason.as_str().is_none_or(|s| s.trim().is_empty())
        {
            return Err(CommitError::Validation(format!(
                "decision_request '{nid}' rejection_reason requires a non-empty string on denied status"
            )));
        }
    }

    if let Some(pb) = prev_body {
        for pv in collect_prior_human_entries(pb) {
            if approves.contains(&pv)
                || rejects.contains(&pv)
                || approver.elig.is_vetoed_controller(&pv)
                || !approver.elig.includes_candidate(&pv)
            {
                continue;
            }
            let vote_id = approval_vote_node_id(nid, &pv);
            if let Some((vtags, _, _)) = read_vote_node_state(&vote_id, ops, approver.state).await? {
                if vtags.iter().any(|t| norm_tag_eq(t, "approval_vote")) {
                    return Err(CommitError::Validation(format!(
                        "decision_request '{nid}' cannot drop prior vote-backed entry '{pv}'"
                    )));
                }
            }
        }
    }

    check_raw_voter_aliases(approver.sf, nid, &raw_aliases).await?;
    for (voters, verdict) in [
        (&approves, ApprovalVerdict::Approve),
        (&rejects, ApprovalVerdict::Reject),
    ] {
        verify_voter_set_state(
            &approver,
            voters,
            &VoteSetSpec {
                kind_label: "decision_request",
                verdict,
                expected_op: &expected_op,
                expected_sha: &expected_sha,
                ops,
            },
        )
        .await?;
    }

    let approve_vec: Vec<String> = approves.into_iter().collect();
    let reject_vec: Vec<String> = rejects.into_iter().collect();
    let tally = evaluate_approval_tally(
        approver.policy,
        &approver.elig.eff,
        &approve_vec,
        &reject_vec,
        approver.elig.req_non_empty,
    )
    .map_err(CommitError::Validation)?;
    let status_ok = matches!(
        (next_status, &tally),
        (InboxItemStatus::Pending, ApprovalTallyOutcome::Pending { .. })
            | (
                InboxItemStatus::Resolved | InboxItemStatus::Approved | InboxItemStatus::Responded,
                ApprovalTallyOutcome::Approved { .. },
            )
            | (InboxItemStatus::Denied, ApprovalTallyOutcome::Rejected { .. })
    );
    if !status_ok {
        return Err(CommitError::Validation(format!(
            "decision_request '{nid}' status '{}' does not match approval tally",
            next_status.as_str()
        )));
    }
    Ok(())
}

pub(crate) struct DecisionQuorumVoteReq<'a> {
    pub(crate) store: &'a dyn StoreBackend,
    pub(crate) caller: &'a impromptu_core::state::Caller,
    pub(crate) node: &'a Node,
    pub(crate) inbox: &'a mut InboxNode,
    pub(crate) answer: Option<&'a str>,
    pub(crate) cancelled: bool,
    pub(crate) tenancy: Option<&'a TenancyMode>,
    pub(crate) overridden_target: Option<&'a str>,
}

pub(crate) fn resolve_decision_quorum_vote(
    req: DecisionQuorumVoteReq<'_>,
) -> Result<Option<Node>, String> {
    let DecisionQuorumVoteReq {
        store,
        caller,
        node,
        inbox,
        answer,
        cancelled,
        tenancy,
        overridden_target,
    } = req;
    let (policy, explicit_or_multi) =
        ApprovalPolicy::from_node_body(&node.body, PolicyRole::Owner)?;
    let has_command_id = body_has_command_id(&node.body);
    if !explicit_or_multi && !has_command_id {
        return Ok(None);
    }
    let (effective_eligible, proposed_ctrl, is_mu) =
        super::commit_checks::compute_inbox_approval_eligibility(store, node, &policy, tenancy)?;
    let voter_trim = caller.principal.trim();
    let voter_lc = voter_trim.to_ascii_lowercase();
    if is_mu
        && proposed_ctrl
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(&voter_lc))
    {
        return Err(format!(
            "permission denied: E_APPROVAL_REQUIRED controller '{voter_lc}' cannot self-approve '{}'",
            node.id
        ));
    }
    if !explicit_or_multi {
        return Ok(None);
    }
    let req_non_empty = requires_non_empty_eligible(&policy, proposed_ctrl.as_deref(), is_mu);
    if req_non_empty && effective_eligible.is_empty() {
        return Err(
            "E_APPROVAL_REQUIRED: no independent eligible approver after controller self-approval veto".into(),
        );
    }
    if !effective_eligible.is_empty() && !effective_eligible.iter().any(|e| e == &voter_lc) {
        return Err(format!(
            "permission denied: caller '{voter_lc}' is not in effective_eligible for '{}'",
            node.id
        ));
    }
    let (role, active) =
        super::commit_checks::resolve_human_approver_role_in_store(store, voter_trim, tenancy)?;
    if !active || role < policy.min_approver_role {
        return Err(format!(
            "permission denied: caller '{voter_lc}' lacks active role {}",
            policy.min_approver_role.as_str()
        ));
    }
    let vote_id = approval_vote_node_id(&node.id, &voter_lc);
    if store.node_get(&vote_id).map_err(|e| e.to_string())?.is_some_and(|n| !n.deleted) {
        return Err(format!(
            "permission denied: caller '{voter_lc}' already voted on '{}'",
            node.id
        ));
    }
    let verdict = if cancelled
        || answer.is_some_and(|a| {
            matches!(a.trim().to_ascii_lowercase().as_str(), "reject" | "rejected" | "deny" | "denied")
        }) {
        ApprovalVerdict::Reject
    } else {
        ApprovalVerdict::Approve
    };
    let validated_approve_answer = if verdict == ApprovalVerdict::Approve {
        let raw =
            answer.ok_or_else(|| "decision response requires non-empty 'answer'".to_string())?;
        Some(validate_decision_answer(inbox, raw)?)
    } else {
        None
    };
    let resolved_at_ms = store.now_ms();
    let (expected_op, expected_sha) = resolve_decision_op_and_params_sha(&node.body, &policy);
    let (mut approves, mut rejects) = super::commit_checks::collect_verified_inbox_votes(
        super::commit_checks::InboxVoteCheckCtx {
            store,
            inbox_id: &node.id,
            expected_op: &expected_op,
            expected_params_sha: &expected_sha,
            policy: &policy,
            effective_eligible: &effective_eligible,
            proposed_ctrl: proposed_ctrl.as_deref(),
            is_mu,
            tenancy,
        },
    )?;
    match verdict {
        ApprovalVerdict::Approve => approves.push(voter_lc.clone()),
        ApprovalVerdict::Reject => rejects.push(voter_lc.clone()),
    }
    let tally = evaluate_approval_tally(&policy, &effective_eligible, &approves, &rejects, req_non_empty)?;
    let vote_body = serde_json::to_value(ApprovalVoteBody {
        approval_id: node.id.clone(),
        voter: voter_lc.clone(),
        verdict,
        op: expected_op,
        params_sha256: expected_sha,
        voted_at_ms: resolved_at_ms,
    }).map_err(|e| e.to_string())?;
    let vote_op = CommitOp::PutNode {
        id: Some(vote_id.clone()),
        tags: vec!["approval_vote".into(), verdict.tag_str().into()],
        owner: voter_lc.clone(),
        body: vote_body,
    };
    let edge_op = CommitOp::PutEdge {
        src: voter_lc.clone(),
        dst: Handle::Node(node.id.clone()),
        kind: Some(verdict.edge_kind().into()),
        actor: voter_lc,
    };
    let (next_status, terminal_verdict, reason_opt) = match &tally {
        ApprovalTallyOutcome::Pending { .. } => (InboxItemStatus::Pending, None, None),
        ApprovalTallyOutcome::Approved { .. } => (InboxItemStatus::Resolved, Some("approve"), None),
        ApprovalTallyOutcome::Rejected { reason, .. } => {
            (InboxItemStatus::Denied, Some("reject"), Some(reason.clone()))
        }
    };
    let req_n = policy.effective_required_count(effective_eligible.len().max(1));
    inbox.payload.insert("approved_by_list".into(), serde_json::json!(approves));
    inbox.payload.insert("approval_count".into(), serde_json::json!(approves.len()));
    inbox.payload.insert("rejections".into(), serde_json::json!(rejects));
    inbox.payload.insert("reject_count".into(), serde_json::json!(rejects.len()));
    inbox.payload.insert("eligible_count".into(), serde_json::json!(effective_eligible.len()));
    inbox.payload.insert("required_approvals".into(), serde_json::json!(req_n));
    if let Some(ot) = overridden_target {
        inbox.payload.insert("overridden_target".into(), serde_json::json!(ot));
    }
    let terminal_answer = terminal_verdict.map(|v| {
        let ans_s = match next_status {
            InboxItemStatus::Resolved => validated_approve_answer.as_deref().unwrap_or(v),
            _ if cancelled || verdict == ApprovalVerdict::Approve => v,
            _ => answer.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(v),
        };
        let response_val = serde_json::json!({ "text": ans_s, "value": ans_s, "verdict": v });
        inbox.payload.insert("verdict".into(), serde_json::json!(v));
        inbox.payload.insert("resolved_by".into(), serde_json::json!(caller.principal));
        inbox.payload.insert("resolved_at".into(), serde_json::json!(resolved_at_ms));
        inbox.payload.insert("answer".into(), serde_json::json!(ans_s));
        inbox.payload.insert("response".into(), response_val.clone());
        (v, ans_s, response_val)
    });
    if let Some(ref r) = reason_opt {
        inbox.payload.insert("rejection_reason".into(), serde_json::json!(r));
    }
    let (next_tags, new_body) = inbox.transition_tags_and_body(&node.tags, next_status)?;
    let mut ops = vec![
        vote_op,
        edge_op,
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: next_tags,
            owner: node.owner.clone(),
            body: new_body,
        },
    ];
    if let Some((v, ans_s, response_val)) = terminal_answer {
        let mut ev_payload = serde_json::json!({
            "node_id": node.id,
            "request_id": node.id,
            "status": next_status.as_str(),
            "verdict": v,
            "cancelled": cancelled,
            "answer": ans_s,
            "response": response_val,
            "resolved_by": caller.principal,
            "resolved_at": resolved_at_ms,
            "handles": [format!("node:{}", node.id)],
        });
        if let Some(ot) = overridden_target {
            ev_payload["overridden_target"] = serde_json::json!(ot);
        }
        ops.push(CommitOp::EmitEvent {
            kind: DECISION_RESOLVED_EVENT.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: ev_payload,
        });
    }
    let pre = [
        Precondition::NodeVersion { id: vote_id, expected: 0 },
        Precondition::NodeVersion { id: node.id.clone(), expected: node.version },
    ];
    let mut meta = caller_commit_meta_for_tenancy(store, &caller.principal, tenancy)?;
    if meta.provenance.is_none()
        && is_mu
        && role == PolicyRole::Owner
        && is_computer_approval_inbox_body(&node.body)
        && is_store_owner_caller(store, &caller.principal)?
    {
        meta.provenance = Some(CommitProvenance::Directive);
        meta.caller_privilege = Some(CommitPrivilege::Owner);
    }
    store.commit_with_meta(&caller.principal, &pre, &ops, &meta).map_err(|e| e.to_string())?;
    let updated = store
        .node_get(&node.id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("node '{}' missing after commit", node.id))?;
    Ok(Some(updated))
}

async fn validate_approval_vote_ops(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let caller = ctx.caller.principal.trim();
    let deny = |m: String| CommitError::PermissionDenied(format!("permission denied: {m}"));
    let mut seen_vote_ids = BTreeSet::new();
    let mut caller_checked = false;
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, owner, body } => {
                let is_vote_id = id.as_deref().is_some_and(|s| s.trim().starts_with("vote:"));
                let is_vote_tag = tags.iter().any(|t| norm_tag_eq(t, "approval_vote"));
                if !is_vote_id && !is_vote_tag {
                    continue;
                }
                if !is_human_principal(caller) {
                    return Err(deny(format!("non-human '{caller}' cannot cast ApprovalVoteNode")));
                }
                if !caller_checked {
                    let _ = resolve_guarded_human_authority(ctx, tenancy, state).await?;
                    caller_checked = true;
                }
                let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(CommitError::Validation("ApprovalVoteNode requires explicit vote:* id".into()));
                };
                if !seen_vote_ids.insert(nid.to_string()) {
                    return Err(CommitError::Validation(format!(
                        "duplicate ApprovalVoteNode '{nid}' in commit batch"
                    )));
                }
                if read_state_node(state, nid).await?.is_some() {
                    return Err(CommitError::Validation(format!("ApprovalVoteNode '{nid}' is immutable")));
                }
                if !owner.trim().eq_ignore_ascii_case(caller) {
                    return Err(deny(format!("ApprovalVoteNode '{nid}' owner must equal caller '{caller}'")));
                }
                let parsed: ApprovalVoteBody = serde_json::from_value(body.clone())
                    .map_err(|e| CommitError::Validation(format!("invalid ApprovalVoteNode '{nid}': {e}")))?;
                if !parsed.voter.trim().eq_ignore_ascii_case(caller)
                    || nid != approval_vote_node_id(&parsed.approval_id, caller)
                    || !is_vote_tag
                    || !has_single_verdict_tag(tags, parsed.verdict)
                {
                    return Err(CommitError::Validation(format!("ApprovalVoteNode '{nid}' voter/id/tag mismatch")));
                }
            }
            CommitOp::PatchNode { id, .. }
            | CommitOp::DeleteNode { id, .. }
            | CommitOp::AddTags { id, .. }
            | CommitOp::RemoveTags { id, .. } => {
                let nid = id.trim();
                let mut is_vote = nid.starts_with("vote:");
                if !is_vote && state.is_some() {
                    if let Some(prev) = read_state_node(state, nid).await? {
                        is_vote = prev.tags.iter().any(|t| norm_tag_eq(t, "approval_vote"));
                    }
                }
                if is_vote {
                    return Err(CommitError::Validation(format!("ApprovalVoteNode '{nid}' is immutable")));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

async fn validate_inbox_awaits_edges(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
    prev_map: &mut BTreeMap<String, Option<Node>>,
) -> Result<(), CommitError> {
    let caller = ctx.caller.principal.trim();
    let deny = |m: String| CommitError::PermissionDenied(format!("permission denied: {m}"));
    for op in ops {
        let src = match op {
            CommitOp::PutEdge { src, kind, .. }
                if kind
                    .as_deref()
                    .is_some_and(|k| k.trim().eq_ignore_ascii_case(EDGE_KIND_AWAITS_READ)) =>
            {
                src.trim()
            }
            CommitOp::DeleteEdge { src, dst, kind, .. } => {
                let k = kind.as_deref().map(str::trim).unwrap_or("");
                let is_awaits = k.eq_ignore_ascii_case(EDGE_KIND_AWAITS_READ);
                let is_untyped_target =
                    k.is_empty() && matches!(dst, Handle::Human(_) | Handle::Role(_));
                if !is_awaits && !is_untyped_target {
                    continue;
                }
                src.trim()
            }
            _ => continue,
        };
        if src.is_empty() || src.starts_with("state:") {
            continue;
        }
        if state.is_none() && !looks_inbox_id(src) {
            continue;
        }
        if !prev_map.contains_key(src) {
            prev_map.insert(src.to_string(), read_state_node(state, src).await?);
        }
        let Some(prev) = prev_map.get(src).and_then(Option::as_ref) else {
            continue;
        };
        if !is_inbox_guard_target(prev) {
            continue;
        }
        let prev_inbox = parse_guarded_inbox_node(prev)?;
        if !prev_inbox.status.is_pending()
            || !matches!(
                prev_inbox.inbox_kind,
                InboxItemKind::InputRequest | InboxItemKind::DecisionRequest
            )
        {
            continue;
        }
        if !is_human_principal(caller) {
            return Err(deny(format!(
                "caller '{caller}' cannot mutate awaits edges on pending inbox item '{src}'"
            )));
        }
        let (is_owner, _, _) = resolve_guarded_human_authority(ctx, tenancy, state).await?;
        if !is_owner {
            return Err(deny(format!(
                "caller '{caller}' cannot mutate awaits edges on pending inbox item '{src}' (requires Store Owner)"
            )));
        }
    }
    Ok(())
}

fn validate_paired_decision_event(
    nid: &str,
    ref_inbox: &InboxNode,
    ref_body: &Value,
    payload: &Value,
    staged: &BTreeMap<String, StagedInboxNode>,
) -> Result<bool, CommitError> {
    if ref_inbox.inbox_kind != InboxItemKind::DecisionRequest {
        return Ok(false);
    }
    let (_, explicit_or_multi) = ApprovalPolicy::from_node_body(ref_body, PolicyRole::Owner)
        .map_err(CommitError::Validation)?;
    if !explicit_or_multi && !body_has_command_id(ref_body) {
        return Ok(false);
    }
    let Some(s) = staged.get(nid).filter(|s| !s.deleted && s.exists) else {
        return Err(CommitError::Validation(format!(
            "'{DECISION_RESOLVED_EVENT}' for '{nid}' requires a matching terminal inbox update in the same commit"
        )));
    };
    let next_inbox =
        InboxNode::from_body_compat(&s.body, &s.tags, Some(InboxItemKind::DecisionRequest))
            .map_err(CommitError::Validation)?;
    if next_inbox.status.is_pending() {
        return Err(CommitError::Validation(format!(
            "'{DECISION_RESOLVED_EVENT}' for '{nid}' cannot be emitted while inbox item remains pending"
        )));
    }
    let ev_status = payload
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CommitError::Validation(format!(
                "'{DECISION_RESOLVED_EVENT}' for '{nid}' requires matching 'status'"
            ))
        })
        .and_then(|raw| InboxItemStatus::parse(raw).map_err(CommitError::Validation))?;
    if ev_status != next_inbox.status {
        return Err(CommitError::Validation(format!(
            "'{DECISION_RESOLVED_EVENT}' status '{}' does not match staged status '{}' for '{nid}'",
            ev_status.as_str(),
            next_inbox.status.as_str()
        )));
    }
    let is_denied_or_cancelled = matches!(
        next_inbox.status,
        InboxItemStatus::Denied | InboxItemStatus::Cancelled
    );
    if let Some(c_val) = non_null_field(payload, "cancelled") {
        let Some(ev_cancelled) = c_val.as_bool() else {
            return Err(CommitError::Validation(format!(
                "'{DECISION_RESOLVED_EVENT}' for '{nid}' has non-boolean 'cancelled'"
            )));
        };
        if ev_cancelled && !is_denied_or_cancelled {
            return Err(CommitError::Validation(format!(
                "'{DECISION_RESOLVED_EVENT}' for '{nid}' cannot set cancelled=true for status '{}'",
                next_inbox.status.as_str()
            )));
        }
        if !ev_cancelled && next_inbox.status == InboxItemStatus::Cancelled {
            return Err(CommitError::Validation(format!(
                "'{DECISION_RESOLVED_EVENT}' for '{nid}' must set cancelled=true for cancelled status"
            )));
        }
    }
    if let Some(ev_v) = non_null_field(payload, "verdict") {
        if non_null_field(&s.body, "verdict") != Some(ev_v) {
            return Err(CommitError::Validation(format!(
                "'{DECISION_RESOLVED_EVENT}' verdict does not match staged verdict for '{nid}'"
            )));
        }
    }
    if let Some(ev_ans) = extract_decision_answer(payload) {
        if extract_decision_answer(&s.body).map(str::trim) != Some(ev_ans.trim()) {
            return Err(CommitError::Validation(format!(
                "'{DECISION_RESOLVED_EVENT}' answer does not match staged answer for '{nid}'"
            )));
        }
    }
    if !is_denied_or_cancelled {
        let ans = extract_decision_answer(payload).ok_or_else(|| {
            CommitError::Validation("decision response requires non-empty 'answer'".into())
        })?;
        validate_decision_answer(ref_inbox, ans).map_err(CommitError::Validation)?;
    }
    Ok(true)
}

async fn validate_inbox_resolution_events(
    ctx: &CommitValidateContext,
    tenancy: Option<&TenancyMode>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
    prev_map: &mut BTreeMap<String, Option<Node>>,
    staged: &BTreeMap<String, StagedInboxNode>,
) -> Result<(), CommitError> {
    let caller = ctx.caller.principal.trim();
    let deny = |m: String| CommitError::PermissionDenied(format!("permission denied: {m}"));
    for op in ops {
        let CommitOp::EmitEvent {
            kind,
            target,
            payload,
            ..
        } = op
        else {
            continue;
        };
        let klc = kind.trim().to_ascii_lowercase();
        if !matches!(
            klc.as_str(),
            INPUT_RESPONDED_EVENT | DECISION_RESOLVED_EVENT | TOOL_ACCESS_RESOLVED_EVENT
        ) {
            continue;
        }
        let target_ids = collect_event_inbox_ids(target, payload);
        if target_ids.is_empty() {
            return Err(CommitError::Validation(format!(
                "'{klc}' event missing target inbox node id"
            )));
        }
        for nid in target_ids {
            if !prev_map.contains_key(&nid) {
                prev_map.insert(nid.clone(), read_state_node(state, &nid).await?);
            }
            let prev_target = prev_map
                .get(&nid)
                .and_then(Option::as_ref)
                .filter(|n| is_inbox_guard_target(n));
            let Some(prev) = prev_target else {
                if !is_human_principal(caller) {
                    return Err(deny(format!(
                        "caller '{caller}' cannot emit '{klc}' for '{nid}'"
                    )));
                }
                let _ = resolve_guarded_human_authority(ctx, tenancy, state).await?;
                if klc == DECISION_RESOLVED_EVENT {
                    if let Some(s) = staged.get(&nid).filter(|s| {
                        !s.deleted
                            && s.exists
                            && has_inbox_tag(&s.tags)
                            && !has_domain_exemption_tag(&s.tags)
                    }) {
                        let staged_inbox = InboxNode::from_body_compat(
                            &s.body,
                            &s.tags,
                            fallback_inbox_kind(&s.tags),
                        )
                        .map_err(CommitError::Validation)?;
                        validate_paired_decision_event(
                            &nid,
                            &staged_inbox,
                            &s.body,
                            payload,
                            staged,
                        )?;
                    }
                }
                continue;
            };
            let prev_inbox = parse_guarded_inbox_node(prev)?;
            if !is_human_principal(caller) {
                let st = payload
                    .get("status")
                    .and_then(Value::as_str)
                    .and_then(|s| InboxItemStatus::parse(s).ok());
                if klc == TOOL_ACCESS_RESOLVED_EVENT
                    && prev_inbox.status.is_pending()
                    && is_requester_owner(caller, &prev.owner)
                    && st.is_some_and(|s| {
                        matches!(s, InboxItemStatus::Cancelled | InboxItemStatus::Expired)
                            && is_clean_terminal_aod_body(payload, s)
                    })
                {
                    continue;
                }
                return Err(deny(format!(
                    "caller '{caller}' cannot emit '{klc}' for inbox item '{nid}'"
                )));
            }
            let auth = resolve_guarded_human_authority(ctx, tenancy, state).await?;
            let ot = payload.get("overridden_target").and_then(Value::as_str);
            if klc == TOOL_ACCESS_RESOLVED_EVENT {
                check_tool_access_approver_state(prev, caller, auth, ops, state).await?;
            } else {
                check_inbox_target_state(prev, caller, auth, ot, state).await?;
                if klc == DECISION_RESOLVED_EVENT && is_tool_access_decision(&prev_inbox) {
                    check_tool_access_approver_state(prev, caller, auth, ops, state).await?;
                }
            }
            if !prev_inbox.status.is_pending() {
                return Err(CommitError::Validation(format!(
                    "inbox item '{nid}' is already {}",
                    prev_inbox.status.as_str()
                )));
            }
            if klc == DECISION_RESOLVED_EVENT
                && validate_paired_decision_event(&nid, &prev_inbox, &prev.body, payload, staged)?
            {
                continue;
            }
            if is_cancelled_payload(payload) {
                continue;
            }
            if klc == INPUT_RESPONDED_EVENT {
                let raw = non_null_field(payload, "response").unwrap_or(payload);
                validate_inbox_input_response_state(raw, &prev.body, caller, auth, state).await?;
            } else if klc == DECISION_RESOLVED_EVENT {
                let ans = extract_decision_answer(payload).ok_or_else(|| {
                    CommitError::Validation("decision response requires non-empty 'answer'".into())
                })?;
                validate_decision_answer(&prev_inbox, ans).map_err(CommitError::Validation)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::commit_checks::{
        compute_inbox_approval_eligibility, resolve_human_approver_role_in_store,
    };
    use super::super::members::ensure_store_members_table;
    use super::*;
    use impromptu_core::state::{
        CommitResult, StoreRead, StoreReadResult, TableSchema, TableSpec, STORE_PRINCIPAL,
    };
    use impromptu_store::{in_memory_store, StoreBackend, StoreSubscription};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    struct NodeMapBackend {
        inner: Arc<dyn StoreBackend>,
        nodes: Mutex<BTreeMap<String, Node>>,
    }

    impl StoreBackend for NodeMapBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = q {
                if let Some(n) = self.nodes.lock().unwrap().get(id).cloned() {
                    return Ok(StoreReadResult::Node(Some(n)));
                }
            }
            self.inner.read(q)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    #[test]
    fn approver_role_and_eligibility_reject_guest_default_owner_corrupt_and_cap_single_user() {
        let base = in_memory_store();
        let probe = Arc::new(NodeMapBackend {
            inner: Arc::clone(base.backend()),
            nodes: Mutex::new(BTreeMap::new()),
        });
        let store =
            impromptu_store::Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);
        ensure_store_members_table(&store).unwrap();
        let put_raw = |p: &str, role: &str, status: &str| {
            let mut m = StoreMember::new(p, StoreMemberRole::Member, StoreMemberStatus::Active, 1);
            m.role = role.into();
            m.status = status.into();
            let op = CommitOp::table_put(STORE_PRINCIPAL, &m, false).unwrap();
            base.backend().commit(&[], &[op]).unwrap();
        };
        put_raw("human:alice", "owner", "active");
        put_raw("human:guest", "guest", "active");
        put_raw("human:owner", "owner", "active");
        put_raw("human:OWNER", "owner", "active");

        assert_eq!(
            resolve_human_approver_role_in_store(&store, "human:guest", None).unwrap(),
            (PolicyRole::Guest, false)
        );
        for who in ["human:owner", "human:OWNER"] {
            assert_eq!(
                resolve_human_approver_role_in_store(&store, who, None).unwrap(),
                (PolicyRole::Guest, false)
            );
        }
        // Lowercase alias + trimmed CI revocation across all 4 tags and deleted.
        for (tags, deleted) in [
            (vec![" STATUS:SUSPENDED ".into()], false),
            (vec![" Role:Revoked ".into()], false),
            (vec![" RBAC:DENIED ".into()], false),
            (vec![" Disabled ".into()], false),
            (vec![], true),
        ] {
            probe.nodes.lock().unwrap().insert(
                "human:alice".into(),
                Node {
                    id: "human:alice".into(),
                    tags: tags.clone(),
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                    version: 1,
                    updated_at: 1,
                    deleted,
                },
            );
            assert_eq!(
                resolve_human_approver_role_in_store(&store, "human:Alice", None).unwrap(),
                (PolicyRole::Guest, false),
                "tags={tags:?} deleted={deleted}"
            );
        }
        probe.nodes.lock().unwrap().clear();

        let node = Node {
            id: "inbox:u1".into(),
            tags: vec!["inbox".into()],
            owner: "agent:team".into(),
            body: json!({ "principal": "agent:team" }),
            version: 1,
            updated_at: 1,
            deleted: false,
        };
        let (pol, _) = ApprovalPolicy::from_node_body(
            &json!({ "approval_policy": { "rule": "everyone", "min_approver_role": "guest" } }),
            PolicyRole::Admin,
        )
        .unwrap();
        let (eff, _, is_mu) = compute_inbox_approval_eligibility(&store, &node, &pol, None).unwrap();
        assert!(is_mu);
        assert_eq!(eff, vec!["human:alice".to_string()]);

        // Corrupt role/status on human:owner / human:OWNER returns Err (even when suspended).
        for (who, role, status) in [
            ("human:owner", "bogus", "active"),
            ("human:owner", "owner", "zombie"),
            ("human:OWNER", "bogus", "suspended"),
        ] {
            put_raw("human:owner", "owner", "active");
            put_raw("human:OWNER", "owner", "active");
            put_raw(who, role, status);
            assert!(
                resolve_human_approver_role_in_store(&store, who, None).is_err(),
                "{who} {role}/{status}"
            );
            assert!(
                compute_inbox_approval_eligibility(&store, &node, &pol, None).is_err(),
                "eligibility {who} {role}/{status}"
            );
        }

        // Static MultiUser and store:meta-only MultiUser + SingleUser cap.
        let meta = in_memory_store();
        let st_mu = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:owner".into(), "human:OWNER".into()]),
            members: BTreeMap::from([("human:guest".into(), PrincipalRole::Guest)]),
        };
        assert_eq!(
            resolve_human_approver_role_in_store(&meta, "human:owner", Some(&st_mu)).unwrap(),
            (PolicyRole::Guest, false)
        );
        assert_eq!(
            resolve_human_approver_role_in_store(&meta, "human:OWNER", Some(&st_mu)).unwrap(),
            (PolicyRole::Guest, false)
        );
        let su_alice = TenancyMode::single_user("human:alice");
        let su_owner = TenancyMode::single_user("human:owner");
        assert_eq!(
            resolve_human_approver_role_in_store(&meta, "human:alice", Some(&su_alice)).unwrap(),
            (PolicyRole::Owner, true)
        );
        meta.backend()
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("store:meta".into()),
                        tags: vec!["kind:policy".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({ "profile": "shared" }),
                    },
                    CommitOp::PutNode {
                        id: Some("human:owner".into()),
                        tags: vec!["role:owner".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:OWNER".into()),
                        tags: vec!["role:owner".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                ],
            )
            .unwrap();
        assert_eq!(
            resolve_human_approver_role_in_store(&meta, "human:owner", None).unwrap(),
            (PolicyRole::Guest, false)
        );
        assert_eq!(
            resolve_human_approver_role_in_store(&meta, "human:OWNER", None).unwrap(),
            (PolicyRole::Guest, false)
        );
        assert_eq!(
            resolve_human_approver_role_in_store(&meta, "human:alice", Some(&su_alice)).unwrap(),
            (PolicyRole::Member, true)
        );
        assert_eq!(
            resolve_human_approver_role_in_store(&meta, "human:owner", Some(&su_owner)).unwrap(),
            (PolicyRole::Guest, false)
        );
    }

    #[test]
    fn collect_verified_inbox_votes_rejects_extra_and_unnormalized_verdict_tags() {
        use super::super::commit_checks::{collect_verified_inbox_votes, InboxVoteCheckCtx};

        let base = in_memory_store();
        let probe = Arc::new(NodeMapBackend {
            inner: Arc::clone(base.backend()),
            nodes: Mutex::new(BTreeMap::new()),
        });
        let store =
            impromptu_store::Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);
        let inbox_id = "inbox:vote-tags";
        let voter = "human:alice";
        let vote_id = approval_vote_node_id(inbox_id, voter);
        let op_name = "decision.resolve";
        let params_sha = "a".repeat(64);
        let vote_body = serde_json::to_value(ApprovalVoteBody {
            approval_id: inbox_id.into(),
            voter: voter.into(),
            verdict: ApprovalVerdict::Approve,
            op: op_name.into(),
            params_sha256: params_sha.clone(),
            voted_at_ms: 1_000,
        })
        .unwrap();
        base.backend()
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(inbox_id.into()),
                        tags: vec!["inbox".into(), "status:pending".into()],
                        owner: "agent:team".into(),
                        body: json!({
                            "inbox_kind": "decision_request",
                            "status": "pending",
                            "approval_policy": {
                                "rule": "first",
                                "candidate_approvers": [voter],
                            },
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some(vote_id.clone()),
                        tags: vec!["approval_vote".into(), "verdict:approve".into()],
                        owner: voter.into(),
                        body: vote_body.clone(),
                    },
                    CommitOp::PutEdge {
                        src: voter.into(),
                        dst: Handle::Node(inbox_id.into()),
                        kind: Some(ApprovalVerdict::Approve.edge_kind().into()),
                        actor: voter.into(),
                    },
                ],
            )
            .unwrap();
        let (policy, _) = ApprovalPolicy::from_node_body(
            &json!({
                "approval_policy": {
                    "rule": "first",
                    "candidate_approvers": [voter],
                }
            }),
            PolicyRole::Owner,
        )
        .unwrap();
        let eligible = vec![voter.to_string()];
        let run = || {
            collect_verified_inbox_votes(InboxVoteCheckCtx {
                store: &store,
                inbox_id,
                expected_op: op_name,
                expected_params_sha: &params_sha,
                policy: &policy,
                effective_eligible: &eligible,
                proposed_ctrl: None,
                is_mu: false,
                tenancy: None,
            })
        };

        assert_eq!(run().unwrap(), (vec![voter.to_string()], Vec::new()));

        let override_tags = |tags: Vec<&str>| {
            probe.nodes.lock().unwrap().insert(
                vote_id.clone(),
                Node {
                    id: vote_id.clone(),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    owner: voter.into(),
                    body: vote_body.clone(),
                    version: 1,
                    updated_at: 1,
                    deleted: false,
                },
            );
        };

        for bad_tags in [
            vec!["approval_vote", "verdict:approve", "verdict:extra"],
            vec!["APPROVAL_VOTE", "verdict:approve", " VERDICT:REJECT "],
            vec!["approval_vote", "verdict:approve", " VERDICT:EXTRA "],
            vec![" APPROVAL_VOTE ", "verdict:extra"],
            vec!["APPROVAL_VOTE"],
        ] {
            override_tags(bad_tags.clone());
            let err = run().expect_err(&format!("tags {bad_tags:?} must be rejected"));
            assert!(
                err.contains("verdict:*"),
                "unexpected error for {bad_tags:?}: {err}"
            );
        }

        // Single unnormalized matching approval_vote + verdict:approve tag is accepted.
        override_tags(vec![" APPROVAL_VOTE ", " VERDICT:APPROVE "]);
        assert_eq!(run().unwrap(), (vec![voter.to_string()], Vec::new()));
    }

    #[test]
    fn tool_access_blocked_decision_request_enforces_approver_and_immutability() {
        use crate::decision::{decide_decision_node, DecisionChoice, DecisionMutationOpts};
        use crate::inbox::{
            register_inbox_graph_schemas, InboxResponderScope, InboxResponseValidator,
        };
        use impromptu_core::state::{Caller, Precondition, StoreBackendExt};

        let tenancy = TenancyMode::multi_user(
            ["human:alice"],
            BTreeMap::from([
                ("human:bob".into(), PrincipalRole::Admin),
                ("human:carol".into(), PrincipalRole::Member),
            ]),
        );
        let store = in_memory_store();
        store
            .register_graph_schemas(register_inbox_graph_schemas)
            .unwrap();
        store
            .register_commit_validator(Arc::new(InboxResponseValidator::new(Some(tenancy.clone()))))
            .unwrap();
        let backend = store.as_hooked_backend();
        let agent = Caller::agent("agents").unwrap();
        let opts = DecisionMutationOpts {
            scope: InboxResponderScope {
                tenancy: Some(&tenancy),
                ..Default::default()
            },
            ..Default::default()
        };
        let carol = Caller::human("carol").unwrap();
        let bob = Caller::human("bob").unwrap();

        // Cover both `inbox-*` and non-`inbox*` IDs so `PatchNode` on `blocked_kind` alone cannot
        // bypass `touches_inbox_body`.
        assert!(!looks_inbox_id("dec-perm-1"));
        for nid in ["inbox-asess-1-perm-1", "dec-perm-1"] {
            backend
                .commit_as(
                    &agent,
                    &[Precondition::NodeVersion {
                        id: nid.into(),
                        expected: 0,
                    }],
                    &[CommitOp::PutNode {
                        id: Some(nid.into()),
                        owner: agent.principal.clone(),
                        tags: vec![
                            "inbox".into(),
                            "decision:v1".into(),
                            "status:pending".into(),
                            "attention:decision".into(),
                        ],
                        body: json!({
                            "inbox_kind": "decision_request",
                            "blocked_kind": "tool_access_request",
                            "status": "pending",
                            "attention_reason": "decision",
                            "decision_kind": "approval",
                            "decision_status": "open",
                            "principal": "agent:agents",
                            "requested_by": "agent:agents",
                            "decision_packet": {
                                "headline": "Run shell command?",
                                "context": "Agent requested permission to run 'ls'.",
                                "options": [
                                    { "id": "allow_once", "label": "Allow once", "door": "one_way" },
                                    { "id": "deny", "label": "Deny", "door": "two_way" }
                                ]
                            }
                        }),
                    }],
                )
                .expect("open permission-backed decision:v1");

            // Member cannot approve a team permission-backed decision_request.
            let member_err = decide_decision_node(
                backend.as_ref(),
                &carol,
                nid,
                DecisionChoice::Option {
                    option_id: "allow_once".into(),
                    note: None,
                },
                opts,
            )
            .expect_err("member must not approve tool_access_request-backed decision");
            assert!(
                member_err.contains("Owner or Admin"),
                "unexpected error for {nid}: {member_err}"
            );

            // Neither requester agent, Member, nor Admin may downgrade or clear `blocked_kind`.
            for caller in [&agent, &carol, &bob] {
                for next_bk in [json!("decision_request"), json!(null), json!("   ")] {
                    let patch_err = backend
                        .commit_as(
                            caller,
                            &[Precondition::NodeVersion {
                                id: nid.into(),
                                expected: 1,
                            }],
                            &[CommitOp::PatchNode {
                                id: nid.into(),
                                actor: caller.principal.clone(),
                                patch: json!({ "blocked_kind": next_bk }),
                            }],
                        )
                        .expect_err("blocked_kind downgrade must be rejected");
                    assert!(!patch_err.to_string().is_empty());
                }
            }

            // Member remains blocked after rejected downgrade attempts.
            assert!(decide_decision_node(
                backend.as_ref(),
                &carol,
                nid,
                DecisionChoice::Option {
                    option_id: "allow_once".into(),
                    note: None,
                },
                opts,
            )
            .is_err());

            // Admin may approve cleanly.
            let answered = decide_decision_node(
                backend.as_ref(),
                &bob,
                nid,
                DecisionChoice::Option {
                    option_id: "allow_once".into(),
                    note: None,
                },
                opts,
            )
            .expect("admin may approve tool_access_request-backed decision");
            assert_eq!(answered.body["decision_status"], "answered");
            assert_eq!(answered.body["blocked_kind"], "tool_access_request");
        }
    }
}
