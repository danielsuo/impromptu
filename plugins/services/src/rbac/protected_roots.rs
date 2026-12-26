//! Fail-closed `store.commit.before` RBAC gate for
//! `policy:flywheel.protected_root_approvals` (`kind:policy`).
//!
//! - Direct `human:*` `Owner`: may add/update/remove `imp` and `core` grants and
//!   delete the policy node (still validating schema, `granted_by == caller`,
//!   and a live `human:*`-owned `message` matching the task's
//!   `origin_message_id` on every added/changed entry).
//! - Tenancy-configured human `Admin` and standing explicit `role:lead` agents
//!   (never workers, reviewers, `role:pm`, ephemeral actors, `Member`, `Guest`,
//!   `system`, or `store`): may add/update/remove `roots = ["imp"]` entries
//!   while preserving every existing `core` entry verbatim.

use std::collections::{BTreeMap, BTreeSet};

use impromptu_core::StateFn;
use impromptu_store::{
    apply_json_merge_patch, is_agent_principal, is_human_principal, normalize_tags, validate_id,
    CommitOp, OMITTED_ACTOR,
};
use serde::Deserialize;
use serde_json::Value;

use crate::elevations::{is_non_human_principal, is_reserved_principal_token};

use super::{
    json_node_has_any_tag, json_node_tags, rbac_deny, PrincipalRole, TenancyMode,
    REVOKED_PRINCIPAL_TAGS,
};

/// Canonical Store policy node holding per-task protected-root merge approvals.
pub const PROTECTED_ROOT_APPROVALS_NODE_ID: &str = "policy:flywheel.protected_root_approvals";

