//! Pure zero-I/O multi-user principal/handle/controller predicates, default protected-write
//! rules, hierarchical scope-ACL evaluation, declarative approval-tally evaluation, and
//! fail-closed `verify_one_way_approval_backend` over `&dyn StoreBackend`.

use super::backend::{sha256_hex_json, StoreBackend};
use super::events::{AgentCommandError, AgentCommandNode, E_APPROVAL_REQUIRED};
use super::helpers::PRIVILEGED_ROLE_TAGS;
use super::orm::{ColSpec, ColType, Filter, OrderBy, RowData, SqlVal, TableQuery, TableSpec};
use super::policy::{
    normalize_policy_rbac_body, PartyThresholds, PolicyRbacDoc, PolicyRole, ProtectedWritesRules,
    ScopeAclRule, POLICY_RBAC,
};
use super::seam::{
    inspect_sovereign_roster, member_tier_from_role_status, owned_agent_namespace_owner,
    resolve_store_members_caller_auth, OneWayApprovalVerifier, SovereignRosterSummary,
    StoreBackendExt, OWNER_HANDLE_DELIM, STORE_MEMBERS_TABLE,
};
use super::wire::{
    is_agent_principal, is_human_principal, is_store_principal, node_visibility_markers,
    CommitOp, CommitPrivilege, CommitProvenance, Edge, EventFilter, EventQuery, Handle, Node,
    StoreEvent, StoreEventKind, StoreRead, StoreReadResult, DEFAULT_HUMAN_PRINCIPAL,
    STORE_PRINCIPAL,
};
use crate::StateFn;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

// ── Multi-user handle/ownership constants & pure grammar predicates ──────────────────────────

/// Single authoritative, immutable agent-ownership edge kind (`agent:<owner>--<name> -> human:<owner>`).
pub const EDGE_KIND_OWNED_BY: &str = "owned_by";

/// Maximum byte length of a multi-user human member ID `<owner>`.
pub const MAX_MEMBER_ID_LEN: usize = 24;

/// Maximum byte length of a user-owned agent's base local `<name>` (before `-f-<hex>` fork suffix).
pub const MAX_OWNED_AGENT_LOCAL_LEN: usize = 24;

/// Maximum byte length of an unprefixed shared team-agent `<name>` (before `-f-<hex>` fork suffix).
pub const MAX_TEAM_AGENT_ID_LEN: usize = 48;

/// Maximum byte length of a bare agent principal including `-f-<hex>` fork suffixes.
pub const MAX_AGENT_PRINCIPAL_LEN: usize = 64;

/// Bare tokens forbidden as multi-user human member IDs (`specs/multi-user.md` §3.2).
pub const RESERVED_MEMBER_IDS: &[&str] = &[
    "store", "system", "plugin", "agent", "role", "human", "owner", "local", "user", "you", "all",
    "personal", "team",
];

/// Maximum ancestor hops traversed when resolving hierarchical scope ACL inheritance.
pub const MAX_SCOPE_INHERITANCE_HOPS: usize = 16;

/// Uniform opaque permission-denied message returned for unauthorized scopes, hidden
/// `visibility:private` IDs, and unauthorized commit precondition probes (`INV-MP-12`).
pub const OPAQUE_PERMISSION_DENIED: &str = "permission denied: resource unavailable";

