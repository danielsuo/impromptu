//! Fail-closed `store.commit.before` RBAC gate for
//! `policy:flywheel.protected_root_approvals` (`kind:policy`).
//!
//! - Direct `human:*` `Owner` (non-`request` provenance, matching
//!   `initiating_principal`): may add/update/remove `imp` and `core` grants and
//!   delete the policy node (still validating schema, `granted_by == caller`,
//!   and a live `human:*`-owned `message` matching the task's
//!   `origin_message_id` with an authorized, non-deleted, non-revoked owner on
//!   every added/changed entry).
//! - Direct tenancy-configured human `Admin` (matching `initiating_principal`)
//!   and standing explicit `role:lead` agents (unowned team agents only on
//!   multi-user stores; never workers, reviewers, `role:pm`, ephemeral actors,
//!   `Member`, `Guest`, `system`, or `store`): may add/update/remove
//!   `roots = ["imp"]` entries while preserving every existing `core` entry
//!   verbatim.

use std::collections::{BTreeMap, BTreeSet};

use impromptu_core::state::{
    apply_json_merge_patch, effective_controller_state, is_agent_principal, is_human_principal,
    is_multi_user_backend, normalize_tags, validate_id, CommitOp, Node, Precondition, SqlVal,
    StoreBackend, StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR,
};
use impromptu_core::StateFn;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::elevations::{
    is_non_human_principal, is_reserved_principal_token, tenancy_has_human_admin,
    tenancy_has_human_owner, tenancy_has_human_owner_or_admin,
};

use super::commit_checks::fetch_table_row_by_pk;
use super::members::{
    is_queryable_unprefixed_agent, resolve_store_tenancy, validate_member_principal, StoreMember,
    StoreMemberRole, StoreMemberStatus, STORE_MEMBERS_TABLE,
};
use super::{
    json_node_has_any_tag, json_node_tags, rbac_deny, TenancyMode, REVOKED_PRINCIPAL_TAGS,
};

/// Canonical Store policy node holding per-task protected-root merge approvals.
pub const PROTECTED_ROOT_APPROVALS_NODE_ID: &str = "policy:flywheel.protected_root_approvals";

const POLICY_KIND_TAG: &str = "kind:policy";
/// Provenance tag stamped on artifacts captured from an external Store
/// (mirrored with `packages/swarm` to keep plugin crates decoupled).
const TAG_ORIGIN_EXTERNAL_STORE: &str = "origin:external_store";
const SCHEMA_VERSION: u32 = 1;
const MAX_GRANTS: usize = 256;
const MAX_REASON_BYTES: usize = 512;
const DISALLOWED_LEAD_ROLE_TAGS: &[&str] = &["role:worker", "role:reviewer"];

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// Protected repository root governed by [`PROTECTED_ROOT_APPROVALS_NODE_ID`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ProtectedRoot {
    Core,
    Imp,
}

impl ProtectedRoot {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Imp => "imp",
        }
    }
}

/// Typed protected-root grant request attached to a `one_way` decision option
/// (`body.metadata.policy_grant`) for the two-step RBAC-preserving approval flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyGrantSpec {
    pub task_id: String,
    pub origin_message_id: String,
    pub roots: Vec<ProtectedRoot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional `options[].id` pinning which `one_way` option authorizes this grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
    /// Optional bare external wait target (e.g. `"external:core-root-grant"`) cleared in step 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_target: Option<String>,
}