const POLICY_KIND_TAG: &str = "kind:policy";
const SCHEMA_VERSION: u32 = 1;
const MAX_GRANTS: usize = 256;
const MAX_REASON_BYTES: usize = 512;
const DISALLOWED_LEAD_ROLE_TAGS: &[&str] = &["role:worker", "role:reviewer"];

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProtectedRoot {
    Core,
    Imp,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalGrant {
    task_id: String,
    origin_message_id: String,
    roots: Vec<ProtectedRoot>,
    granted_by: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    granted_at_ms: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalsDoc {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    grants: Vec<ApprovalGrant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GrantAuthority {
    Owner,
    ImpOnly,
}

struct StagedPolicy {
    owner: String,
    tags: Vec<String>,
    body: Value,
    grants: BTreeMap<String, ApprovalGrant>,
}

pub(super) struct ApprovalCaller<'a> {
    pub(super) tenancy: &'a Option<TenancyMode>,
    pub(super) caller: &'a str,
    pub(super) bare_caller: &'a str,
    pub(super) is_human: bool,
    pub(super) is_owner: bool,
    pub(super) caller_node: Option<&'a Value>,
}

fn mutated_node_id(op: &CommitOp) -> Option<&str> {
    match op {
        CommitOp::PutNode { id, .. } => id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        CommitOp::PatchNode { id, .. }
        | CommitOp::DeleteNode { id, .. }
        | CommitOp::AddTags { id, .. }
        | CommitOp::RemoveTags { id, .. } => {
            let trimmed = id.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }
        _ => None,
    }
}

pub(super) fn targets_approvals_node(op: &CommitOp) -> bool {
    mutated_node_id(op) == Some(PROTECTED_ROOT_APPROVALS_NODE_ID)
}

fn is_live_node(node: &Value) -> bool {
    node.get("deleted").and_then(Value::as_bool) != Some(true)
}

fn is_canonical_human(principal: &str) -> bool {
    principal == principal.trim()
        && is_human_principal(principal)
        && !is_non_human_principal(principal)
}

fn is_canonical_agent(principal: &str) -> bool {
    principal == principal.trim()
        && is_agent_principal(principal)
        && principal
            .strip_prefix("agent:")
            .is_some_and(|bare| !is_reserved_principal_token(bare))
}

fn is_ephemeral_agent_node(node: &Value) -> bool {
    if json_node_has_any_tag(node, &["role:standing"]) {
        return false;
    }
    let has_tag = json_node_tags(node).iter().any(|t| {
        let low = t.trim().to_ascii_lowercase();
        low == "ephemeral" || low.starts_with("ephemeral_for:")
    });
    if has_tag {
        return true;
    }
    let meta = node.get("body").and_then(|b| b.get("meta"));
    meta.and_then(|m| m.get("ephemeral")).and_then(Value::as_bool) == Some(true)
        || meta
            .and_then(|m| m.get("lifecycle"))
            .and_then(Value::as_str)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("ephemeral"))
}

fn resolve_authority(who: &ApprovalCaller<'_>) -> Result<GrantAuthority, String> {
    let caller = who.caller;
    let active_node = who.caller_node.filter(|n| is_live_node(n));
    if active_node.is_some_and(|n| json_node_has_any_tag(n, REVOKED_PRINCIPAL_TAGS)) {
        return Err(rbac_deny(&format!("caller '{caller}' is suspended or revoked")));
    }
    if who.is_human && is_canonical_human(caller) {
        if who.is_owner {
            return Ok(GrantAuthority::Owner);
        }
        // Admin authority comes strictly from configured tenancy, never from a
        // self-mutable `role:admin` tag on a `human:*` node.
        let is_tenancy_admin = who.tenancy.as_ref().is_some_and(|t| {
            let role = t.role_for(caller).max(t.role_for(who.bare_caller));
            matches!(role, PrincipalRole::Admin | PrincipalRole::Owner)
        });
        if is_tenancy_admin {
            return Ok(GrantAuthority::ImpOnly);
        }
    } else if is_canonical_agent(caller) {
        if let Some(node) = active_node {
            if json_node_has_any_tag(node, &["role:lead"])
                && !json_node_has_any_tag(node, DISALLOWED_LEAD_ROLE_TAGS)
            {
                if is_ephemeral_agent_node(node) {
                    return Err(rbac_deny(&format!(
                        "ephemeral caller '{caller}' cannot modify '{PROTECTED_ROOT_APPROVALS_NODE_ID}'; commit from a standing role:lead, Admin, or Owner"
                    )));
                }
                return Ok(GrantAuthority::ImpOnly);
            }
        }
    }
    Err(rbac_deny(&format!(
        "caller '{caller}' cannot modify '{PROTECTED_ROOT_APPROVALS_NODE_ID}' (requires Owner, tenancy Admin, or standing role:lead)"
    )))
}

fn validate_exact_id(field: &str, raw: &str) -> Result<(), String> {
    if raw != raw.trim() {
        return Err(format!("{field} '{raw}' must not have leading or trailing whitespace"));
    }
    validate_id(field, raw)?;
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '*' | '?' | '[' | ']'))
    {
        return Err(format!(
            "{field} '{raw}' must not contain wildcards or control characters"
        ));
    }
    Ok(())
}