/// Default Store write-protection rules covering tool/plugin/skill/UI registry tables,
/// safety-classification tag prefixes, and privileged `role:*` delegation ceilings.
pub fn host_protected_writes_rules() -> ProtectedWritesRules {
    ProtectedWritesRules {
        protected_node_tags: [
            "tool",
            "disabled",
            "pinned",
            "status:suspended",
            "rbac:denied",
            "plugin_channel",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        protected_node_id_prefixes: vec!["tool:".to_string(), "channel:imp::".to_string()],
        protected_tag_prefixes: [
            "risk:",
            "door:",
            "role:",
            "tier:",
            "override:",
            "cap:",
            "policy:",
            "elevation:",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        human_only_tables: [
            "tool_grants",
            "store_members",
            "plugins",
            "skill_paths",
            "oop_widgets",
            "oop_layouts",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        self_pk_tables: ["watcher_cursors", "ui_read_markers"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        caller_subject_edge_kinds: BTreeSet::new(),
        non_delegable_tags: PRIVILEGED_ROLE_TAGS.iter().map(|s| (*s).to_string()).collect(),
        delegable_tag_prefixes: vec!["role:".to_string()],
        mutable_tag_prefixes: vec!["status:".to_string()],
        store_mutable_tag_prefixes: vec!["channel:".to_string()],
        self_target_event_prefixes: vec!["supervisor:".to_string()],
    }
}

/// Authorizes `EmitEvent` targeting a `self_target_event_prefixes` target (`<prefix><suffix>`):
/// only `human:*`, `store`, or the exact matching `agent:<suffix>` principal may emit.
pub fn is_authorized_self_target_caller(caller: &str, target_suffix: &str) -> bool {
    let c = caller.trim();
    if is_human_principal(c) || is_store_principal(c) {
        return true;
    }
    let Some(agent_id) = c.strip_prefix("agent:") else {
        return false;
    };
    !agent_id.is_empty() && !agent_id.contains(':') && target_suffix.trim() == agent_id
}

fn is_lower_alnum(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

/// Validates `^[a-z0-9](?:[a-z0-9._-]{0,max_len-2}[a-z0-9])?$` without `--`.
pub fn is_valid_handle_segment(raw: &str, max_len: usize) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > max_len || raw.contains(OWNER_HANDLE_DELIM) {
        return false;
    }
    is_lower_alnum(bytes[0])
        && is_lower_alnum(bytes[bytes.len() - 1])
        && bytes.iter().all(|&b| is_lower_alnum(b) || matches!(b, b'.' | b'_' | b'-'))
}

/// Returns `true` when `raw` matches a reserved multi-user member token (case-insensitive).
pub fn is_reserved_member_id(raw: &str) -> bool {
    let t = raw.trim();
    RESERVED_MEMBER_IDS.iter().any(|tok| t.eq_ignore_ascii_case(tok))
}

/// Returns `true` when `raw` ends with a non-empty `-f-<hex>` fork suffix after a non-empty stem.
pub fn has_fork_suffix(raw: &str) -> bool {
    let Some((stem, hex)) = raw.rsplit_once("-f-") else {
        return false;
    };
    !stem.is_empty()
        && (1..=16).contains(&hex.len())
        && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Validates a bare multi-user human member ID (`1..=24` B, no `--`, not reserved).
pub fn validate_member_id(raw: &str) -> Result<&str, String> {
    if raw.contains(OWNER_HANDLE_DELIM) {
        return Err(format!(
            "invalid member id '{raw}': '{OWNER_HANDLE_DELIM}' is reserved for user-owned agent handles"
        ));
    }
    if is_reserved_member_id(raw) {
        return Err(format!("invalid member id '{raw}': reserved multi-user member token"));
    }
    if !is_valid_handle_segment(raw, MAX_MEMBER_ID_LEN) {
        return Err(format!(
            "invalid member id '{raw}': expected 1..={MAX_MEMBER_ID_LEN} bytes matching [a-z0-9]([a-z0-9._-]*[a-z0-9])?"
        ));
    }
    Ok(raw)
}

/// Validates a bare unprefixed shared team-agent ID (`1..=48` B, or `<= 64` B with `-f-<hex>` fork suffix).
pub fn validate_team_agent_id(raw: &str, allow_fork_suffix: bool) -> Result<&str, String> {
    if raw.contains(OWNER_HANDLE_DELIM) {
        return Err(format!(
            "invalid team agent id '{raw}': '{OWNER_HANDLE_DELIM}' is reserved for user-owned agent handles"
        ));
    }
    let max_len = if allow_fork_suffix && has_fork_suffix(raw) {
        MAX_AGENT_PRINCIPAL_LEN
    } else {
        MAX_TEAM_AGENT_ID_LEN
    };
    if !is_valid_handle_segment(raw, max_len) {
        return Err(format!(
            "invalid team agent id '{raw}': expected 1..={max_len} bytes matching [a-z0-9]([a-z0-9._-]*[a-z0-9])?"
        ));
    }
    Ok(raw)
}

/// Parses and validates a bare user-owned agent ID `<owner>--<local>` (unique `--` split).
pub fn parse_owned_agent_id(raw: &str, allow_fork_suffix: bool) -> Result<(&str, &str), String> {
    let Some((owner, local)) = raw.split_once(OWNER_HANDLE_DELIM) else {
        return Err(format!(
            "invalid owned agent id '{raw}': missing '{OWNER_HANDLE_DELIM}' owner delimiter"
        ));
    };
    validate_member_id(owner)?;
    if local.contains(OWNER_HANDLE_DELIM) {
        return Err(format!(
            "invalid owned agent id '{raw}': local name '{local}' must not contain '{OWNER_HANDLE_DELIM}'"
        ));
    }
    if raw.len() > MAX_AGENT_PRINCIPAL_LEN {
        return Err(format!(
            "invalid owned agent id '{raw}': exceeds {MAX_AGENT_PRINCIPAL_LEN} bytes"
        ));
    }
    let max_local = if allow_fork_suffix && has_fork_suffix(local) {
        MAX_AGENT_PRINCIPAL_LEN.saturating_sub(owner.len() + OWNER_HANDLE_DELIM.len())
    } else {
        MAX_OWNED_AGENT_LOCAL_LEN
    };
    if !is_valid_handle_segment(local, max_local) {
        return Err(format!(
            "invalid owned agent id '{raw}': local name '{local}' must be 1..={max_local} bytes matching [a-z0-9]([a-z0-9._-]*[a-z0-9])?"
        ));
    }
    Ok((owner, local))
}

/// Returns `true` iff `caller` is `human:<owner>` or a valid `agent:<owner>--*` principal.
pub fn can_act_in_owner_namespace(caller: &str, owner: &str) -> bool {
    let c = caller.trim();
    let o = owner.trim();
    if o.is_empty() {
        return false;
    }
    if let Some(h) = c.strip_prefix("human:") {
        return h == o;
    }
    if let Some(a) = c.strip_prefix("agent:") {
        return parse_owned_agent_id(a, true).is_ok_and(|(ao, _)| ao == o);
    }
    false
}

/// Extracts immediate (1-hop, non-transitive) parent `agent:<id>` principals from actor tags/meta.
pub fn immediate_parent_agents(tags: &[String], meta: Option<&Value>) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut push = |raw: &str| {
        let t = raw.trim();
        if t.is_empty()
            || t == STORE_PRINCIPAL
            || t.starts_with("human:")
            || t.starts_with("role:")
            || t.starts_with("node:")
        {
            return;
        }
        let cand = if t.starts_with("agent:") { t.to_string() } else { format!("agent:{t}") };
        if is_agent_principal(&cand) {
            out.insert(cand);
        }
    };
    for tag in tags {
        let clean = tag.trim().to_ascii_lowercase();
        if let Some(p) =
            clean.strip_prefix("spawned_by:").or_else(|| clean.strip_prefix("fork_of:"))
        {
            push(p);
        }
    }
    if let Some(m) = meta {
        for key in ["parent_agent_id", "parent_actor_id", "fork_of"] {
            if let Some(p) = m.get(key).and_then(Value::as_str) {
                push(p);
            }
        }
    }
    out.into_iter().collect()
}

/// Returns `true` when actor `tags` or `meta` mark a fork (`fork_of:` tag or `meta.fork_of`).
pub fn actor_has_fork_marker(tags: &[String], meta: Option<&Value>) -> bool {
    tags.iter().any(|t| {
        t.trim()
            .to_ascii_lowercase()
            .strip_prefix("fork_of:")
            .is_some_and(|v| !v.trim().is_empty())
    }) || meta
        .and_then(|m| m.get("fork_of"))
        .and_then(Value::as_str)
        .is_some_and(|v| !v.trim().is_empty())
}

// ── Tenancy & authoritative `O(1)` controller predicates over `&dyn StoreBackend` / `StateFn` ─

async fn state_get_typed<T: DeserializeOwned>(
    state: &Option<StateFn>,
    key: &str,
) -> Result<Option<T>, String> {
    let Some(sf) = state.as_ref() else {
        return Ok(None);
    };
    let Some(val) = sf(key.to_string()).await? else {
        return Ok(None);
    };
    serde_json::from_value(val).map(Some).map_err(|e| format!("decode state '{key}': {e}"))
}

fn direct_owned_by_from_edges(edges: &[Edge]) -> Option<String> {
    edges.iter().find_map(|e| {
        let d = e.dst.trim();
        (e.kind.trim() == EDGE_KIND_OWNED_BY && is_human_principal(d))
            .then(|| d.to_ascii_lowercase())
    })
}

/// Authoritative `O(1)` `controller_of(p)` over `backend` using strictly the direct
/// `owned_by -> human:<x>` edge (zero `body.controller` read and zero transitive walk).
pub fn controller_of_backend(
    backend: &dyn StoreBackend,
    principal: &str,
) -> Result<Option<String>, String> {
    let p = principal.trim();
    if is_human_principal(p) {
        return Ok(Some(p.to_ascii_lowercase()));
    }
    if !is_agent_principal(p) {
        return Ok(None);
    }
    let edges = backend.edge_list_kind(Some(p), None, Some(EDGE_KIND_OWNED_BY))?;
    Ok(direct_owned_by_from_edges(&edges))
}

/// Authoritative `O(1)` `controller_of(p)` over `StateFn` plus optional in-batch `owned_by` edges.
pub async fn controller_of_state(
    state: &Option<StateFn>,
    principal: &str,
    ops: &[CommitOp],
) -> Result<Option<String>, String> {
    let p = principal.trim();
    if is_human_principal(p) {
        return Ok(Some(p.to_ascii_lowercase()));
    }
    if !is_agent_principal(p)
        || !p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
    {
        return Ok(None);
    }
    let key = format!("edges?src={p}&kind={EDGE_KIND_OWNED_BY}");
    let edges = state_get_typed::<Vec<Edge>>(state, &key).await?.unwrap_or_default();
    if let Some(existing) = direct_owned_by_from_edges(&edges) {
        return Ok(Some(existing));
    }
    for op in ops {
        if let CommitOp::PutEdge { src, dst: Handle::Human(h), kind, .. } = op {
            if src.trim() == p && kind.as_deref().map(str::trim) == Some(EDGE_KIND_OWNED_BY) {
                return Ok(Some(format!("human:{}", h.trim().to_ascii_lowercase())));
            }
        }
    }
    Ok(None)
}

/// Fail-closed controller lookup for conflict-of-interest vetoes over `backend`: reads direct
/// `owned_by` edge first and falls back to reserved `agent:<owner>--*` namespace prefix.
pub fn effective_controller_backend(
    backend: &dyn StoreBackend,
    principal: &str,
) -> Result<Option<String>, String> {
    Ok(controller_of_backend(backend, principal)?
        .or_else(|| owned_agent_namespace_owner(principal)))
}

/// Async `StateFn` counterpart of [`effective_controller_backend`].
pub async fn effective_controller_state(
    state: &Option<StateFn>,
    principal: &str,
    ops: &[CommitOp],
) -> Result<Option<String>, String> {
    Ok(controller_of_state(state, principal, ops)
        .await?
        .or_else(|| owned_agent_namespace_owner(principal)))
}

/// Shared canonical controller conflict-of-interest check: rejects when `reviewer_ctrl` is
/// `Some(h)` and equals `candidate_ctrl` (case-insensitive).
pub fn check_controller_conflict(
    task_id: &str,
    reviewer: &str,
    reviewer_ctrl: Option<&str>,
    candidate: &str,
    candidate_ctrl: Option<&str>,
    relation: &str,
) -> Result<(), String> {
    if let (Some(rc), Some(cc)) = (reviewer_ctrl, candidate_ctrl) {
        if rc.eq_ignore_ascii_case(cc) {
            return Err(format!(
                "self-approval forbidden on '{task_id}': '{reviewer}' shares controller '{rc}' with {relation} '{candidate}'"
            ));
        }
    }
    Ok(())
}

/// Counts distinct counting approvers over `backend`, collapsing multiple actors sharing one
/// `Some(controller)` to a single vote while counting each unowned (`None`) actor independently.
pub fn count_distinct_approvers_backend<'a>(
    backend: &dyn StoreBackend,
    approvers: impl IntoIterator<Item = &'a str>,
) -> Result<usize, String> {
    let mut keys = BTreeSet::new();
    for a in approvers {
        let clean = a.trim();
        if clean.is_empty() {
            continue;
        }
        let key = effective_controller_backend(backend, clean)?
            .unwrap_or_else(|| clean.to_ascii_lowercase());
        keys.insert(key);
    }
    Ok(keys.len())
}

// ── Pure hierarchical scope-ACL parsing & upward-cap evaluation ──────────────────────────────

/// Operation class checked against a hierarchical scope ACL chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeOpKind {
    Read,
    Write,
    ManageAcl,
}

/// Parsed scope-ACL attributes for a single scope node/row or declarative rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeAclEntry {
    pub read_roles: Vec<PolicyRole>,
    pub write_roles: Vec<PolicyRole>,
    pub allow_principals: Vec<String>,
    pub deny_principals: Vec<String>,
    pub member_roles: BTreeMap<String, PolicyRole>,
    pub owner_only_write: bool,
    pub isolated: bool,
    pub parent_scope_id: Option<String>,
    pub read_party: Option<PartyThresholds>,
    pub write_party: Option<PartyThresholds>,
    pub corrupted_deny: bool,
}

fn parse_json_list_value(v: Option<&Value>) -> Option<Vec<Value>> {
    match v? {
        Value::Array(arr) => Some(arr.clone()),
        Value::String(s) => serde_json::from_str::<Vec<Value>>(s).ok(),
        _ => None,
    }
}

fn parse_json_obj_value(v: Option<&Value>) -> Option<serde_json::Map<String, Value>> {
    match v? {
        Value::Object(map) => Some(map.clone()),
        Value::String(s) => serde_json::from_str::<serde_json::Map<String, Value>>(s).ok(),
        _ => None,
    }
}

fn parse_party_thresholds(v: Option<&Value>) -> Option<PartyThresholds> {
    let val = match v? {
        Value::Null => return None,
        Value::String(s) => serde_json::from_str::<Value>(s).ok()?,
        other => other.clone(),
    };
    serde_json::from_value(val).ok()
}

fn parse_bool_field(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

/// Parses a [`ScopeAclEntry`] from a scope node JSON (`{ body, tags }`) or raw body/row object,
/// setting `corrupted_deny = true` (fail closed) on malformed `deny_principals`.
pub fn parse_scope_acl_entry(val: &Value) -> ScopeAclEntry {
    let body = val.get("body").unwrap_or(val);
    let parse_roles = |field: &str| -> Vec<PolicyRole> {
        parse_json_list_value(body.get(field))
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().and_then(|s| PolicyRole::parse(s).ok()))
            .collect()
    };
    let (deny_principals, corrupted_deny) = match body.get("deny_principals") {
        None | Some(Value::Null) => (Vec::new(), false),
        some => match parse_json_list_value(some) {
            Some(arr) => {
                let mut out = Vec::with_capacity(arr.len());
                let mut bad = false;
                for item in arr {
                    if let Some(s) = item.as_str() {
                        out.push(s.trim().to_string());
                    } else {
                        bad = true;
                    }
                }
                (out, bad)
            }
            None => (Vec::new(), true),
        },
    };
    let allow_principals = parse_json_list_value(body.get("allow_principals"))
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
        .collect();
    let mut member_roles = BTreeMap::new();
    for field in ["member_roles", "principal_roles", "roles"] {
        if let Some(obj) = parse_json_obj_value(body.get(field)) {
            for (k, v) in obj {
                if let Some(role) = v.as_str().and_then(|s| PolicyRole::parse(s).ok()) {
                    let clean = k.trim().to_string();
                    if !clean.is_empty() {
                        member_roles.insert(clean, role);
                    }
                }
            }
        }
    }
    let parent_scope_id = body
        .get("parent_scope_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let node_tags: Vec<String> = val
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let vis_markers = node_visibility_markers(&node_tags, body);
    let isolated = parse_bool_field(body.get("isolated"))
        || node_tags.iter().any(|t| t.eq_ignore_ascii_case("isolated"))
        || vis_markers.iter().any(|m| m == "private" || m == "self" || m == "owner_only");
    ScopeAclEntry {
        read_roles: parse_roles("read_roles"),
        write_roles: parse_roles("write_roles"),
        allow_principals,
        deny_principals,
        member_roles,
        owner_only_write: parse_bool_field(body.get("owner_only_write")),
        isolated,
        parent_scope_id,
        read_party: parse_party_thresholds(body.get("read_party")),
        write_party: parse_party_thresholds(body.get("write_party")),
        corrupted_deny,
    }
}

/// Converts a declarative [`ScopeAclRule`] into a [`ScopeAclEntry`].
pub fn entry_from_scope_acl_rule(rule: &ScopeAclRule) -> ScopeAclEntry {
    ScopeAclEntry {
        read_roles: rule.read_roles.clone(),
        write_roles: rule.write_roles.clone(),
        allow_principals: Vec::new(),
        deny_principals: Vec::new(),
        member_roles: BTreeMap::new(),
        owner_only_write: false,
        isolated: rule.isolated,
        parent_scope_id: rule
            .parent_scope_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        read_party: rule.read_party.clone(),
        write_party: rule.write_party.clone(),
        corrupted_deny: false,
    }
}

impl ScopeAclEntry {
    pub fn merge_rule(&mut self, rule: &ScopeAclRule) {
        if self.parent_scope_id.is_none() {
            self.parent_scope_id = rule
                .parent_scope_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        if rule.isolated {
            self.isolated = true;
        }
        if self.read_party.is_none() {
            self.read_party = rule.read_party.clone();
        }
        if self.write_party.is_none() {
            self.write_party = rule.write_party.clone();
        }
        if self.read_roles.is_empty() && !rule.read_roles.is_empty() {
            self.read_roles = rule.read_roles.clone();
        }
        if self.write_roles.is_empty() && !rule.write_roles.is_empty() {
            self.write_roles = rule.write_roles.clone();
        }
    }

    pub fn is_denied(&self, principal: &str, controller: Option<&str>) -> bool {
        if self.corrupted_deny {
            return true;
        }
        self.deny_principals.iter().any(|d| {
            let clean = d.trim();
            clean == "*"
                || clean.eq_ignore_ascii_case(principal)
                || controller.is_some_and(|c| clean.eq_ignore_ascii_case(c))
        })
    }

    pub fn is_allowed_principal(&self, principal: &str, controller: Option<&str>) -> bool {
        self.allow_principals.iter().any(|a| {
            let clean = a.trim();
            clean == "*"
                || clean.eq_ignore_ascii_case(principal)
                || controller.is_some_and(|c| clean.eq_ignore_ascii_case(c))
        })
    }

    pub fn explicit_member_role(&self, principal: &str, is_human: bool) -> Option<PolicyRole> {
        let p = principal.trim();
        let bare = is_human.then(|| p.strip_prefix("human:").unwrap_or(p));
        self.member_roles.iter().find_map(|(k, r)| {
            let kc = k.trim();
            (kc.eq_ignore_ascii_case(p) || bare.is_some_and(|b| kc.eq_ignore_ascii_case(b)))
                .then_some(*r)
        })
    }

    fn grants_role_on_self(
        &self,
        principal: &str,
        controller: Option<&str>,
        is_human: bool,
        base_role: PolicyRole,
    ) -> Option<PolicyRole> {
        if base_role == PolicyRole::Guest || self.is_denied(principal, controller) {
            return None;
        }
        if let Some(r) = self.explicit_member_role(principal, is_human) {
            return Some(clamp_scope_role(r, base_role, is_human));
        }
        if self.is_allowed_principal(principal, controller) {
            return Some(clamp_scope_role(base_role, base_role, is_human));
        }
        if self.parent_scope_id.is_some() {
            return None;
        }
        let matches_read = self.read_roles.contains(&base_role)
            || self.read_party.as_ref().is_some_and(|pt| pt.allows(is_human, Some(base_role)));
        let matches_write = self.write_roles.contains(&base_role)
            || self.write_party.as_ref().is_some_and(|pt| pt.allows(is_human, Some(base_role)));
        if matches_read || matches_write {
            Some(base_role)
        } else {
            None
        }
    }
}

fn clamp_scope_role(granted: PolicyRole, base_role: PolicyRole, is_human: bool) -> PolicyRole {
    match base_role {
        PolicyRole::Guest => PolicyRole::Guest,
        PolicyRole::Owner if is_human => granted,
        _ if is_human => granted.min(PolicyRole::Admin),
        _ => granted.min(PolicyRole::Member),
    }
}

/// Subject descriptor passed to [`evaluate_scope_chain`].
#[derive(Debug, Clone, Copy)]
pub struct ScopeSubject<'a> {
    pub principal: &'a str,
    pub controller: Option<&'a str>,
    pub is_human: bool,
    pub role: PolicyRole,
}

/// Result of evaluating hierarchical scope authorization via [`evaluate_scope_chain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveScopeEval {
    pub effective_role: Option<PolicyRole>,
    pub allowed: bool,
    pub explicit_denied: bool,
}

/// Evaluates `effective_scope_role(p, L)` and authorization for `op` over an ancestor chain
/// ordered `[leaf, parent_1, ..., root]`.
pub fn evaluate_scope_chain(
    subj: ScopeSubject<'_>,
    op: ScopeOpKind,
    min_manage_role: PolicyRole,
    manage_party: Option<&PartyThresholds>,
    chain: &[Option<ScopeAclEntry>],
) -> EffectiveScopeEval {
    let ScopeSubject { principal, controller, is_human, role: base_role } = subj;
    let leaf = chain.first().and_then(Option::as_ref);
    if let Some(l) = leaf {
        if l.is_denied(principal, controller) {
            return EffectiveScopeEval {
                effective_role: None,
                allowed: false,
                explicit_denied: true,
            };
        }
    }

    let has_parent = chain.len() > 1;
    let mut parent_inherited: Option<PolicyRole> = None;
    for anc_opt in chain.iter().skip(1) {
        let Some(anc) = anc_opt.as_ref() else {
            continue;
        };
        if anc.is_denied(principal, controller) {
            break;
        }
        if let Some(r) = anc.grants_role_on_self(principal, controller, is_human, base_role) {
            parent_inherited = Some(match parent_inherited {
                Some(prev) => prev.max(r),
                None => r,
            });
        }
        if anc.isolated {
            break;
        }
    }

    let capped_inherited = if base_role == PolicyRole::Guest {
        None
    } else {
        match parent_inherited {
            Some(PolicyRole::Guest) | None => None,
            Some(r) => Some(r.min(PolicyRole::Member)),
        }
    };

    let explicit_leaf = match leaf {
        Some(l) => {
            if base_role == PolicyRole::Guest {
                let guest_opted_in = match op {
                    ScopeOpKind::Read => l.read_roles.contains(&PolicyRole::Guest),
                    ScopeOpKind::Write => {
                        !l.owner_only_write && l.write_roles.contains(&PolicyRole::Guest)
                    }
                    ScopeOpKind::ManageAcl => false,
                };
                guest_opted_in.then_some(PolicyRole::Guest)
            } else if let Some(r) = l.explicit_member_role(principal, is_human) {
                Some(clamp_scope_role(r, base_role, is_human))
            } else if l.is_allowed_principal(principal, controller) {
                Some(clamp_scope_role(base_role, base_role, is_human))
            } else if !has_parent {
                if base_role == PolicyRole::Owner {
                    Some(PolicyRole::Owner)
                } else {
                    let allowed_on_root = match op {
                        ScopeOpKind::Read => {
                            l.read_roles.contains(&base_role)
                                || l.read_party
                                    .as_ref()
                                    .is_some_and(|pt| pt.allows(is_human, Some(base_role)))
                        }
                        ScopeOpKind::Write => {
                            !l.owner_only_write
                                && (l.write_roles.contains(&base_role)
                                    || l.write_party
                                        .as_ref()
                                        .is_some_and(|pt| pt.allows(is_human, Some(base_role))))
                        }
                        ScopeOpKind::ManageAcl => base_role >= min_manage_role,
                    };
                    allowed_on_root.then_some(base_role)
                }
            } else if base_role == PolicyRole::Owner {
                Some(PolicyRole::Owner)
            } else {
                None
            }
        }
        None => {
            if has_parent || base_role == PolicyRole::Guest {
                None
            } else {
                Some(base_role)
            }
        }
    };

    let effective_role = if leaf.is_some_and(|l| l.isolated) {
        explicit_leaf
    } else {
        match (capped_inherited, explicit_leaf) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    };

    let allowed = match (leaf, effective_role) {
        (_, None) => false,
        (None, Some(r)) => match op {
            ScopeOpKind::Read | ScopeOpKind::Write => base_role != PolicyRole::Guest,
            ScopeOpKind::ManageAcl => {
                base_role != PolicyRole::Guest
                    && r != PolicyRole::Guest
                    && r >= min_manage_role
                    && manage_party.is_none_or(|pt| pt.allows(is_human, Some(r)))
            }
        },
        (Some(l), Some(r)) => match op {
            ScopeOpKind::Read => {
                let party_ok =
                    l.read_party.as_ref().is_none_or(|pt| pt.allows(is_human, Some(r)));
                if !party_ok {
                    false
                } else if r == PolicyRole::Guest || base_role == PolicyRole::Guest {
                    l.read_roles.contains(&PolicyRole::Guest)
                } else if r == PolicyRole::Owner
                    || l.is_allowed_principal(principal, controller)
                    || l.explicit_member_role(principal, is_human).is_some()
                    || (l.read_roles.is_empty() && l.read_party.is_some())
                {
                    true
                } else {
                    l.read_roles.contains(&r)
                }
            }
            ScopeOpKind::Write => {
                let party_ok =
                    l.write_party.as_ref().is_none_or(|pt| pt.allows(is_human, Some(r)));
                if !party_ok {
                    false
                } else if l.owner_only_write {
                    base_role == PolicyRole::Owner && is_human && r == PolicyRole::Owner
                } else if r == PolicyRole::Guest || base_role == PolicyRole::Guest {
                    l.read_roles.contains(&PolicyRole::Guest)
                        && l.write_roles.contains(&PolicyRole::Guest)
                } else if r == PolicyRole::Owner
                    || l.is_allowed_principal(principal, controller)
                    || l.explicit_member_role(principal, is_human).is_some()
                    || (l.write_roles.is_empty() && l.write_party.is_some())
                {
                    true
                } else {
                    l.write_roles.contains(&r)
                }
            }
            ScopeOpKind::ManageAcl => {
                base_role != PolicyRole::Guest
                    && r != PolicyRole::Guest
                    && r >= min_manage_role
                    && manage_party.is_none_or(|pt| pt.allows(is_human, Some(r)))
            }
        },
    };

    EffectiveScopeEval { effective_role, allowed, explicit_denied: false }
}

// ── Pure declarative multi-human approval policy & tally evaluation ──────────────────────────

/// Multi-human approval aggregation rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRule {
    #[default]
    First,
    Quorum,
    Majority,
    Everyone,
}