impl PolicyGrantSpec {
    /// Validates IDs, non-empty unique `roots`, bounded `reason`, and optional `wait_target`.
    pub fn validate(&self) -> Result<(), String> {
        validate_exact_id("task_id", &self.task_id)?;
        validate_exact_id("origin_message_id", &self.origin_message_id)?;
        if self.roots.is_empty() {
            return Err(format!(
                "policy_grant for '{}' must specify at least one protected root",
                self.task_id
            ));
        }
        let mut seen = BTreeSet::new();
        for root in &self.roots {
            if !seen.insert(*root) {
                return Err(format!(
                    "policy_grant for '{}' contains duplicate root '{}'",
                    self.task_id,
                    root.as_str()
                ));
            }
        }
        if self.reason.as_ref().is_some_and(|r| r.len() > MAX_REASON_BYTES) {
            return Err(format!(
                "policy_grant for '{}' reason exceeds {MAX_REASON_BYTES} bytes",
                self.task_id
            ));
        }
        if let Some(ref oid) = self.option_id {
            if oid.trim().is_empty() {
                return Err("policy_grant option_id must not be empty".into());
            }
        }
        if let Some(ref wt) = self.wait_target {
            let trimmed = wt.trim().to_ascii_lowercase();
            let Some(label) = trimmed.strip_prefix("external:") else {
                return Err(format!(
                    "policy_grant wait_target '{wt}' must start with 'external:'"
                ));
            };
            if label.is_empty() || label.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(format!(
                    "policy_grant wait_target '{wt}' must carry a non-empty single-token label"
                ));
            }
            if !is_protected_root_grant_label(label, &self.roots) {
                return Err(format!(
                    "policy_grant wait_target '{wt}' must match the protected-root grant label grammar for the granted roots"
                ));
            }
        }
        Ok(())
    }

    pub fn has_core(&self) -> bool {
        self.roots.contains(&ProtectedRoot::Core)
    }
}

fn is_protected_root_grant_label(label: &str, roots: &[ProtectedRoot]) -> bool {
    if roots.is_empty() {
        return false;
    }
    if matches!(label, "protected-root-grant" | "protected-root-approval") {
        return true;
    }
    roots.iter().any(|root| {
        let r = root.as_str();
        label == format!("{r}-root-grant")
            || label == format!("protected-root-grant:{r}")
            || label == format!("protected-root-approval:{r}")
    })
}

/// Returns `true` when a bare wait target (`external:<label>`) matches the protected-root grant
/// grammar for `roots` (optionally narrowed by `explicit_wait_target`), never matching unrelated
/// external waits.
pub fn is_matching_protected_root_wait_target(
    target: &str,
    roots: &[ProtectedRoot],
    explicit_wait_target: Option<&str>,
) -> bool {
    let low = target.trim().to_ascii_lowercase();
    let Some(label) = low.strip_prefix("external:") else {
        return false;
    };
    if label.is_empty() || !is_protected_root_grant_label(label, roots) {
        return false;
    }
    if let Some(exp) = explicit_wait_target.map(str::trim).filter(|s| !s.is_empty()) {
        return low == exp.to_ascii_lowercase();
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalGrant {
    task_id: String,
    origin_message_id: String,
    roots: Vec<ProtectedRoot>,
    granted_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    granted_at_ms: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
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
    pub(super) is_multi_user: bool,
    pub(super) has_members: bool,
    pub(super) caller: &'a str,
    pub(super) is_human: bool,
    pub(super) is_owner: bool,
    pub(super) is_human_admin: bool,
    pub(super) caller_node: Option<&'a Value>,
}

impl ApprovalCaller<'_> {
    fn is_effective_multi_user(&self) -> bool {
        self.is_multi_user
            || self.has_members
            || matches!(self.tenancy, Some(TenancyMode::MultiUser { .. }))
    }
}

struct TransitionCtx<'a> {
    who: &'a ApprovalCaller<'a>,
    authority: GrantAuthority,
    mutated_other_ids: &'a BTreeSet<&'a str>,
    mutated_member_pks: &'a BTreeSet<&'a str>,
    state: &'a Option<StateFn>,
    sf: &'a StateFn,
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

fn mutated_store_member_pk(op: &CommitOp) -> Option<&str> {
    match op {
        CommitOp::TablePut { table, pk: SqlVal::Text(s), .. }
        | CommitOp::TablePatch { table, pk: SqlVal::Text(s), .. }
        | CommitOp::TableDelete { table, pk: SqlVal::Text(s), .. }
            if table.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE) =>
        {
            let trimmed = s.trim();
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

fn has_external_store_origin(node: &Value) -> bool {
    node.get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|v| {
                v.as_str()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case(TAG_ORIGIN_EXTERNAL_STORE))
            })
        })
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