fn parse_approvals(body: &Value) -> Result<BTreeMap<String, ApprovalGrant>, String> {
    let doc: ApprovalsDoc = serde_json::from_value(body.clone()).map_err(|e| {
        format!("invalid '{PROTECTED_ROOT_APPROVALS_NODE_ID}' body: {e}")
    })?;
    if doc.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "unsupported '{PROTECTED_ROOT_APPROVALS_NODE_ID}' schema_version {} (expected {SCHEMA_VERSION})",
            doc.schema_version
        ));
    }
    if doc.grants.len() > MAX_GRANTS {
        return Err(format!(
            "'{PROTECTED_ROOT_APPROVALS_NODE_ID}' exceeds maximum of {MAX_GRANTS} grants"
        ));
    }
    let mut by_task = BTreeMap::new();
    for grant in doc.grants {
        validate_exact_id("task_id", &grant.task_id)?;
        validate_exact_id("origin_message_id", &grant.origin_message_id)?;
        if grant.roots.is_empty() {
            return Err(format!(
                "grant for '{}' must specify at least one protected root",
                grant.task_id
            ));
        }
        let mut seen_roots = BTreeSet::new();
        for root in &grant.roots {
            if !seen_roots.insert(*root) {
                return Err(format!(
                    "grant for '{}' contains duplicate root {root:?}",
                    grant.task_id
                ));
            }
        }
        let gb = grant.granted_by.as_str();
        validate_exact_id("granted_by", gb)?;
        let valid_gb = if seen_roots.contains(&ProtectedRoot::Core) {
            is_canonical_human(gb)
        } else {
            is_canonical_human(gb) || is_canonical_agent(gb)
        };
        if !valid_gb {
            return Err(format!(
                "grant for '{}' has invalid granted_by '{gb}' for roots {:?}",
                grant.task_id, grant.roots
            ));
        }
        if grant.reason.as_ref().is_some_and(|r| r.len() > MAX_REASON_BYTES) {
            return Err(format!(
                "grant for '{}' reason exceeds {MAX_REASON_BYTES} bytes",
                grant.task_id
            ));
        }
        if grant.granted_at_ms.is_some_and(|ts| ts < 0) {
            return Err(format!(
                "grant for '{}' granted_at_ms must be non-negative",
                grant.task_id
            ));
        }
        let task_id = grant.task_id.clone();
        if by_task.insert(task_id.clone(), grant).is_some() {
            return Err(format!(
                "duplicate task_id '{task_id}' in '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
            ));
        }
    }
    Ok(by_task)
}

fn require_exact_policy_tags(tags: &[String]) -> Result<(), String> {
    if tags.len() == 1 && tags[0] == POLICY_KIND_TAG {
        return Ok(());
    }
    Err(rbac_deny(&format!(
        "'{PROTECTED_ROOT_APPROVALS_NODE_ID}' tags must be strictly [\"{POLICY_KIND_TAG}\"]"
    )))
}

async fn fetch_live_node_strict(sf: &StateFn, id: &str) -> Result<Option<Value>, String> {
    sf(format!("node:{id}"))
        .await
        .map(|opt| opt.filter(is_live_node))
        .map_err(|e| {
            rbac_deny(&format!(
                "failed to read 'node:{id}' while validating '{PROTECTED_ROOT_APPROVALS_NODE_ID}': {e}"
            ))
        })
}

async fn validate_transition(
    authority: GrantAuthority,
    caller: &str,
    prev: &BTreeMap<String, ApprovalGrant>,
    next: &BTreeMap<String, ApprovalGrant>,
    mutated_other_ids: &BTreeSet<&str>,
    sf: &StateFn,
) -> Result<(), String> {
    if authority == GrantAuthority::ImpOnly {
        for (tid, old_grant) in prev {
            if old_grant.roots.contains(&ProtectedRoot::Core)
                && next.get(tid) != Some(old_grant)
            {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot modify or remove 'core' grant for '{tid}' (direct human Owner only)"
                )));
            }
        }
    }

    for (tid, grant) in next {
        if prev.get(tid) == Some(grant) {
            continue;
        }
        if grant.roots.contains(&ProtectedRoot::Core) && authority != GrantAuthority::Owner {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot grant 'core' for '{tid}' (direct human Owner only)"
            )));
        }
        if grant.granted_by != caller {
            return Err(rbac_deny(&format!(
                "caller '{caller}' must set granted_by to itself on grant for '{tid}' (got '{}')",
                grant.granted_by
            )));
        }
        let origin_id = grant.origin_message_id.as_str();
        if mutated_other_ids.contains(tid.as_str()) || mutated_other_ids.contains(origin_id) {
            return Err(rbac_deny(&format!(
                "cannot mutate task '{tid}' or origin message '{origin_id}' in the same commit as '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
            )));
        }
        let task_node = fetch_live_node_strict(sf, tid).await?.ok_or_else(|| {
            rbac_deny(&format!("grant target task '{tid}' does not exist"))
        })?;
        if !json_node_has_any_tag(&task_node, &["task"]) {
            return Err(rbac_deny(&format!("grant target '{tid}' is not a task node")));
        }
        let task_origin = task_node
            .get("body")
            .and_then(|b| b.get("origin_message_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if task_origin != Some(origin_id) {
            return Err(rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' does not match task '{tid}' origin_message_id"
            )));
        }
        let msg_node = fetch_live_node_strict(sf, origin_id).await?.ok_or_else(|| {
            rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' for '{tid}' does not exist"
            ))
        })?;
        if !json_node_has_any_tag(&msg_node, &["message"]) {
            return Err(rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' for '{tid}' is not a message node"
            )));
        }
        let msg_owner = msg_node
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !is_canonical_human(msg_owner) {
            return Err(rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' for '{tid}' must be owned by a human:* principal (got '{msg_owner}')"
            )));
        }
    }
    Ok(())
}