impl ApprovalRule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Quorum => "quorum",
            Self::Majority => "majority",
            Self::Everyone => "everyone",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "first" => Ok(Self::First),
            "quorum" => Ok(Self::Quorum),
            "majority" => Ok(Self::Majority),
            "everyone" => Ok(Self::Everyone),
            other => Err(format!(
                "invalid approval rule '{other}' (expected first, quorum, majority, or everyone)"
            )),
        }
    }
}

/// Per-voter immutable vote verdict (`ApprovalVoteNode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalVerdict {
    Approve,
    Reject,
}

impl ApprovalVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Reject => "reject",
        }
    }

    pub const fn tag_str(self) -> &'static str {
        match self {
            Self::Approve => "verdict:approve",
            Self::Reject => "verdict:reject",
        }
    }

    pub const fn edge_kind(self) -> &'static str {
        match self {
            Self::Approve => "approves",
            Self::Reject => "rejects",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "approve" | "approved" | "allow" | "allowed" => Ok(Self::Approve),
            "reject" | "rejected" | "deny" | "denied" => Ok(Self::Reject),
            other => Err(format!("invalid approval verdict '{other}'")),
        }
    }
}

fn default_min_approver_role() -> PolicyRole {
    PolicyRole::Owner
}

/// Declarative multi-human `ApprovalPolicy` embedded on an `InboxNode` / `ApprovalNode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPolicy {
    #[serde(default)]
    pub rule: ApprovalRule,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quorum_count: Option<usize>,
    #[serde(default = "default_min_approver_role")]
    pub min_approver_role: PolicyRole,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_approvers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_controller: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params_sha256: Option<String>,
}