fn deny_non_team_agent(caller: &str) -> String {
    rbac_deny(&format!(
        "caller '{caller}' cannot modify '{PROTECTED_ROOT_APPROVALS_NODE_ID}' on multi-user store (requires Owner, tenancy Admin, or unowned standing role:lead)"
    ))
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
        // Admin authority comes strictly from configured tenancy with a matching
        // initiator, never from a self-mutable `role:admin` tag or a
        // Request-downgraded Owner.
        if who.is_human_admin {
            return Ok(GrantAuthority::ImpOnly);
        }
    } else if is_canonical_agent(caller) {
        if who.is_effective_multi_user() && !is_queryable_unprefixed_agent(caller) {
            return Err(deny_non_team_agent(caller));
        }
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

async fn fetch_node_strict(sf: &StateFn, id: &str) -> Result<Option<Value>, String> {
    sf(format!("node:{id}")).await.map_err(|e| {
        rbac_deny(&format!(
            "failed to read 'node:{id}' while validating '{PROTECTED_ROOT_APPROVALS_NODE_ID}': {e}"
        ))
    })
}

async fn fetch_live_node_strict(sf: &StateFn, id: &str) -> Result<Option<Value>, String> {
    fetch_node_strict(sf, id)
        .await
        .map(|opt| opt.filter(is_live_node))
}

async fn validate_origin_owner(
    ctx: &TransitionCtx<'_>,
    tid: &str,
    origin_id: &str,
    msg_owner: &str,
    has_core: bool,
) -> Result<(), String> {
    if !is_canonical_human(msg_owner) {
        return Err(rbac_deny(&format!(
            "grant origin_message_id '{origin_id}' for '{tid}' must be owned by a human:* principal (got '{msg_owner}')"
        )));
    }
    let multi_user = ctx.who.is_effective_multi_user();
    if multi_user && msg_owner.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Err(rbac_deny(&format!(
            "grant origin_message_id '{origin_id}' for '{tid}' cannot be owned by '{msg_owner}' on multi-user store"
        )));
    }
    if ctx.mutated_other_ids.contains(msg_owner) {
        return Err(rbac_deny(&format!(
            "cannot mutate origin message owner node '{msg_owner}' in the same commit as '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
        )));
    }
    if ctx
        .mutated_member_pks
        .iter()
        .any(|pk| pk.eq_ignore_ascii_case(msg_owner))
    {
        return Err(rbac_deny(&format!(
            "cannot mutate '{STORE_MEMBERS_TABLE}' row for origin message owner '{msg_owner}' in the same commit as '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
        )));
    }
    let validated_member_pk = if ctx.who.has_members {
        Some(validate_member_principal(msg_owner).map_err(|e| {
            rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' for '{tid}' has invalid owner '{msg_owner}': {e}"
            ))
        })?)
    } else {
        None
    };

    // Read directly (without collapsing deleted tombstones to None) so deleted,
    // malformed, revoked, and unreadable actor nodes fail closed in both modes.
    let actor_node = match fetch_node_strict(ctx.sf, msg_owner).await? {
        None => None,
        Some(node) if !node.is_object() => {
            return Err(rbac_deny(&format!(
                "invalid actor node 'node:{msg_owner}' for grant origin_message_id '{origin_id}' on '{tid}'"
            )));
        }
        Some(node) if !is_live_node(&node) => {
            return Err(rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' for '{tid}' owner '{msg_owner}' actor node is deleted"
            )));
        }
        Some(node) if json_node_has_any_tag(&node, REVOKED_PRINCIPAL_TAGS) => {
            return Err(rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' for '{tid}' owner '{msg_owner}' is suspended or revoked"
            )));
        }
        Some(node) => Some(node),
    };
    if !multi_user {
        return Ok(());
    }

    let required = if has_core { "Owner" } else { "Owner or Admin" };
    let allowed = if let Some(member_pk) = validated_member_pk {
        let raw = fetch_table_row_by_pk(ctx.state, STORE_MEMBERS_TABLE, &member_pk)
            .await
            .map_err(|e| rbac_deny(&e))?
            .ok_or_else(|| {
                rbac_deny(&format!(
                    "grant origin_message_id '{origin_id}' for '{tid}' owner '{msg_owner}' must be an active {required} on multi-user store"
                ))
            })?;
        let member: StoreMember = serde_json::from_value(raw).map_err(|e| {
            rbac_deny(&format!(
                "invalid {STORE_MEMBERS_TABLE} row '{member_pk}': {e}"
            ))
        })?;
        if member.principal.trim() != member_pk {
            return Err(rbac_deny(&format!(
                "invalid {STORE_MEMBERS_TABLE} row '{member_pk}': principal mismatch ('{}')",
                member.principal
            )));
        }
        let role = member.parsed_role().map_err(|e| rbac_deny(&e))?;
        let status = member.parsed_status().map_err(|e| rbac_deny(&e))?;
        status == StoreMemberStatus::Active
            && match role {
                StoreMemberRole::Owner => true,
                StoreMemberRole::Admin => !has_core,
                StoreMemberRole::Member | StoreMemberRole::Guest => false,
            }
    } else if let Some(tenancy @ TenancyMode::MultiUser { .. }) = ctx.who.tenancy.as_ref() {
        if has_core {
            tenancy_has_human_owner(tenancy, msg_owner)
        } else {
            tenancy_has_human_owner_or_admin(tenancy, msg_owner)
        }
    } else {
        // Admin authority comes strictly from store_members or configured tenancy,
        // never from a self-mutable `role:admin` node tag.
        actor_node
            .as_ref()
            .is_some_and(|node| json_node_has_any_tag(node, &["role:owner"]))
    };
    if !allowed {
        return Err(rbac_deny(&format!(
            "grant origin_message_id '{origin_id}' for '{tid}' owner '{msg_owner}' must be an active {required} on multi-user store"
        )));
    }
    Ok(())
}