pub(super) async fn validate_batch(
    who: ApprovalCaller<'_>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), String> {
    if !ops.iter().any(targets_approvals_node) {
        return Ok(());
    }
    let authority = resolve_authority(&who)?;
    let Some(sf) = state.as_ref() else {
        return Err(rbac_deny(&format!(
            "cannot validate '{PROTECTED_ROOT_APPROVALS_NODE_ID}' without Store state reader"
        )));
    };
    // `validate_commit_at` swallows `StateFn` errors into `caller_node = None`;
    // re-check strictly so a transient read error cannot mask a revoked human.
    if who.caller_node.is_none() {
        if let Some(node) = fetch_live_node_strict(sf, who.caller).await? {
            if json_node_has_any_tag(&node, REVOKED_PRINCIPAL_TAGS) {
                return Err(rbac_deny(&format!(
                    "caller '{}' is suspended or revoked",
                    who.caller
                )));
            }
            if authority == GrantAuthority::Owner
                && !super::eval_human_owner(who.tenancy, who.caller, Some(&node))
            {
                return Err(rbac_deny(&format!(
                    "caller '{}' is not an Owner for '{PROTECTED_ROOT_APPROVALS_NODE_ID}'",
                    who.caller
                )));
            }
        }
    }

    let mutated_other_ids: BTreeSet<&str> = ops
        .iter()
        .filter_map(mutated_node_id)
        .filter(|id| *id != PROTECTED_ROOT_APPROVALS_NODE_ID)
        .collect();
    if authority == GrantAuthority::ImpOnly && mutated_other_ids.contains(who.caller) {
        return Err(rbac_deny(&format!(
            "caller '{}' cannot mutate its own actor node in the same commit as '{PROTECTED_ROOT_APPROVALS_NODE_ID}'",
            who.caller
        )));
    }

    let mut staged = match fetch_live_node_strict(sf, PROTECTED_ROOT_APPROVALS_NODE_ID).await? {
        None => None,
        Some(node) => {
            let owner = node
                .get("owner")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let tags = match normalize_tags(json_node_tags(&node)) {
                Ok(norm) => norm,
                Err(e) if authority == GrantAuthority::ImpOnly => return Err(rbac_deny(&e)),
                Err(_) => Vec::new(),
            };
            let body = node.get("body").cloned().unwrap_or(Value::Null);
            let grants = match parse_approvals(&body) {
                Ok(parsed) => {
                    if authority == GrantAuthority::ImpOnly {
                        require_exact_policy_tags(&tags)?;
                    }
                    parsed
                }
                Err(err) if authority == GrantAuthority::ImpOnly => {
                    return Err(rbac_deny(&format!(
                        "existing '{PROTECTED_ROOT_APPROVALS_NODE_ID}' is malformed (Owner must repair): {err}"
                    )));
                }
                Err(_) => BTreeMap::new(),
            };
            Some(StagedPolicy { owner, tags, body, grants })
        }
    };

    let empty = BTreeMap::new();
    for op in ops.iter().filter(|op| targets_approvals_node(op)) {
        match op {
            CommitOp::PutNode { tags, owner, body, .. } => {
                let norm_tags = normalize_tags(tags).map_err(|e| rbac_deny(&e))?;
                let eff_tags = match (&staged, norm_tags.is_empty()) {
                    (Some(cur), true) => cur.tags.clone(),
                    _ => norm_tags,
                };
                require_exact_policy_tags(&eff_tags)?;
                let raw_owner = owner.trim();
                let eff_owner = match &staged {
                    None => {
                        if raw_owner != OMITTED_ACTOR && raw_owner != who.caller {
                            return Err(rbac_deny(&format!(
                                "caller '{}' cannot create '{PROTECTED_ROOT_APPROVALS_NODE_ID}' owned by '{raw_owner}'",
                                who.caller
                            )));
                        }
                        who.caller.to_string()
                    }
                    Some(cur) => {
                        let allowed = raw_owner == OMITTED_ACTOR
                            || raw_owner == cur.owner
                            || (authority == GrantAuthority::Owner && raw_owner == who.caller);
                        if !allowed {
                            return Err(rbac_deny(&format!(
                                "caller '{}' cannot change owner of '{PROTECTED_ROOT_APPROVALS_NODE_ID}' to '{raw_owner}'",
                                who.caller
                            )));
                        }
                        cur.owner.clone()
                    }
                };
                let next_grants = parse_approvals(body).map_err(|e| rbac_deny(&e))?;
                let prev = staged.as_ref().map_or(&empty, |s| &s.grants);
                validate_transition(
                    authority,
                    who.caller,
                    prev,
                    &next_grants,
                    &mutated_other_ids,
                    sf,
                )
                .await?;
                staged = Some(StagedPolicy {
                    owner: eff_owner,
                    tags: eff_tags,
                    body: body.clone(),
                    grants: next_grants,
                });
            }
            CommitOp::PatchNode { patch, .. } => {
                let Some(cur) = staged.as_ref() else {
                    return Err(rbac_deny(&format!(
                        "cannot create '{PROTECTED_ROOT_APPROVALS_NODE_ID}' via PatchNode; use PutNode with tags [\"{POLICY_KIND_TAG}\"]"
                    )));
                };
                require_exact_policy_tags(&cur.tags)?;
                if !cur.body.is_object() {
                    return Err(rbac_deny(&format!(
                        "cannot patch non-object '{PROTECTED_ROOT_APPROVALS_NODE_ID}' body"
                    )));
                }
                let mut merged = cur.body.clone();
                apply_json_merge_patch(&mut merged, patch).map_err(|e| rbac_deny(&e))?;
                let next_grants = parse_approvals(&merged).map_err(|e| rbac_deny(&e))?;
                validate_transition(
                    authority,
                    who.caller,
                    &cur.grants,
                    &next_grants,
                    &mutated_other_ids,
                    sf,
                )
                .await?;
                staged = Some(StagedPolicy {
                    owner: cur.owner.clone(),
                    tags: cur.tags.clone(),
                    body: merged,
                    grants: next_grants,
                });
            }
            CommitOp::DeleteNode { .. } => {
                if authority != GrantAuthority::Owner {
                    return Err(rbac_deny(&format!(
                        "caller '{}' cannot delete '{PROTECTED_ROOT_APPROVALS_NODE_ID}' (direct human Owner only)",
                        who.caller
                    )));
                }
                staged = None;
            }
            CommitOp::AddTags { .. } | CommitOp::RemoveTags { .. } => {
                return Err(rbac_deny(&format!(
                    "tags on '{PROTECTED_ROOT_APPROVALS_NODE_ID}' are fixed to [\"{POLICY_KIND_TAG}\"]"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}