impl Default for ApprovalPolicy {
    fn default() -> Self {
        Self {
            rule: ApprovalRule::First,
            quorum_count: None,
            min_approver_role: PolicyRole::Owner,
            candidate_approvers: Vec::new(),
            proposed_by: None,
            proposed_controller: None,
            op: None,
            params_sha256: None,
        }
    }
}

fn parse_human_approver_list(raw: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = val
        .as_array()
        .ok_or_else(|| "candidate_approvers must be an array of human:* principals".to_string())?;
    let mut out: Vec<String> = Vec::new();
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "candidate_approvers entries must be non-empty strings".to_string())?;
        if !is_human_principal(s) {
            return Err(format!(
                "candidate_approvers entry '{s}' must be a canonical human:* principal"
            ));
        }
        let canon = s.to_ascii_lowercase();
        if !out.iter().any(|x| x == &canon) {
            out.push(canon);
        }
    }
    Ok(out)
}

impl ApprovalPolicy {
    /// Parses an [`ApprovalPolicy`] from `body["approval_policy"]` (preferred) or top-level
    /// fields (`rule`, `quorum_count` / `required_approvals`, `min_approver_role`,
    /// `candidate_approvers` / `approvers`, `proposed_by`, `proposed_controller`, `op`,
    /// `params_sha256`). Returns `(policy, has_explicit_policy)`.
    pub fn from_node_body(
        body: &Value,
        default_min_role: PolicyRole,
    ) -> Result<(Self, bool), String> {
        let pol_val = body.get("approval_policy").filter(|v| !v.is_null());
        let has_explicit_policy = pol_val.is_some();
        let src = match pol_val {
            Some(v) => {
                if !v.is_object() {
                    return Err("approval_policy must be a JSON object".into());
                }
                v
            }
            None => body,
        };
        let pick_field = |k: &str| -> Option<&Value> {
            src.get(k).filter(|v| !v.is_null()).or_else(|| body.get(k).filter(|v| !v.is_null()))
        };

        let rule = match pick_field("rule") {
            None => {
                let req_n =
                    pick_field("quorum_count").or_else(|| pick_field("required_approvals"));
                if req_n.and_then(Value::as_u64).is_some_and(|n| n > 1) {
                    ApprovalRule::Quorum
                } else {
                    ApprovalRule::First
                }
            }
            Some(v) => ApprovalRule::parse(
                v.as_str().ok_or_else(|| "approval_policy.rule must be a string".to_string())?,
            )?,
        };

        let quorum_count =
            match pick_field("quorum_count").or_else(|| pick_field("required_approvals")) {
                None => None,
                Some(v) => match v.as_u64() {
                    Some(n) if n >= 1 => Some(n as usize),
                    _ => {
                        return Err(
                            "invalid quorum_count/required_approvals (expected integer >= 1)"
                                .into(),
                        )
                    }
                },
            };

        let min_approver_role = match pick_field("min_approver_role") {
            None => default_min_role,
            Some(v) => PolicyRole::parse(
                v.as_str()
                    .ok_or_else(|| {
                        "approval_policy.min_approver_role must be a string".to_string()
                    })?,
            )?,
        };

        let candidate_approvers = parse_human_approver_list(
            pick_field("candidate_approvers").or_else(|| pick_field("approvers")),
        )?;
        let opt_str = |k: &str| -> Result<Option<String>, String> {
            match pick_field(k) {
                None => Ok(None),
                Some(v) => Ok(Some(
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| format!("approval_policy.{k} must be a non-empty string"))?,
                )),
            }
        };

        let policy = Self {
            rule,
            quorum_count,
            min_approver_role,
            candidate_approvers,
            proposed_by: opt_str("proposed_by")?,
            proposed_controller: opt_str("proposed_controller")?,
            op: opt_str("op")?,
            params_sha256: opt_str("params_sha256")?,
        };
        let explicit_or_multi = has_explicit_policy
            || policy.rule != ApprovalRule::First
            || policy.quorum_count.unwrap_or(1) > 1
            || !policy.candidate_approvers.is_empty()
            || policy.proposed_by.is_some()
            || policy.proposed_controller.is_some();
        Ok((policy, explicit_or_multi))
    }

    pub fn effective_required_count(&self, eligible_count: usize) -> usize {
        match self.rule {
            ApprovalRule::First => 1,
            ApprovalRule::Quorum => self.quorum_count.unwrap_or(1),
            ApprovalRule::Majority => (eligible_count / 2) + 1,
            ApprovalRule::Everyone => eligible_count.max(1),
        }
    }
}

/// Canonical body of an immutable per-voter `ApprovalVoteNode` (`vote:<approval_id>:<human_id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalVoteBody {
    pub approval_id: String,
    pub voter: String,
    pub verdict: ApprovalVerdict,
    pub op: String,
    pub params_sha256: String,
    pub voted_at_ms: i64,
}

/// Deterministic `ApprovalVoteNode` ID (`vote:<approval_id>:<human_id>`).
pub fn approval_vote_node_id(approval_id: &str, voter: &str) -> String {
    format!("vote:{}:{}", approval_id.trim(), voter.trim().to_ascii_lowercase())
}

/// Strips `proposed_controller` (when `is_shared` is `true`) from `candidates` and returns
/// deduplicated canonical lowercase `human:*` eligible approvers.
pub fn compute_effective_eligible(
    candidates: &[String],
    proposed_controller: Option<&str>,
    is_shared: bool,
) -> Vec<String> {
    let veto = is_shared
        .then_some(proposed_controller)
        .flatten()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let mut out = Vec::new();
    for raw in candidates {
        let clean = raw.trim().to_ascii_lowercase();
        if clean.is_empty() || !is_human_principal(&clean) {
            continue;
        }
        if veto.as_deref() == Some(clean.as_str()) {
            continue;
        }
        if !out.iter().any(|x| x == &clean) {
            out.push(clean);
        }
    }
    out
}

/// Outcome of evaluating an [`ApprovalPolicy`] tally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalTallyOutcome {
    Pending { approves: usize, rejects: usize, eligible: usize, required: usize },
    Approved { approves: usize, rejects: usize, eligible: usize },
    Rejected { approves: usize, rejects: usize, eligible: usize, reason: String },
}

/// Evaluates [`ApprovalPolicy`] (`first | quorum | majority | everyone`) with fail-closed
/// empty-set and early-reject guards.
pub fn evaluate_approval_tally(
    policy: &ApprovalPolicy,
    effective_eligible: &[String],
    approves: &[String],
    rejects: &[String],
    require_non_empty_eligible: bool,
) -> Result<ApprovalTallyOutcome, String> {
    let eligible_count = effective_eligible.len();
    if require_non_empty_eligible && eligible_count == 0 {
        return Err(
            "no independent eligible approver after controller self-approval veto".to_string(),
        );
    }

    let mut app_set: BTreeSet<String> = BTreeSet::new();
    for a in approves {
        let lc = a.trim().to_ascii_lowercase();
        if !effective_eligible.is_empty() && !effective_eligible.iter().any(|e| e == &lc) {
            return Err(format!("approver '{lc}' is not in effective_eligible"));
        }
        app_set.insert(lc);
    }
    let mut rej_set: BTreeSet<String> = BTreeSet::new();
    for r in rejects {
        let lc = r.trim().to_ascii_lowercase();
        if !effective_eligible.is_empty() && !effective_eligible.iter().any(|e| e == &lc) {
            return Err(format!("rejector '{lc}' is not in effective_eligible"));
        }
        if app_set.contains(&lc) {
            return Err(format!("voter '{lc}' has conflicting approve and reject votes"));
        }
        rej_set.insert(lc);
    }

    let a_cnt = app_set.len();
    let r_cnt = rej_set.len();

    match policy.rule {
        ApprovalRule::First => {
            if r_cnt >= 1 {
                Ok(ApprovalTallyOutcome::Rejected {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                    reason: "rejected under 'first' approval rule".to_string(),
                })
            } else if a_cnt >= 1 {
                Ok(ApprovalTallyOutcome::Approved {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                })
            } else {
                Ok(ApprovalTallyOutcome::Pending {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                    required: 1,
                })
            }
        }
        ApprovalRule::Quorum => {
            let k = policy.quorum_count.unwrap_or(1);
            if k == 0 || eligible_count == 0 || k > eligible_count {
                return Err(format!(
                    "quorum_count={k} is unsatisfiable for eligible_count={eligible_count}"
                ));
            }
            if a_cnt >= k {
                Ok(ApprovalTallyOutcome::Approved {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                })
            } else if eligible_count.saturating_sub(r_cnt) < k {
                Ok(ApprovalTallyOutcome::Rejected {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                    reason: format!(
                        "quorum {k} unreachable with {r_cnt}/{eligible_count} rejections (early reject)"
                    ),
                })
            } else {
                Ok(ApprovalTallyOutcome::Pending {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                    required: k,
                })
            }
        }
        ApprovalRule::Majority => {
            if eligible_count == 0 {
                return Err(
                    "no independent eligible approver after controller self-approval veto"
                        .to_string(),
                );
            }
            let required = (eligible_count / 2) + 1;
            if a_cnt * 2 > eligible_count {
                Ok(ApprovalTallyOutcome::Approved {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                })
            } else if r_cnt >= eligible_count.div_ceil(2) {
                Ok(ApprovalTallyOutcome::Rejected {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                    reason: format!(
                        "majority unreachable with {r_cnt}/{eligible_count} rejections (early reject)"
                    ),
                })
            } else {
                Ok(ApprovalTallyOutcome::Pending {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                    required,
                })
            }
        }
        ApprovalRule::Everyone => {
            if eligible_count == 0 {
                return Err(
                    "no independent eligible approver after controller self-approval veto"
                        .to_string(),
                );
            }
            if r_cnt >= 1 {
                Ok(ApprovalTallyOutcome::Rejected {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                    reason: format!("everyone rule early-rejected after {r_cnt} rejection(s)"),
                })
            } else if a_cnt == eligible_count {
                Ok(ApprovalTallyOutcome::Approved {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                })
            } else {
                Ok(ApprovalTallyOutcome::Pending {
                    approves: a_cnt,
                    rejects: r_cnt,
                    eligible: eligible_count,
                    required: eligible_count,
                })
            }
        }
    }
}