async fn validate_transition(
    ctx: &TransitionCtx<'_>,
    prev: &BTreeMap<String, ApprovalGrant>,
    next: &BTreeMap<String, ApprovalGrant>,
) -> Result<(), String> {
    let authority = ctx.authority;
    let caller = ctx.who.caller;
    let mutated_other_ids = ctx.mutated_other_ids;
    let sf = ctx.sf;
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
        let has_core = grant.roots.contains(&ProtectedRoot::Core);
        if has_core && authority != GrantAuthority::Owner {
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
        if has_external_store_origin(&task_node) {
            return Err(rbac_deny(&format!(
                "grant target task '{tid}' carries '{TAG_ORIGIN_EXTERNAL_STORE}' and cannot receive a protected-root grant"
            )));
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
        if has_external_store_origin(&msg_node) {
            return Err(rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' for '{tid}' carries '{TAG_ORIGIN_EXTERNAL_STORE}' and cannot authorize a protected-root grant"
            )));
        }
        let msg_owner = msg_node
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        validate_origin_owner(ctx, tid, origin_id, msg_owner, has_core).await?;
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
    if who.is_effective_multi_user() && is_canonical_agent(who.caller) {
        match effective_controller_state(state, who.caller, ops).await {
            Ok(None) => {}
            Ok(Some(_)) => return Err(deny_non_team_agent(who.caller)),
            Err(e) => {
                return Err(rbac_deny(&format!(
                    "caller '{}' cannot verify ownership for '{PROTECTED_ROOT_APPROVALS_NODE_ID}': {e}",
                    who.caller
                )));
            }
        }
    }
    // Defense in depth when `caller_node` is absent: re-read strictly so a
    // newly written or unreadable node cannot mask a revoked or non-owner human.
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
    let mutated_member_pks: BTreeSet<&str> =
        ops.iter().filter_map(mutated_store_member_pk).collect();
    if authority == GrantAuthority::ImpOnly && mutated_other_ids.contains(who.caller) {
        return Err(rbac_deny(&format!(
            "caller '{}' cannot mutate its own actor node in the same commit as '{PROTECTED_ROOT_APPROVALS_NODE_ID}'",
            who.caller
        )));
    }
    let tx_ctx = TransitionCtx {
        who: &who,
        authority,
        mutated_other_ids: &mutated_other_ids,
        mutated_member_pks: &mutated_member_pks,
        state,
        sf,
    };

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
                validate_transition(&tx_ctx, prev, &next_grants).await?;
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
                validate_transition(&tx_ctx, &cur.grants, &next_grants).await?;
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

fn node_has_tag_ci(node: &Node, want: &str) -> bool {
    node.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(want))
}