// ── Fail-closed `verify_one_way_approval_backend` over `&dyn StoreBackend` ───────────────────

const REVOKED_TAGS: &[&str] = &[
    "status:suspended",
    "role:revoked",
    "rbac:denied",
    "status:revoked",
    "revoked",
    "disabled",
    "status:disabled",
];

const STORE_MEMBERS_PAGE_LIMIT: usize = 500;
const STORE_MEMBERS_MAX_PAGES: usize = 20;

fn err_req(msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(E_APPROVAL_REQUIRED, msg.into())
}

pub(super) fn is_mutating_node_event(ev: &StoreEvent) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        || ev.kind == StoreEventKind::NodeDeleted.as_str()
        || ev.kind == StoreEventKind::NodeTagsAdded.as_str()
        || ev.kind == StoreEventKind::NodeTagsRemoved.as_str()
}

fn row_str<'a>(row: &'a RowData, col: &str) -> Option<&'a str> {
    match row.columns.get(col) {
        Some(SqlVal::Text(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn store_members_read_spec() -> TableSpec {
    TableSpec {
        name: STORE_MEMBERS_TABLE.into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn is_active_human_role(role: PolicyRole) -> bool {
    matches!(role, PolicyRole::Member | PolicyRole::Admin | PolicyRole::Owner)
}

fn role_and_active_from_tier(
    privilege: CommitPrivilege,
    provenance: Option<CommitProvenance>,
) -> (PolicyRole, bool) {
    match (privilege, provenance) {
        (CommitPrivilege::Owner, Some(CommitProvenance::Directive)) => (PolicyRole::Owner, true),
        (CommitPrivilege::Admin, Some(CommitProvenance::Request)) => (PolicyRole::Admin, true),
        (CommitPrivilege::None, Some(CommitProvenance::Request)) => (PolicyRole::Member, true),
        _ => (PolicyRole::Guest, false),
    }
}

fn node_has_tag_ci(node: &Node, tag: &str) -> bool {
    let want = tag.trim();
    !want.is_empty() && node.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(want))
}

fn node_is_deleted_or_revoked(node: &Node, extra_revoked: &[String]) -> bool {
    node.deleted
        || REVOKED_TAGS.iter().any(|t| node_has_tag_ci(node, t))
        || extra_revoked.iter().any(|t| node_has_tag_ci(node, t))
}

pub(super) fn load_voter_nodes(
    backend: &dyn StoreBackend,
    clean: &str,
) -> Result<(Option<Node>, Option<Node>), AgentCommandError> {
    let exact = backend
        .node_get(clean)
        .map_err(|e| err_req(format!("voter lookup failed: {e}")))?;
    let lc = clean.to_ascii_lowercase();
    let lower = if lc != clean {
        backend.node_get(&lc).map_err(|e| err_req(format!("voter lookup failed: {e}")))?
    } else {
        None
    };
    Ok((exact, lower))
}

pub(super) fn any_voter_node_revoked(
    exact: Option<&Node>,
    lower: Option<&Node>,
    extra_revoked: &[String],
) -> bool {
    exact.is_some_and(|n| node_is_deleted_or_revoked(n, extra_revoked))
        || lower.is_some_and(|n| node_is_deleted_or_revoked(n, extra_revoked))
}

fn load_enabled_policy_rbac(
    backend: &dyn StoreBackend,
) -> Result<Option<PolicyRbacDoc>, AgentCommandError> {
    let Some(rbac_node) = backend
        .node_get(POLICY_RBAC)
        .map_err(|e| err_req(format!("{POLICY_RBAC} lookup failed: {e}")))?
        .filter(|n| !n.deleted)
    else {
        return Ok(None);
    };
    let mut body = rbac_node.body;
    normalize_policy_rbac_body(&mut body).map_err(err_req)?;
    let rbac: PolicyRbacDoc = serde_json::from_value(body)
        .map_err(|e| err_req(format!("invalid {POLICY_RBAC}: {e}")))?;
    Ok(rbac.enabled.then_some(rbac))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VoterStatus {
    Active(PolicyRole),
    Revoked,
    Inactive,
}

pub(super) fn resolve_voter_status(
    backend: &dyn StoreBackend,
    voter: &str,
) -> Result<VoterStatus, AgentCommandError> {
    let clean = voter.trim();
    let is_def = clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL);
    if !is_human_principal(clean) || (is_def && clean != DEFAULT_HUMAN_PRINCIPAL) {
        return Ok(VoterStatus::Inactive);
    }
    let (voter_node, lower_node) = load_voter_nodes(backend, clean)?;
    if any_voter_node_revoked(voter_node.as_ref(), lower_node.as_ref(), &[]) {
        return Ok(VoterStatus::Revoked);
    }
    if let Some(auth) = resolve_store_members_caller_auth(backend, clean)
        .map_err(|e| err_req(format!("store_members lookup failed: {e}")))?
    {
        let (role, active) = role_and_active_from_tier(auth.privilege, auth.provenance);
        return Ok(if active { VoterStatus::Active(role) } else { VoterStatus::Inactive });
    }
    if let Some(rbac) = load_enabled_policy_rbac(backend)? {
        if !rbac.revoked_tags.is_empty()
            && any_voter_node_revoked(voter_node.as_ref(), lower_node.as_ref(), &rbac.revoked_tags)
        {
            return Ok(VoterStatus::Revoked);
        }
        if let Some(roster) = rbac.roster.as_ref() {
            let matches_p = |raw: &str| {
                let t = raw.trim();
                if is_def { t == DEFAULT_HUMAN_PRINCIPAL } else { t.eq_ignore_ascii_case(clean) }
            };
            return Ok(if roster.owners.iter().any(|o| matches_p(o)) {
                VoterStatus::Active(PolicyRole::Owner)
            } else if let Some(role) = roster
                .members
                .iter()
                .filter(|(k, _)| matches_p(k))
                .map(|(_, r)| *r)
                .min()
            {
                if is_active_human_role(role) {
                    VoterStatus::Active(role)
                } else {
                    VoterStatus::Inactive
                }
            } else {
                VoterStatus::Inactive
            });
        }
    }
    if !is_def {
        if let Some(n) = voter_node.as_ref() {
            if n.has_tag("role:owner") {
                return Ok(VoterStatus::Active(PolicyRole::Owner));
            }
            if n.has_tag("role:admin") {
                return Ok(VoterStatus::Active(PolicyRole::Admin));
            }
            if node_has_tag_ci(n, "role:guest") {
                return Ok(VoterStatus::Inactive);
            }
            if n.has_tag("role:member") {
                return Ok(VoterStatus::Active(PolicyRole::Member));
            }
        }
    }
    Ok(VoterStatus::Inactive)
}

fn resolve_voter_role_and_active(
    backend: &dyn StoreBackend,
    voter: &str,
) -> Result<(PolicyRole, bool), AgentCommandError> {
    Ok(match resolve_voter_status(backend, voter)? {
        VoterStatus::Active(role) => (role, true),
        VoterStatus::Revoked | VoterStatus::Inactive => (PolicyRole::Guest, false),
    })
}

fn push_active_candidate(
    backend: &dyn StoreBackend,
    clean: &str,
    extra_revoked: &[String],
    seen: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) -> Result<(), AgentCommandError> {
    let lc = clean.to_ascii_lowercase();
    if !is_human_principal(&lc)
        || (lc == DEFAULT_HUMAN_PRINCIPAL && clean != DEFAULT_HUMAN_PRINCIPAL)
        || !seen.insert(lc.clone())
    {
        return Ok(());
    }
    let (exact, lower) = load_voter_nodes(backend, clean)?;
    if any_voter_node_revoked(exact.as_ref(), lower.as_ref(), extra_revoked) {
        return Ok(());
    }
    out.push(lc);
    Ok(())
}

fn collect_store_member_candidates(
    backend: &dyn StoreBackend,
    min_role: PolicyRole,
) -> Result<Option<Vec<String>>, AgentCommandError> {
    let spec = store_members_read_spec();
    let mut cursor: Option<String> = None;
    let mut saw_any_row = false;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for _ in 0..STORE_MEMBERS_MAX_PAGES {
        let mut query = TableQuery::new()
            .order_by(OrderBy::asc("principal"))
            .limit(STORE_MEMBERS_PAGE_LIMIT);
        if let Some(ref raw_cursor) = cursor {
            query = query.filter(Filter::gt("principal", raw_cursor.as_str()));
        }
        let req = StoreRead::TableQuery { table: STORE_MEMBERS_TABLE.into(), query };
        let rows = match backend
            .try_read_table_spec(&spec, req)
            .map_err(|e| err_req(format!("store_members lookup failed: {e}")))?
        {
            None if !saw_any_row => return Ok(None),
            None => return Err(err_req("store_members table disappeared during pagination")),
            Some(StoreReadResult::TableRows(rows)) => rows,
            Some(other) => {
                return Err(err_req(format!("unexpected store_members read result: {other:?}")));
            }
        };
        if rows.is_empty() {
            return Ok(saw_any_row.then_some(out));
        }
        saw_any_row = true;
        let count = rows.len();
        let mut last_raw = None;
        for row in &rows {
            let Some(raw_p) = row_str(row, "principal") else {
                return Err(err_req("store_members row missing or non-string principal"));
            };
            let p = raw_p.trim();
            if p.is_empty() {
                return Err(err_req("store_members row has empty principal"));
            }
            last_raw = Some(raw_p);
            let (privilege, provenance) = member_tier_from_role_status(
                row_str(row, "role").unwrap_or(""),
                row_str(row, "status").unwrap_or(""),
            )
            .map_err(err_req)?;
            let (role, active) = role_and_active_from_tier(privilege, Some(provenance));
            if active && is_active_human_role(role) && role >= min_role && is_human_principal(p) {
                push_active_candidate(backend, p, &[], &mut seen, &mut out)?;
            }
        }
        let next_cursor =
            last_raw.ok_or_else(|| err_req("store_members row missing or non-string principal"))?;
        if let Some(ref prev) = cursor {
            if next_cursor <= prev.as_str() {
                return Err(err_req(format!(
                    "store_members pagination cursor did not advance past '{prev}'"
                )));
            }
        }
        if count < STORE_MEMBERS_PAGE_LIMIT {
            return Ok(Some(out));
        }
        cursor = Some(next_cursor.to_string());
    }
    Err(err_req("store_members roster exceeded maximum bounded pages"))
}

fn collect_default_candidates(
    backend: &dyn StoreBackend,
    min_role: PolicyRole,
) -> Result<Vec<String>, AgentCommandError> {
    if let Some(members_out) = collect_store_member_candidates(backend, min_role)? {
        return Ok(members_out);
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    if let Some(rbac) = load_enabled_policy_rbac(backend)? {
        if let Some(roster) = rbac.roster.as_ref() {
            for o in &roster.owners {
                push_active_candidate(backend, o.trim(), &rbac.revoked_tags, &mut seen, &mut out)?;
            }
            let mut member_roles: BTreeMap<String, (PolicyRole, &str)> = BTreeMap::new();
            for (m, &r) in &roster.members {
                let clean = m.trim();
                if clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                    && clean != DEFAULT_HUMAN_PRINCIPAL
                {
                    continue;
                }
                member_roles
                    .entry(clean.to_ascii_lowercase())
                    .and_modify(|(cur, _)| *cur = (*cur).min(r))
                    .or_insert((r, clean));
            }
            for (role, clean) in member_roles.into_values() {
                if is_active_human_role(role) && role >= min_role {
                    push_active_candidate(
                        backend,
                        clean,
                        &rbac.revoked_tags,
                        &mut seen,
                        &mut out,
                    )?;
                }
            }
        }
    }
    Ok(out)
}

pub(super) fn query_all_target_events(
    backend: &dyn StoreBackend,
    target_id: &str,
) -> Result<Vec<StoreEvent>, AgentCommandError> {
    const PAGE_LIMIT: usize = 500;
    const MAX_PAGES: usize = 20;
    let mut out = Vec::new();
    let mut since_seq = 0u64;
    for _ in 0..MAX_PAGES {
        let q = EventQuery {
            since_seq,
            any_of: vec![EventFilter {
                targets: vec![target_id.to_string()],
                ..Default::default()
            }],
            limit: Some(PAGE_LIMIT),
            ..Default::default()
        };
        let batch = backend.events_query(q).map_err(|e| {
            AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval event lookup failed: {e}"),
            )
        })?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            if last.seq <= since_seq {
                return Err(err_req(format!(
                    "approval event pagination cursor for '{target_id}' did not advance past {since_seq}"
                )));
            }
            since_seq = last.seq;
        }
        out.extend(batch);
        if count < PAGE_LIMIT {
            return Ok(out);
        }
    }
    Err(AgentCommandError::new(
        E_APPROVAL_REQUIRED,
        format!("approval event history for '{target_id}' exceeded maximum bounded pages"),
    ))
}

fn is_pre_claim_event(ev: &StoreEvent, pre_claim_version: u64) -> bool {
    match ev.payload.get("version").and_then(Value::as_u64) {
        Some(v) => v <= pre_claim_version,
        None => true,
    }
}

fn verify_command_pre_claim_provenance(
    backend: &dyn StoreBackend,
    cmd: &AgentCommandNode,
    expected_human_owner: Option<&str>,
) -> Result<(), AgentCommandError> {
    let events = query_all_target_events(backend, &cmd.id)?;
    let mutating: Vec<&StoreEvent> = events
        .iter()
        .filter(|ev| is_mutating_node_event(ev) && is_pre_claim_event(ev, cmd.version))
        .collect();
    if mutating.is_empty() {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("one_way command '{}' lacks server-stamped commit provenance", cmd.id),
        ));
    }
    if let Some(human) = expected_human_owner {
        if cmd.version != 1 {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "inline human one_way command '{}' has version {} != 1 (tampered before claim)",
                    cmd.id, cmd.version
                ),
            ));
        }
        let has_put = mutating.iter().any(|ev| {
            ev.kind == StoreEventKind::NodePut.as_str()
                && ev.actor == human
                && ev.payload.get("version").and_then(Value::as_u64) == Some(1)
        });
        if !has_put {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("inline human one_way command '{}' was not authored by '{}'", cmd.id, human),
            ));
        }
        if mutating.iter().any(|ev| ev.actor != human) {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "inline human one_way command '{}' has non-human/unexpected mutation before claim",
                    cmd.id
                ),
            ));
        }
    } else if is_human_principal(&cmd.owner) {
        if cmd.version != 1 {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "human-owned one_way command '{}' has version {} != 1 (tampered before claim)",
                    cmd.id, cmd.version
                ),
            ));
        }
        if mutating.iter().any(|ev| ev.actor != cmd.owner) {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "human-owned one_way command '{}' has non-owner mutation before claim",
                    cmd.id
                ),
            ));
        }
    } else if mutating.iter().any(|ev| ev.actor != cmd.owner && !is_human_principal(&ev.actor)) {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!(
                "one_way command '{}' was mutated by third-party agent before claim",
                cmd.id
            ),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PinnedApprovalChecks {
    pub(super) min_role_floor: PolicyRole,
}

fn require_min_approver_role_floor(
    lookup_id: &str,
    body: &Value,
    policy: &ApprovalPolicy,
    floor: PolicyRole,
) -> Result<(), AgentCommandError> {
    if policy.min_approver_role < floor {
        return Err(err_req(format!(
            "approval node '{lookup_id}' min_approver_role '{}' must be at least '{}'",
            policy.min_approver_role.as_str(),
            floor.as_str()
        )));
    }
    // Check both raw fields because `ApprovalPolicy::from_node_body` lets
    // `approval_policy.min_approver_role` shadow a top-level `min_approver_role`.
    for raw in [
        body.get("min_approver_role"),
        body.pointer("/approval_policy/min_approver_role"),
    ]
    .into_iter()
    .flatten()
    .filter(|v| !v.is_null())
    {
        let role_str = raw.as_str().ok_or_else(|| {
            err_req(format!(
                "approval node '{lookup_id}' min_approver_role must be a string"
            ))
        })?;
        let role = PolicyRole::parse(role_str).map_err(|e| {
            err_req(format!(
                "approval node '{lookup_id}' invalid min_approver_role: {e}"
            ))
        })?;
        if role < floor {
            return Err(err_req(format!(
                "approval node '{lookup_id}' min_approver_role '{}' must be at least '{}'",
                role.as_str(),
                floor.as_str()
            )));
        }
    }
    Ok(())
}

/// Fail-closed verification of server-stamped human approval and pre-claim provenance for
/// `door == one_way` [`AgentCommandNode`] execution over any [`StoreBackend`].
pub fn verify_one_way_approval_backend(
    backend: &dyn StoreBackend,
    cmd: &AgentCommandNode,
    server_now_ms: i64,
) -> Result<(), AgentCommandError> {
    verify_one_way_approval_inner(backend, cmd, server_now_ms, None).map(|_| ())
}

/// Shared single-read implementation for [`verify_one_way_approval_backend`] and
/// `verify_pinned_one_way_approval`. Returns the trimmed `approved_by` principal.
pub(super) fn verify_one_way_approval_inner(
    backend: &dyn StoreBackend,
    cmd: &AgentCommandNode,
    server_now_ms: i64,
    pinned: Option<PinnedApprovalChecks>,
) -> Result<String, AgentCommandError> {
    let Some(ref appr) = cmd.approval else {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!(
                "one_way command '{}' (op '{}') requires verified human approval",
                cmd.id, cmd.op
            ),
        ));
    };
    let ref_id = appr.approval_ref.trim();
    let approved_by = appr.approved_by.trim();
    if ref_id.is_empty() || ref_id.chars().any(char::is_control) {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("one_way command '{}' has invalid approval_ref", cmd.id),
        ));
    }
    if !is_human_principal(approved_by) {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!(
                "one_way command '{}' approved_by '{}' must be canonical human:* principal",
                cmd.id, approved_by
            ),
        ));
    }

    let owner_is_human = is_human_principal(&cmd.owner);
    let ref_is_store_node = ref_id.starts_with("inbox:")
        || ref_id.starts_with("approval:")
        || ref_id.starts_with("node:");
    let lookup_id = ref_id.strip_prefix("node:").unwrap_or(ref_id);
    let ref_node = backend
        .node_get(lookup_id)
        .map_err(|e| AgentCommandError::new(E_APPROVAL_REQUIRED, format!("approval lookup failed: {e}")))?;
    let roster_summary = inspect_sovereign_roster(backend)
        .map_err(|e| err_req(format!("roster lookup failed: {e}")))?;
    let is_shared = match roster_summary {
        SovereignRosterSummary::Multiple => true,
        SovereignRosterSummary::Solo { .. } => false,
        SovereignRosterSummary::Empty => load_enabled_policy_rbac(backend)?
            .and_then(|r| r.roster)
            .is_some_and(|r| r.is_shared()),
    };

    let Some(anode) = ref_node else {
        if ref_is_store_node {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "one_way command '{}' missing referenced approval node '{}'",
                    cmd.id, lookup_id
                ),
            ));
        }
        if !owner_is_human {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "one_way command '{}' owned by '{}' requires live human approval node '{}'",
                    cmd.id, cmd.owner, lookup_id
                ),
            ));
        }
        if cmd.owner != approved_by {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!(
                    "inline human one_way command '{}' owner '{}' != approved_by '{}'",
                    cmd.id, cmd.owner, approved_by
                ),
            ));
        }
        let required_role =
            pinned.map_or(PolicyRole::Owner, |p| p.min_role_floor.max(PolicyRole::Owner));
        let (voter_role, voter_active) = resolve_voter_role_and_active(backend, approved_by)?;
        if !voter_active || voter_role < required_role {
            return Err(err_req(format!(
                "approver '{approved_by}' is revoked or lacks role {}",
                required_role.as_str()
            )));
        }
        verify_command_pre_claim_provenance(backend, cmd, Some(approved_by))?;
        return Ok(approved_by.to_string());
    };

    if anode.deleted {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("approval node '{lookup_id}' is deleted"),
        ));
    }
    for bad_tag in [
        "status:rejected",
        "status:denied",
        "status:cancelled",
        "status:expired",
        "status:pending",
    ] {
        if anode.has_tag(bad_tag) {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' is '{bad_tag}'"),
            ));
        }
    }

    let verdict = anode
        .body
        .get("verdict")
        .or_else(|| anode.body.get("decision"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if let Some(ref v) = verdict {
        if matches!(v.as_str(), "deny" | "denied" | "reject" | "rejected" | "cancel") {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' has negative verdict '{v}'"),
            ));
        }
    }

    let is_approval_node = anode.has_tag("approval") && anode.has_tag("status:approved");
    let has_positive_verdict = verdict
        .as_deref()
        .is_some_and(|v| matches!(v, "approve" | "approved" | "allow" | "allowed"));
    let is_resolved_inbox =
        anode.has_tag("inbox") && anode.has_tag("status:resolved") && has_positive_verdict;

    if !is_approval_node && !is_resolved_inbox {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!(
                "approval node '{lookup_id}' lacks positive approval tags/verdict (must be approval+status:approved or inbox+status:resolved with positive verdict)"
            ),
        ));
    }

    let Some(target_cmd) = anode
        .body
        .get("command_id")
        .or_else(|| anode.body.get("cmd_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("approval node '{lookup_id}' is missing mandatory command_id"),
        ));
    };
    if target_cmd != cmd.id {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("approval node '{lookup_id}' targets '{target_cmd}', not '{}'", cmd.id),
        ));
    }

    if let Some(op_val) = anode.body.get("op") {
        let Some(op_s) = op_val.as_str().map(str::trim) else {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' has non-string op"),
            ));
        };
        if pinned.is_some() && op_s.is_empty() {
            return Err(err_req(format!(
                "approval node '{lookup_id}' must pin op '{}'",
                cmd.op
            )));
        }
        if op_s != cmd.op {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' op '{op_s}' != '{}'", cmd.op),
            ));
        }
    } else if pinned.is_some() {
        return Err(err_req(format!(
            "approval node '{lookup_id}' must pin op '{}'",
            cmd.op
        )));
    }

    if let Some(exp_val) = anode.body.get("expires_at_ms") {
        let Some(exp_ms) = exp_val.as_i64() else {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' has non-integer expires_at_ms"),
            ));
        };
        if exp_ms <= server_now_ms {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' expired ({exp_ms} <= {server_now_ms})"),
            ));
        }
    }

    let actual_sha = sha256_hex_json(&cmd.params);
    if let Some(psha_val) = anode.body.get("params_sha256") {
        let Some(psha) = psha_val.as_str().map(str::trim) else {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' has non-string params_sha256"),
            ));
        };
        if pinned.is_some() && psha.is_empty() {
            return Err(err_req(format!(
                "approval node '{lookup_id}' missing mandatory params_sha256 pin"
            )));
        }
        if !psha.eq_ignore_ascii_case(&actual_sha) {
            return Err(AgentCommandError::new(
                E_APPROVAL_REQUIRED,
                format!("approval node '{lookup_id}' params_sha256 mismatch"),
            ));
        }
    } else if pinned.is_some() {
        return Err(err_req(format!(
            "approval node '{lookup_id}' missing mandatory params_sha256 pin"
        )));
    }

    let (policy, _) = ApprovalPolicy::from_node_body(&anode.body, PolicyRole::Owner)
        .map_err(|e| err_req(format!("approval node '{lookup_id}' invalid approval_policy: {e}")))?;
    if let Some(checks) = pinned {
        require_min_approver_role_floor(lookup_id, &anode.body, &policy, checks.min_role_floor)?;
    }
    if let Some(ref pol_op) = policy.op {
        if pol_op.trim() != cmd.op {
            return Err(err_req(format!(
                "approval node '{lookup_id}' policy.op '{pol_op}' != '{}'",
                cmd.op
            )));
        }
    }
    if let Some(ref pol_sha) = policy.params_sha256 {
        if !pol_sha.trim().eq_ignore_ascii_case(&actual_sha) {
            return Err(err_req(format!(
                "approval node '{lookup_id}' policy.params_sha256 mismatch"
            )));
        }
    }

    let proposer = policy
        .proposed_by
        .as_deref()
        .or_else(|| is_agent_principal(&cmd.owner).then_some(cmd.owner.as_str()))
        .or_else(|| is_agent_principal(&anode.owner).then_some(anode.owner.as_str()));
    let resolved_ctrl = match proposer {
        Some(p) if is_agent_principal(p) || owned_agent_namespace_owner(p).is_some() => {
            effective_controller_backend(backend, p)
                .map_err(|e| err_req(format!("controller lookup failed: {e}")))?
        }
        _ => None,
    };
    if let (Some(ref rc), Some(ref pc)) = (&resolved_ctrl, &policy.proposed_controller) {
        if !rc.eq_ignore_ascii_case(pc.trim()) {
            return Err(err_req(format!(
                "approval node '{lookup_id}' proposed_controller '{pc}' != effective controller '{rc}'"
            )));
        }
    }
    let proposed_ctrl = resolved_ctrl.or_else(|| {
        policy
            .proposed_controller
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    });

    let dst_str = Handle::Node(lookup_id.to_string()).as_str();
    let has_vote_edges = backend
        .edge_list_kind(None, Some(&dst_str), None)
        .map_err(|e| err_req(format!("approval edge lookup failed: {e}")))?
        .iter()
        .any(|e| {
            e.kind == ApprovalVerdict::Approve.edge_kind()
                || e.kind == ApprovalVerdict::Reject.edge_kind()
        });
    let uses_vote_nodes = anode.body.get("approval_policy").is_some_and(|v| !v.is_null())
        || anode.body.get("rule").is_some_and(|v| !v.is_null())
        || anode.body.get("candidate_approvers").is_some_and(|v| !v.is_null())
        || has_vote_edges;
    if uses_vote_nodes {
        let candidates = if !policy.candidate_approvers.is_empty() {
            policy.candidate_approvers.clone()
        } else {
            collect_default_candidates(backend, policy.min_approver_role)?
        };
        let effective_eligible =
            compute_effective_eligible(&candidates, proposed_ctrl.as_deref(), is_shared);
        let req_non_empty = is_shared
            || !candidates.is_empty()
            || proposed_ctrl.is_some()
            || policy.rule != ApprovalRule::First
            || policy.quorum_count.unwrap_or(1) > 1;
        if req_non_empty && effective_eligible.is_empty() {
            return Err(err_req(
                "no independent eligible approver after controller self-approval veto",
            ));
        }
        verify_quorum_vote_nodes(QuorumVoteCheckCtx {
            backend,
            cmd,
            anode: &anode,
            lookup_id,
            approved_by,
            actual_sha: &actual_sha,
            policy: &policy,
            effective_eligible: &effective_eligible,
            proposed_ctrl: proposed_ctrl.as_deref(),
            is_shared,
            req_non_empty,
            verify_approved_by_role: pinned.is_some(),
        })?;
        verify_command_pre_claim_provenance(backend, cmd, None)?;
        return Ok(approved_by.to_string());
    }

    let req_quorum = policy.quorum_count.unwrap_or(1).max(1);
    if is_shared && proposed_ctrl.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(approved_by)) {
        return Err(err_req(format!(
            "no independent eligible approver after controller self-approval veto ('{approved_by}')"
        )));
    }
    let (voter_role, voter_active) = resolve_voter_role_and_active(backend, approved_by)?;
    if !voter_active || voter_role < policy.min_approver_role {
        return Err(err_req(format!(
            "approver '{approved_by}' is revoked or lacks role {}",
            policy.min_approver_role.as_str()
        )));
    }
    if req_quorum == 1 && is_approval_node && !anode.owner.eq_ignore_ascii_case(approved_by) {
        return Err(err_req(format!(
            "approval node '{lookup_id}' owner '{}' != approved_by '{approved_by}'",
            anode.owner
        )));
    }

    let events = query_all_target_events(backend, lookup_id)?;
    let mutating: Vec<&StoreEvent> =
        events.iter().filter(|ev| is_mutating_node_event(ev)).collect();
    if mutating.is_empty() {
        return Err(err_req(format!(
            "approval node '{lookup_id}' lacks server-stamped commit events"
        )));
    }
    if req_quorum > 1 {
        let mut allowed_voters: BTreeSet<String> = BTreeSet::new();
        allowed_voters.insert(approved_by.to_ascii_lowercase());
        if let Some(arr) = anode.body.get("approvals").and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| is_human_principal(s)) {
                    allowed_voters.insert(s.to_ascii_lowercase());
                }
            }
        }
        let mut verified_voters: BTreeSet<String> = BTreeSet::new();
        for ev in &mutating {
            let raw_actor = ev.actor.trim();
            let actor = raw_actor.to_ascii_lowercase();
            if !is_human_principal(raw_actor) || !allowed_voters.contains(&actor) {
                return Err(err_req(format!(
                    "approval node '{lookup_id}' has unexpected/tampered mutation event by '{}'",
                    ev.actor
                )));
            }
            if is_shared && proposed_ctrl.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&actor)) {
                return Err(err_req(format!(
                    "controller self-approval veto for '{actor}' on '{lookup_id}'"
                )));
            }
            let (r, act) = resolve_voter_role_and_active(backend, raw_actor)?;
            if !act || r < policy.min_approver_role {
                return Err(err_req(format!(
                    "approver '{actor}' is revoked or lacks role {}",
                    policy.min_approver_role.as_str()
                )));
            }
            verified_voters.insert(actor);
        }
        if verified_voters.len() < req_quorum {
            return Err(err_req(format!(
                "approval node '{lookup_id}' has {}/{req_quorum} verified human events",
                verified_voters.len()
            )));
        }
        if !verified_voters.contains(&approved_by.to_ascii_lowercase()) {
            return Err(err_req(format!(
                "approval node '{lookup_id}' has no server-stamped event authored by '{approved_by}'"
            )));
        }
        verify_command_pre_claim_provenance(backend, cmd, None)?;
        return Ok(approved_by.to_string());
    }

    let Some(last_human_seq) = mutating
        .iter()
        .filter(|ev| ev.actor.eq_ignore_ascii_case(approved_by))
        .map(|ev| ev.seq)
        .max()
    else {
        return Err(err_req(format!(
            "approval node '{lookup_id}' has no server-stamped event authored by '{approved_by}'"
        )));
    };
    if is_approval_node && mutating.iter().any(|ev| !ev.actor.eq_ignore_ascii_case(approved_by)) {
        return Err(err_req(format!(
            "approval node '{lookup_id}' has unexpected/tampered mutation event"
        )));
    }
    if mutating
        .iter()
        .any(|ev| ev.seq > last_human_seq && !ev.actor.eq_ignore_ascii_case(approved_by))
    {
        return Err(err_req(format!(
            "approval node '{lookup_id}' was mutated after '{approved_by}' approval"
        )));
    }

    verify_command_pre_claim_provenance(backend, cmd, None)?;
    Ok(approved_by.to_string())
}

struct QuorumVoteCheckCtx<'a> {
    backend: &'a dyn StoreBackend,
    cmd: &'a AgentCommandNode,
    anode: &'a Node,
    lookup_id: &'a str,
    approved_by: &'a str,
    actual_sha: &'a str,
    policy: &'a ApprovalPolicy,
    effective_eligible: &'a [String],
    proposed_ctrl: Option<&'a str>,
    is_shared: bool,
    req_non_empty: bool,
    verify_approved_by_role: bool,
}

fn verify_quorum_vote_nodes(q: QuorumVoteCheckCtx<'_>) -> Result<(), AgentCommandError> {
    let QuorumVoteCheckCtx {
        backend,
        cmd,
        anode,
        lookup_id,
        approved_by,
        actual_sha,
        policy,
        effective_eligible,
        proposed_ctrl,
        is_shared,
        req_non_empty,
        verify_approved_by_role,
    } = q;
    if !is_human_principal(&anode.owner) && !anode.has_tag("inbox") {
        return Err(err_req(format!(
            "approval node '{lookup_id}' must be human-owned or an inbox node"
        )));
    }
    let dst_handle = Handle::Node(lookup_id.to_string());
    let dst_str = dst_handle.as_str();
    let mut voters: BTreeSet<String> = effective_eligible.iter().cloned().collect();
    let incoming = backend
        .edge_list_kind(None, Some(&dst_str), None)
        .map_err(|e| err_req(format!("approval edge lookup failed: {e}")))?;
    for edge in &incoming {
        if edge.kind == ApprovalVerdict::Approve.edge_kind()
            || edge.kind == ApprovalVerdict::Reject.edge_kind()
        {
            let s = edge.src.trim().to_ascii_lowercase();
            if is_human_principal(&s) {
                voters.insert(s);
            }
        }
    }

    let edge_events = query_all_target_events(backend, &dst_str)?;
    let mut approves = Vec::new();
    let mut rejects = Vec::new();
    let mut approved_by_exact_owner_verified = false;

    for voter in voters {
        if is_shared && proposed_ctrl.is_some_and(|c| c.eq_ignore_ascii_case(&voter)) {
            continue;
        }
        if !effective_eligible.is_empty()
            && !effective_eligible.iter().any(|e| e.eq_ignore_ascii_case(&voter))
        {
            continue;
        }
        let vote_id = approval_vote_node_id(lookup_id, &voter);
        let Some(vn) = backend
            .node_get(&vote_id)
            .map_err(|e| err_req(format!("vote node '{vote_id}' lookup failed: {e}")))?
        else {
            continue;
        };
        if vn.deleted || !vn.has_tag("approval_vote") {
            continue;
        }
        let has_app = vn.has_tag(ApprovalVerdict::Approve.tag_str());
        let has_rej = vn.has_tag(ApprovalVerdict::Reject.tag_str());
        if has_app == has_rej {
            return Err(err_req(format!(
                "vote node '{vote_id}' must carry exactly one verdict:* tag"
            )));
        }
        let verdict = if has_app { ApprovalVerdict::Approve } else { ApprovalVerdict::Reject };
        if !vn.owner.trim().eq_ignore_ascii_case(&voter) {
            return Err(err_req(format!(
                "vote node '{vote_id}' owner '{}' != '{voter}'",
                vn.owner
            )));
        }
        let body: ApprovalVoteBody = serde_json::from_value(vn.body.clone())
            .map_err(|e| err_req(format!("invalid ApprovalVoteNode '{vote_id}': {e}")))?;
        if body.approval_id.trim() != lookup_id
            || !body.voter.trim().eq_ignore_ascii_case(&voter)
            || body.verdict != verdict
        {
            return Err(err_req(format!(
                "vote node '{vote_id}' approval_id/voter/verdict mismatch"
            )));
        }
        if body.op.trim() != cmd.op || !body.params_sha256.trim().eq_ignore_ascii_case(actual_sha) {
            return Err(err_req(format!("vote node '{vote_id}' op/params_sha256 mismatch")));
        }
        let (role, active) = resolve_voter_role_and_active(backend, vn.owner.trim())?;
        if !active || role < policy.min_approver_role {
            return Err(err_req(format!(
                "voter '{voter}' on '{vote_id}' is inactive or lacks role {}",
                policy.min_approver_role.as_str()
            )));
        }
        let vote_evs = query_all_target_events(backend, &vote_id)?;
        let mutating_vote: Vec<_> =
            vote_evs.iter().filter(|ev| is_mutating_node_event(ev)).collect();
        if mutating_vote.is_empty()
            || !mutating_vote.iter().all(|ev| ev.actor.eq_ignore_ascii_case(&voter))
        {
            return Err(err_req(format!(
                "vote node '{vote_id}' lacks uncompromised server-stamped provenance for '{voter}'"
            )));
        }
        let exp_edge = verdict.edge_kind();
        let opp_edge = match verdict {
            ApprovalVerdict::Approve => ApprovalVerdict::Reject.edge_kind(),
            ApprovalVerdict::Reject => ApprovalVerdict::Approve.edge_kind(),
        };
        let has_edge =
            incoming.iter().any(|e| e.src.eq_ignore_ascii_case(&voter) && e.kind == exp_edge);
        let has_opp =
            incoming.iter().any(|e| e.src.eq_ignore_ascii_case(&voter) && e.kind == opp_edge);
        if !has_edge || has_opp {
            return Err(err_req(format!(
                "vote node '{vote_id}' lacks matching '{exp_edge}' edge for '{voter}'"
            )));
        }
        let has_edge_ev = edge_events.iter().any(|ev| {
            ev.kind == StoreEventKind::EdgePut.as_str()
                && ev.actor.eq_ignore_ascii_case(&voter)
                && ev.payload.get("kind").and_then(Value::as_str) == Some(exp_edge)
        });
        if !has_edge_ev {
            return Err(err_req(format!(
                "vote '{vote_id}' edge '{exp_edge}' lacks server-stamped EdgePut event for '{voter}'"
            )));
        }
        match verdict {
            ApprovalVerdict::Approve => {
                if vn.owner.trim() == approved_by {
                    approved_by_exact_owner_verified = true;
                }
                approves.push(voter);
            }
            ApprovalVerdict::Reject => rejects.push(voter),
        }
    }

    match evaluate_approval_tally(policy, effective_eligible, &approves, &rejects, req_non_empty)
        .map_err(err_req)?
    {
        ApprovalTallyOutcome::Approved { .. } => {
            let is_non_canonical_default =
                approved_by.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                    && approved_by != DEFAULT_HUMAN_PRINCIPAL;
            if is_non_canonical_default
                || !approves.iter().any(|v| v.eq_ignore_ascii_case(approved_by))
            {
                return Err(err_req(format!(
                    "approval node '{lookup_id}' has no verified approve vote by '{approved_by}'"
                )));
            }
            if verify_approved_by_role && !approved_by_exact_owner_verified {
                let (role, active) = resolve_voter_role_and_active(backend, approved_by)?;
                if !active || role < policy.min_approver_role {
                    return Err(err_req(format!(
                        "approver '{approved_by}' is revoked or lacks role {}",
                        policy.min_approver_role.as_str()
                    )));
                }
            }
            Ok(())
        }
        ApprovalTallyOutcome::Pending { approves, required, .. } => Err(err_req(format!(
            "approval node '{lookup_id}' has {approves}/{required} verified votes"
        ))),
        ApprovalTallyOutcome::Rejected { reason, .. } => {
            Err(err_req(format!("approval node '{lookup_id}' rejected: {reason}")))
        }
    }
}

/// Pure [`OneWayApprovalVerifier`] delegating to [`verify_one_way_approval_backend`] via
/// [`super::helpers::resolve_command_backend`].
#[derive(Debug, Clone, Copy, Default)]
pub struct BackendOneWayApprovalVerifier;

impl OneWayApprovalVerifier for BackendOneWayApprovalVerifier {
    fn verify_one_way_approval(
        &self,
        store: &Arc<dyn StoreBackend>,
        cmd: &AgentCommandNode,
        server_now_ms: i64,
    ) -> Result<(), AgentCommandError> {
        let resolved = super::helpers::resolve_command_backend(store);
        verify_one_way_approval_backend(resolved.as_ref(), cmd, server_now_ms)
    }
}