fn node_is_revoked(node: &Node) -> bool {
    REVOKED_PRINCIPAL_TAGS.iter().any(|t| node_has_tag_ci(node, t))
}

fn resolve_human_grant_role_sync(
    store: &dyn StoreBackend,
    principal: &str,
    tenancy: Option<&TenancyMode>,
    members: &[StoreMember],
    multi_user: bool,
) -> Result<(bool, bool), String> {
    if !is_canonical_human(principal) {
        return Err(rbac_deny(&format!(
            "principal '{principal}' must be a canonical human:* principal"
        )));
    }
    if multi_user && principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Err(rbac_deny(&format!(
            "principal '{principal}' is forbidden on multi-user store for '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
        )));
    }
    let actor_node = match store.node_get(principal)? {
        None => None,
        Some(n) if n.deleted => {
            return Err(rbac_deny(&format!("actor node '{principal}' is deleted")));
        }
        Some(n) if node_is_revoked(&n) => {
            return Err(rbac_deny(&format!("principal '{principal}' is suspended or revoked")));
        }
        Some(n) => Some(n),
    };
    if !members.is_empty() {
        let pk = validate_member_principal(principal).map_err(|e| rbac_deny(&e))?;
        let Some(member) = members.iter().find(|m| m.principal.trim() == pk) else {
            return Ok((false, false));
        };
        let role = member.parsed_role().map_err(|e| rbac_deny(&e))?;
        let status = member.parsed_status().map_err(|e| rbac_deny(&e))?;
        if status != StoreMemberStatus::Active {
            return Ok((false, false));
        }
        return Ok((role == StoreMemberRole::Owner, role == StoreMemberRole::Admin));
    }
    if let Some(t) = tenancy {
        return Ok((tenancy_has_human_owner(t, principal), tenancy_has_human_admin(t, principal)));
    }
    let node_owner = actor_node.as_ref().is_some_and(|n| node_has_tag_ci(n, "role:owner"));
    if multi_user {
        // Admin authority never comes from a self-mutable `role:admin` tag.
        return Ok((node_owner, false));
    }
    Ok((node_owner || principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL), false))
}

/// Returns `true` when the live [`PROTECTED_ROOT_APPROVALS_NODE_ID`] policy node holds a valid
/// grant for `spec.task_id` matching `spec.origin_message_id` and covering every root in
/// `spec.roots`.
pub fn has_matching_protected_root_grant(
    store: &dyn StoreBackend,
    spec: &PolicyGrantSpec,
) -> Result<bool, String> {
    spec.validate()?;
    let Some(node) = store
        .node_get(PROTECTED_ROOT_APPROVALS_NODE_ID)?
        .filter(|n| !n.deleted)
    else {
        return Ok(false);
    };
    let tags = normalize_tags(&node.tags)?;
    if require_exact_policy_tags(&tags).is_err() {
        return Ok(false);
    }
    let grants = parse_approvals(&node.body)?;
    let Some(grant) = grants.get(&spec.task_id) else {
        return Ok(false);
    };
    Ok(grant.origin_message_id == spec.origin_message_id
        && spec.roots.iter().all(|r| grant.roots.contains(r)))
}

/// Plans the CAS-guarded [`PROTECTED_ROOT_APPROVALS_NODE_ID`] `PutNode` op for step 1 of a
/// two-step `policy_grant` decision commit, enforcing owner-only `core` authority, pre-existing
/// human-owned non-external `origin_message_id` matching `task.body.origin_message_id`, and the
/// no-same-commit mutation invariant against `inbox_id`.
///
/// Returns `(precondition, None)` when an existing live grant already covers `spec` verbatim.
pub(crate) fn plan_protected_root_grant_upsert(
    store: &dyn StoreBackend,
    caller: &str,
    tenancy: Option<&TenancyMode>,
    inbox_id: &str,
    spec: &PolicyGrantSpec,
    now_ms: i64,
) -> Result<(Precondition, Option<CommitOp>), String> {
    spec.validate().map_err(|e| rbac_deny(&e))?;
    let members = super::load_store_members_checked(store).map_err(|e| rbac_deny(&e))?;
    let resolved_tenancy = resolve_store_tenancy(store, tenancy).map_err(|e| rbac_deny(&e))?;
    let multi_user = !members.is_empty()
        || is_multi_user_backend(store).map_err(|e| rbac_deny(&e.to_string()))?
        || matches!(resolved_tenancy, Some(TenancyMode::MultiUser { .. }));
    let (is_owner, is_admin) = resolve_human_grant_role_sync(
        store,
        caller,
        resolved_tenancy.as_ref(),
        &members,
        multi_user,
    )?;
    let has_core = spec.has_core();
    if has_core && !is_owner {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot grant 'core' for '{}' (direct human Owner only)",
            spec.task_id
        )));
    }
    if !is_owner && !is_admin {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify '{PROTECTED_ROOT_APPROVALS_NODE_ID}' (requires direct human Owner or tenancy Admin)"
        )));
    }

    let tid = spec.task_id.as_str();
    let origin_id = spec.origin_message_id.as_str();
    if inbox_id == tid
        || inbox_id == origin_id
        || inbox_id == PROTECTED_ROOT_APPROVALS_NODE_ID
    {
        return Err(rbac_deny(&format!(
            "cannot mutate task '{tid}' or origin message '{origin_id}' in the same commit as '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
        )));
    }
    let task_node = store
        .node_get(tid)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| rbac_deny(&format!("grant target task '{tid}' does not exist")))?;
    if !node_has_tag_ci(&task_node, "task") {
        return Err(rbac_deny(&format!("grant target '{tid}' is not a task node")));
    }
    if node_has_tag_ci(&task_node, TAG_ORIGIN_EXTERNAL_STORE) {
        return Err(rbac_deny(&format!(
            "grant target task '{tid}' carries '{TAG_ORIGIN_EXTERNAL_STORE}' and cannot receive a protected-root grant"
        )));
    }
    let task_origin = task_node
        .body
        .get("origin_message_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if task_origin != Some(origin_id) {
        return Err(rbac_deny(&format!(
            "grant origin_message_id '{origin_id}' does not match task '{tid}' origin_message_id"
        )));
    }

    let msg_node = store
        .node_get(origin_id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| {
            rbac_deny(&format!(
                "grant origin_message_id '{origin_id}' for '{tid}' does not exist"
            ))
        })?;
    if !node_has_tag_ci(&msg_node, "message") {
        return Err(rbac_deny(&format!(
            "grant origin_message_id '{origin_id}' for '{tid}' is not a message node"
        )));
    }
    if node_has_tag_ci(&msg_node, TAG_ORIGIN_EXTERNAL_STORE) {
        return Err(rbac_deny(&format!(
            "grant origin_message_id '{origin_id}' for '{tid}' carries '{TAG_ORIGIN_EXTERNAL_STORE}' and cannot authorize a protected-root grant"
        )));
    }
    let msg_owner = msg_node.owner.trim();
    if inbox_id == msg_owner {
        return Err(rbac_deny(&format!(
            "cannot mutate origin message owner node '{msg_owner}' in the same commit as '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
        )));
    }
    let (owner_is_owner, owner_is_admin) = resolve_human_grant_role_sync(
        store,
        msg_owner,
        resolved_tenancy.as_ref(),
        &members,
        multi_user,
    )
    .map_err(|e| {
        rbac_deny(&format!(
            "grant origin_message_id '{origin_id}' for '{tid}' owner '{msg_owner}' rejected: {e}"
        ))
    })?;
    if multi_user && !(owner_is_owner || (!has_core && owner_is_admin)) {
        let required = if has_core { "Owner" } else { "Owner or Admin" };
        return Err(rbac_deny(&format!(
            "grant origin_message_id '{origin_id}' for '{tid}' owner '{msg_owner}' must be an active {required} on multi-user store"
        )));
    }

    let raw_existing = store.node_get(PROTECTED_ROOT_APPROVALS_NODE_ID)?;
    let (expected_version, policy_owner, mut grants) = match raw_existing {
        None => (0, caller.to_string(), BTreeMap::new()),
        Some(node) if node.deleted => (node.version, caller.to_string(), BTreeMap::new()),
        Some(node) => {
            let parsed = parse_approvals(&node.body).map_err(|e| {
                rbac_deny(&format!(
                    "existing '{PROTECTED_ROOT_APPROVALS_NODE_ID}' is malformed: {e}"
                ))
            })?;
            let tags = normalize_tags(&node.tags).map_err(|e| rbac_deny(&e))?;
            require_exact_policy_tags(&tags)?;
            let owner = if node.owner.trim().is_empty() {
                caller.to_string()
            } else {
                node.owner.trim().to_string()
            };
            (node.version, owner, parsed)
        }
    };
    let pre = Precondition::NodeVersion {
        id: PROTECTED_ROOT_APPROVALS_NODE_ID.to_string(),
        expected: expected_version,
    };
    let mut merged_roots: BTreeSet<ProtectedRoot> = spec.roots.iter().copied().collect();
    if let Some(prev) = grants.get(tid) {
        if prev.origin_message_id == origin_id
            && spec.roots.iter().all(|r| prev.roots.contains(r))
        {
            return Ok((pre, None));
        }
        if prev.roots.contains(&ProtectedRoot::Core) && !is_owner {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot modify or remove 'core' grant for '{tid}' (direct human Owner only)"
            )));
        }
        if prev.origin_message_id == origin_id {
            merged_roots.extend(prev.roots.iter().copied());
        }
    }
    grants.insert(
        tid.to_string(),
        ApprovalGrant {
            task_id: tid.to_string(),
            origin_message_id: origin_id.to_string(),
            roots: merged_roots.into_iter().collect(),
            granted_by: caller.to_string(),
            reason: spec
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            granted_at_ms: Some(now_ms.max(0)),
        },
    );
    if grants.len() > MAX_GRANTS {
        return Err(rbac_deny(&format!(
            "'{PROTECTED_ROOT_APPROVALS_NODE_ID}' exceeds maximum of {MAX_GRANTS} grants"
        )));
    }
    let doc = ApprovalsDoc {
        schema_version: SCHEMA_VERSION,
        grants: grants.into_values().collect(),
    };
    let body = serde_json::to_value(&doc).map_err(|e| e.to_string())?;
    let op = CommitOp::PutNode {
        id: Some(PROTECTED_ROOT_APPROVALS_NODE_ID.to_string()),
        tags: vec![POLICY_KIND_TAG.to_string()],
        owner: policy_owner,
        body,
    };
    Ok((pre, Some(op)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolve_authority_treats_flag_or_tenancy_as_multi_user() {
        let standing_lead = json!({
            "id": "agent:alice--lead",
            "tags": ["actor", "agent", "role:lead", "role:standing"],
            "body": {},
            "deleted": false,
        });
        let mu = Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new()));
        let su = Some(TenancyMode::single_user("human:alice"));
        for (tenancy, is_multi_user, has_members, expect_ok) in [
            (&mu, false, false, false),
            (&mu, true, false, false),
            (&su, true, false, false),
            (&None, true, false, false),
            (&None, false, true, false),
            (&su, false, false, true),
            (&None, false, false, true),
        ] {
            let who = ApprovalCaller {
                tenancy,
                is_multi_user,
                has_members,
                caller: "agent:alice--lead",
                is_human: false,
                is_owner: false,
                is_human_admin: false,
                caller_node: Some(&standing_lead),
            };
            let res = resolve_authority(&who);
            if expect_ok {
                assert_eq!(res, Ok(GrantAuthority::ImpOnly));
            } else {
                let err = res.expect_err("multi-user owned agent must be denied");
                assert!(err.contains("unowned standing role:lead"), "{err}");
            }
        }

        // Human authority trusts only pre-gated is_owner / is_human_admin, never raw tenancy role.
        for tenancy in [&mu, &su] {
            let downgraded_owner = ApprovalCaller {
                tenancy,
                is_multi_user: matches!(tenancy, Some(TenancyMode::MultiUser { .. })),
                has_members: false,
                caller: "human:alice",
                is_human: true,
                is_owner: false,
                is_human_admin: false,
                caller_node: None,
            };
            assert!(resolve_authority(&downgraded_owner).is_err());
        }
    }
}
