//! Pure declarative `policy:*` document schemas (`policy:protected_writes`, `policy:rbac`,
//! `policy:graph_schema`, `policy:table_rules`, `policy:tag_rules`, `policy:node_rules`,
//! `policy:edge_rules`, `policy:state_machine`).
//!
//! Runtime policy compilation (`CompiledPolicyBundle`, `CompiledRegex`) lives
//! outside `core/` in `state/store`.

use super::orm::{EdgeSchema, FieldType, NodeKind, NodeSchema, SqlVal};
use super::wire::{is_human_principal, CommitProvenance, DEFAULT_HUMAN_PRINCIPAL};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub const POLICY_ID_PREFIX: &str = "policy:";
pub const POLICY_PROTECTED_WRITES: &str = "policy:protected_writes";
pub const POLICY_RBAC: &str = "policy:rbac";
pub const POLICY_GRAPH_SCHEMA: &str = "policy:graph_schema";
pub const POLICY_TABLE_RULES: &str = "policy:table_rules";
pub const POLICY_TAG_RULES: &str = "policy:tag_rules";
pub const POLICY_NODE_RULES: &str = "policy:node_rules";
pub const POLICY_EDGE_RULES: &str = "policy:edge_rules";
pub const POLICY_STATE_MACHINE: &str = "policy:state_machine";

pub const ALL_POLICY_NODE_IDS: [&str; 8] = [
    POLICY_PROTECTED_WRITES,
    POLICY_RBAC,
    POLICY_GRAPH_SCHEMA,
    POLICY_TABLE_RULES,
    POLICY_TAG_RULES,
    POLICY_NODE_RULES,
    POLICY_EDGE_RULES,
    POLICY_STATE_MACHINE,
];

pub fn is_policy_node_id(id: &str) -> bool {
    id.trim().starts_with(POLICY_ID_PREFIX)
}

pub fn is_declarative_policy_node_id(id: &str) -> bool {
    ALL_POLICY_NODE_IDS.contains(&id.trim())
}

fn default_true() -> bool {
    true
}

fn default_one() -> usize {
    1
}

fn default_max_bfs_depth() -> usize {
    64
}

fn default_max_bfs_visited() -> usize {
    2048
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyRole {
    Guest,
    Agent,
    Member,
    Admin,
    Owner,
}

impl PolicyRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::Agent => "agent",
            Self::Member => "member",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "guest" => Ok(Self::Guest),
            "agent" => Ok(Self::Agent),
            "member" => Ok(Self::Member),
            "admin" => Ok(Self::Admin),
            "owner" => Ok(Self::Owner),
            other => Err(format!("invalid policy role '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyProvenance {
    UntrustedData,
    Request,
    Directive,
}

impl From<PolicyProvenance> for CommitProvenance {
    fn from(p: PolicyProvenance) -> Self {
        match p {
            PolicyProvenance::UntrustedData => CommitProvenance::UntrustedData,
            PolicyProvenance::Request => CommitProvenance::Request,
            PolicyProvenance::Directive => CommitProvenance::Directive,
        }
    }
}

impl From<CommitProvenance> for PolicyProvenance {
    fn from(p: CommitProvenance) -> Self {
        match p {
            CommitProvenance::UntrustedData => PolicyProvenance::UntrustedData,
            CommitProvenance::Request => PolicyProvenance::Request,
            CommitProvenance::Directive => PolicyProvenance::Directive,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProtectedWritesRules {
    pub protected_node_tags: BTreeSet<String>,
    pub protected_node_id_prefixes: Vec<String>,
    pub protected_tag_prefixes: Vec<String>,
    pub human_only_tables: BTreeSet<String>,
    pub self_pk_tables: BTreeSet<String>,
    pub caller_subject_edge_kinds: BTreeSet<String>,
    pub non_delegable_tags: BTreeSet<String>,
    pub delegable_tag_prefixes: Vec<String>,
    pub mutable_tag_prefixes: Vec<String>,
    /// Non-protected tag prefixes that the internal privileged `"store"` principal (in addition to
    /// `human:*`, never `agent:*`) may remove even when originally sourced by `human:*`.
    pub store_mutable_tag_prefixes: Vec<String>,
    pub self_target_event_prefixes: Vec<String>,
}

impl ProtectedWritesRules {
    pub fn extend(&mut self, other: Self) {
        self.protected_node_tags.extend(other.protected_node_tags);
        super::wire::extend_unique(
            &mut self.protected_node_id_prefixes,
            other.protected_node_id_prefixes,
        );
        super::wire::extend_unique(&mut self.protected_tag_prefixes, other.protected_tag_prefixes);
        self.human_only_tables.extend(other.human_only_tables);
        self.self_pk_tables.extend(other.self_pk_tables);
        self.caller_subject_edge_kinds.extend(other.caller_subject_edge_kinds);
        self.non_delegable_tags.extend(other.non_delegable_tags);
        super::wire::extend_unique(&mut self.delegable_tag_prefixes, other.delegable_tag_prefixes);
        super::wire::extend_unique(&mut self.mutable_tag_prefixes, other.mutable_tag_prefixes);
        super::wire::extend_unique(
            &mut self.store_mutable_tag_prefixes,
            other.store_mutable_tag_prefixes,
        );
        super::wire::extend_unique(
            &mut self.self_target_event_prefixes,
            other.self_target_event_prefixes,
        );
    }
}

// ---------------------------------------------------------------------------
// 1. policy:protected_writes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyProtectedWritesDoc {
    pub replace_defaults: bool,
    pub enforce_leases: bool,
    pub protected_node_tags: BTreeSet<String>,
    pub protected_node_id_prefixes: Vec<String>,
    pub protected_tag_prefixes: Vec<String>,
    pub human_only_tables: BTreeSet<String>,
    pub self_pk_tables: BTreeSet<String>,
    pub caller_subject_edge_kinds: BTreeSet<String>,
    pub non_delegable_tags: BTreeSet<String>,
    pub delegable_tag_prefixes: Vec<String>,
    pub mutable_tag_prefixes: Vec<String>,
    pub store_mutable_tag_prefixes: Vec<String>,
    pub self_target_event_prefixes: Vec<String>,
    pub isolated_edge_kinds: BTreeSet<String>,
}

impl PolicyProtectedWritesDoc {
    pub fn into_rules(&self) -> ProtectedWritesRules {
        ProtectedWritesRules {
            protected_node_tags: self.protected_node_tags.clone(),
            protected_node_id_prefixes: self.protected_node_id_prefixes.clone(),
            protected_tag_prefixes: self.protected_tag_prefixes.clone(),
            human_only_tables: self.human_only_tables.clone(),
            self_pk_tables: self.self_pk_tables.clone(),
            caller_subject_edge_kinds: self.caller_subject_edge_kinds.clone(),
            non_delegable_tags: self.non_delegable_tags.clone(),
            delegable_tag_prefixes: self.delegable_tag_prefixes.clone(),
            mutable_tag_prefixes: self.mutable_tag_prefixes.clone(),
            store_mutable_tag_prefixes: self.store_mutable_tag_prefixes.clone(),
            self_target_event_prefixes: self.self_target_event_prefixes.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// 2. policy:rbac
// ---------------------------------------------------------------------------

/// Uniform Store membership roster (`N = 0`, `N = 1`, `N > 1`; ADR 0001 §4.1).
///
/// Keyed by canonical principal strings (`human:<id>` / `agent:<id>`) and
/// [`PolicyRole`] until Phase 2 introduces `ActorId` and `ActorCeiling`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreRoster {
    /// Invariant: `owners ∩ members.keys() == ∅` (rejected on overlap by [`Self::validate`]).
    #[serde(default)]
    pub owners: BTreeSet<String>,
    #[serde(default)]
    pub members: BTreeMap<String, PolicyRole>,
}

impl StoreRoster {
    /// Constructs a solo (`N = 1`) roster with a single owner and no additional members.
    pub fn solo(owner: impl Into<String>) -> Self {
        let mut owners = BTreeSet::new();
        owners.insert(owner.into().trim().to_string());
        Self { owners, members: BTreeMap::new() }
    }

    /// Constructs a roster from `owners` and `members`, trimming and dropping empty keys.
    pub fn new<I, S>(owners: I, members: BTreeMap<String, PolicyRole>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let owners = owners
            .into_iter()
            .map(|s| s.into().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut norm_members: BTreeMap<String, PolicyRole> = BTreeMap::new();
        for (k, v) in members {
            let clean = k.trim();
            if !clean.is_empty() {
                norm_members
                    .entry(clean.to_string())
                    .and_modify(|cur| *cur = (*cur).min(v))
                    .or_insert(v);
            }
        }
        Self { owners, members: norm_members }
    }

    /// Returns `true` when both `owners` and `members` are empty.
    pub fn is_empty(&self) -> bool {
        self.owners.is_empty() && self.members.is_empty()
    }

    /// Returns the total number of distinct configured principals (`owners ∪ members`).
    pub fn sovereign_count(&self) -> usize {
        self.owners
            .iter()
            .chain(self.members.keys())
            .map(|p| p.trim().to_ascii_lowercase())
            .filter(|p| !p.is_empty())
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// Returns `true` when the roster contains more than one distinct principal (`S > 1`).
    pub fn is_shared(&self) -> bool {
        self.sovereign_count() > 1
    }

    /// Validates that every principal key is non-empty and `owners ∩ members.keys() == ∅`
    /// (compared trimmed, ASCII case-insensitively).
    pub fn validate(&self) -> Result<(), String> {
        let mut owner_keys = BTreeSet::new();
        for owner in &self.owners {
            let clean = owner.trim();
            if clean.is_empty() {
                return Err("policy:rbac roster owner must be non-empty".into());
            }
            owner_keys.insert(clean.to_ascii_lowercase());
        }
        for member in self.members.keys() {
            let clean = member.trim();
            if clean.is_empty() {
                return Err("policy:rbac roster member must be non-empty".into());
            }
            if owner_keys.contains(&clean.to_ascii_lowercase()) {
                return Err(format!(
                    "policy:rbac roster principal '{clean}' cannot appear in both owners and members"
                ));
            }
        }
        Ok(())
    }

    /// Returns `true` when `principal` matches an entry in `owners` (trimmed, exact case).
    pub fn is_owner(&self, principal: &str) -> bool {
        let p = principal.trim();
        !p.is_empty() && self.owners.iter().any(|o| o.trim() == p)
    }

    /// Returns the configured [`PolicyRole`] for `principal` in `members` (trimmed, exact case).
    pub fn member_role(&self, principal: &str) -> Option<PolicyRole> {
        let p = principal.trim();
        if p.is_empty() {
            return None;
        }
        self.members
            .get(p)
            .copied()
            .or_else(|| self.members.iter().find(|(k, _)| k.trim() == p).map(|(_, r)| *r))
    }
    /// Returns the effective [`PolicyRole`] for `principal`, clamping `members` entries
    /// of `Owner` to `Admin` and checking explicit members before agent-prefix heuristics.
    pub fn role_for(&self, principal: &str) -> PolicyRole {
        let p = principal.trim();
        if p.is_empty() {
            return PolicyRole::Guest;
        }
        if self.is_owner(p) {
            return PolicyRole::Owner;
        }
        if let Some(role) = self.member_role(p) {
            return match role {
                PolicyRole::Owner => PolicyRole::Admin,
                other => other,
            };
        }
        if p.starts_with("agent:") || p.starts_with("worker") || p.starts_with("plugin:") {
            return PolicyRole::Agent;
        }
        PolicyRole::Guest
    }
}

/// Strictly parses a pre-migration `policy:rbac.tenancy` JSON object into
/// `(roster, was_solo_mode)` without retaining a dual-mode enum (ADR 0001 §5.5).
fn parse_legacy_tenancy_json(raw: &Value) -> Result<(StoreRoster, bool), String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| format!("invalid {POLICY_RBAC} tenancy: expected object"))?;
    let mode = obj
        .get("mode")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("invalid {POLICY_RBAC} tenancy: missing string field 'mode'"))?;
    match mode {
        "single_user" => {
            if let Some(k) = obj.keys().find(|k| !matches!(k.as_str(), "mode" | "owner")) {
                return Err(format!("invalid {POLICY_RBAC} tenancy: unknown field '{k}'"));
            }
            let owner = obj.get("owner").and_then(Value::as_str).ok_or_else(|| {
                format!("invalid {POLICY_RBAC} tenancy: missing string field 'owner'")
            })?;
            Ok((StoreRoster::solo(owner), true))
        }
        "multi_user" => {
            if let Some(k) =
                obj.keys().find(|k| !matches!(k.as_str(), "mode" | "owners" | "members"))
            {
                return Err(format!("invalid {POLICY_RBAC} tenancy: unknown field '{k}'"));
            }
            let owners_raw = obj.get("owners").ok_or_else(|| {
                format!("invalid {POLICY_RBAC} tenancy: missing field 'owners'")
            })?;
            let owners: BTreeSet<String> = serde_json::from_value(owners_raw.clone())
                .map_err(|e| format!("invalid {POLICY_RBAC} tenancy: {e}"))?;
            let members: BTreeMap<String, PolicyRole> = match obj.get("members") {
                None => BTreeMap::new(),
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid {POLICY_RBAC} tenancy: {e}"))?,
            };
            let mut norm_members: BTreeMap<String, PolicyRole> = BTreeMap::new();
            for (k, v) in members {
                norm_members
                    .entry(k.trim().to_string())
                    .and_modify(|cur| *cur = (*cur).min(v))
                    .or_insert(v);
            }
            Ok((
                StoreRoster {
                    owners: owners.into_iter().map(|o| o.trim().to_string()).collect(),
                    members: norm_members,
                },
                false,
            ))
        }
        other => Err(format!("invalid {POLICY_RBAC} tenancy: unknown mode '{other}'")),
    }
}

/// Drops redundant `members[k] == PolicyRole::Owner` entries when `k` is
/// already listed in `owners` (trimmed, ASCII case-insensitive), then validates
/// `roster` so legacy migrations either yield a valid [`StoreRoster`] or fail.
fn normalize_and_validate_legacy_roster(mut roster: StoreRoster) -> Result<StoreRoster, String> {
    let owner_keys: BTreeSet<String> =
        roster.owners.iter().map(|o| o.trim().to_ascii_lowercase()).collect();
    roster
        .members
        .retain(|k, &mut r| !(r == PolicyRole::Owner && owner_keys.contains(&k.trim().to_ascii_lowercase())));
    roster.validate()?;
    Ok(roster)
}

/// Strips the legacy write-only owner-only flag and rewrites legacy
/// `tenancy` (`single_user` / `multi_user`) into `roster` on a `policy:rbac`
/// JSON object in place (ADR 0001 §5.5). Returns `Ok(true)` when modified.
pub fn normalize_policy_rbac_body(body: &mut Value) -> Result<bool, String> {
    let Some(obj) = body.as_object_mut() else {
        return Ok(false);
    };
    let mut changed = obj.remove("enforce_owner_only_in_multi_user").is_some();
    if let Some(raw_tenancy) = obj.remove("tenancy") {
        changed = true;
        if !raw_tenancy.is_null() {
            let (legacy_roster, _) = parse_legacy_tenancy_json(&raw_tenancy)?;
            let converted = normalize_and_validate_legacy_roster(legacy_roster)?;
            match obj.get("roster") {
                None | Some(Value::Null) => {
                    let val = serde_json::to_value(&converted)
                        .map_err(|e| format!("encode {POLICY_RBAC} roster: {e}"))?;
                    obj.insert("roster".to_string(), val);
                }
                Some(existing_raw) => {
                    let existing: StoreRoster = serde_json::from_value(existing_raw.clone())
                        .map_err(|e| format!("invalid {POLICY_RBAC} roster: {e}"))?;
                    existing.validate()?;
                    if existing != converted {
                        return Err(format!(
                            "invalid {POLICY_RBAC}: conflicting 'roster' and legacy 'tenancy'"
                        ));
                    }
                }
            }
        }
    } else if let Some(existing_raw) = obj.get("roster").filter(|v| !v.is_null()) {
        let existing: StoreRoster = serde_json::from_value(existing_raw.clone())
            .map_err(|e| format!("invalid {POLICY_RBAC} roster: {e}"))?;
        existing.validate()?;
    }
    Ok(changed)
}

/// Resolves the solo owner principal to seed when migrating an existing
/// unrostered, non-shared Store (ADR 0001 §5.1).
///
/// Returns `Some("human:owner")` when no `policy:rbac` roster/tenancy is set,
/// `Some(owner)` when configured as a single canonical `human:<id>`, or `None`
/// when `policy:rbac` declares a multi-user, multi-entry, empty, or non-human
/// roster (failing closed so `human:owner` is never auto-seeded over it).
pub fn resolve_solo_seed_owner_from_rbac(body: Option<&Value>) -> Option<String> {
    let Some(obj) = body.and_then(Value::as_object) else {
        return if body.is_some() {
            None
        } else {
            Some(DEFAULT_HUMAN_PRINCIPAL.to_string())
        };
    };
    let canonical_seed_human = |raw: &str| {
        let clean = raw.trim();
        (is_human_principal(clean)
            && !(clean.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                && clean != DEFAULT_HUMAN_PRINCIPAL))
            .then(|| clean.to_string())
    };
    if let Some(raw_tenancy) = obj.get("tenancy").filter(|v| !v.is_null()) {
        return match parse_legacy_tenancy_json(raw_tenancy) {
            Ok((roster, true)) => canonical_seed_human(roster.owners.iter().next()?),
            Ok((_, false)) | Err(_) => None,
        };
    }
    if let Some(raw_roster) = obj.get("roster").filter(|v| !v.is_null()) {
        return match serde_json::from_value::<StoreRoster>(raw_roster.clone()) {
            Ok(roster) if roster.owners.len() == 1 && roster.members.is_empty() => {
                canonical_seed_human(roster.owners.iter().next()?)
            }
            _ => None,
        };
    }
    Some(DEFAULT_HUMAN_PRINCIPAL.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartyThresholds {
    pub human: PolicyRole,
    #[serde(default)]
    pub agent: Option<PolicyRole>,
}

impl PartyThresholds {
    pub fn allows(&self, is_human: bool, role: Option<PolicyRole>) -> bool {
        let Some(r) = role else {
            return false;
        };
        if is_human {
            r >= self.human
        } else {
            self.agent.is_some_and(|min_a| r >= min_a)
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScopeAclRule {
    pub parent_scope_id: Option<String>,
    pub isolated: bool,
    pub read_party: Option<PartyThresholds>,
    pub write_party: Option<PartyThresholds>,
    pub read_roles: Vec<PolicyRole>,
    pub write_roles: Vec<PolicyRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyRbacDoc {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub members_table: Option<String>,
    pub scope_acl_table: Option<String>,
    pub scope_acl_node_prefix: Option<String>,
    pub scope_tag_prefix: Option<String>,
    pub scope_body_fields: Vec<String>,
    pub scope_node_id_prefix: Option<String>,
    pub scope_parent_edge_kind: Option<String>,
    pub scope_parent_body_field: Option<String>,
    pub scope_acl_rules: BTreeMap<String, ScopeAclRule>,
    pub scope_acl_manage_party: Option<PartyThresholds>,
    pub enforce_scope_acls: bool,
    pub elevations_table: Option<String>,
    pub elevations_node_prefix: Option<String>,
    pub acl_tables: BTreeSet<String>,
    pub acl_manage_min_role: PolicyRole,
    pub acl_manage_elevation: Option<String>,
    pub revoked_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roster: Option<StoreRoster>,
    pub restricted_read_tables: BTreeSet<String>,
    pub table_rules: BTreeMap<String, RbacTableRule>,
    pub node_kind_rules: BTreeMap<String, RbacNodeRule>,
    pub node_id_prefix_rules: BTreeMap<String, RbacNodeRule>,
    pub event_rules: BTreeMap<String, RbacEventRule>,
    pub blob_ref: Option<BlobRefAclRule>,
    pub guest_allow_read_own_node: bool,
    pub guest_read_allow_tags: BTreeSet<String>,
    pub guest_write_allow_tags: BTreeSet<String>,
    pub guest_write_allow_tables: BTreeSet<String>,
    #[serde(default = "default_true")]
    pub reject_untrusted_writes: bool,
}

impl Default for PolicyRbacDoc {
    fn default() -> Self {
        Self {
            enabled: true,
            members_table: None,
            scope_acl_table: None,
            scope_acl_node_prefix: None,
            scope_tag_prefix: None,
            scope_body_fields: Vec::new(),
            scope_node_id_prefix: None,
            scope_parent_edge_kind: None,
            scope_parent_body_field: None,
            scope_acl_rules: BTreeMap::new(),
            scope_acl_manage_party: None,
            enforce_scope_acls: false,
            elevations_table: None,
            elevations_node_prefix: None,
            acl_tables: BTreeSet::new(),
            acl_manage_min_role: PolicyRole::Admin,
            acl_manage_elevation: None,
            revoked_tags: Vec::new(),
            roster: None,
            restricted_read_tables: BTreeSet::new(),
            table_rules: BTreeMap::new(),
            node_kind_rules: BTreeMap::new(),
            node_id_prefix_rules: BTreeMap::new(),
            event_rules: BTreeMap::new(),
            blob_ref: None,
            guest_allow_read_own_node: false,
            guest_read_allow_tags: BTreeSet::new(),
            guest_write_allow_tags: BTreeSet::new(),
            guest_write_allow_tables: BTreeSet::new(),
            reject_untrusted_writes: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RbacTableRule {
    pub read_min_role: Option<PolicyRole>,
    pub write_min_role: Option<PolicyRole>,
    pub read_party: Option<PartyThresholds>,
    pub write_party: Option<PartyThresholds>,
    pub admin_max_role_value: Option<PolicyRole>,
    pub role_col: Option<String>,
    pub status_col: Option<String>,
    pub immutable_cols: Vec<String>,
    pub last_owner_guard: bool,
    pub append_only: bool,
    pub silent_forbidden: bool,
    pub allow_self_pending_insert: bool,
    pub status_gate_roles: BTreeMap<String, PolicyRole>,
    pub create_only_self_owned_agent_allowed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RbacNodeRule {
    pub min_read_role: Option<PolicyRole>,
    pub min_write_role: Option<PolicyRole>,
    pub read_party: Option<PartyThresholds>,
    pub write_party: Option<PartyThresholds>,
    pub sender_and_assignee_only: bool,
    pub assignee_field: Option<String>,
    pub allowed_elevation: Option<String>,
    pub self_owned_human_allowed: bool,
    pub body_field_prefix_min_roles: Vec<BodyFieldPrefixRoleRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyFieldPrefixRoleRule {
    pub field: String,
    pub prefix: String,
    pub min_role: PolicyRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RbacEventRule {
    pub min_role: PolicyRole,
    #[serde(default)]
    pub allowed_elevation: Option<String>,
    #[serde(default)]
    pub require_atomic_table_op: Option<AtomicTableOpCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtomicTableOpCheck {
    pub table: String,
    pub col: String,
    pub expected_value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlobRefAclRule {
    pub tag: String,
    pub id_prefix: String,
    #[serde(default = "default_true")]
    pub check_scope_acls: bool,
    #[serde(default = "default_true")]
    pub check_visibility: bool,
}

// ---------------------------------------------------------------------------
// 3. policy:graph_schema
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyGraphSchemaDoc {
    pub enforce_registered_schemas: bool,
    pub require_non_empty_edge_kinds: bool,
    pub warn_only: bool,
    pub isolated_edge_kinds: Vec<String>,
    pub nodes: Vec<DeclarativeNodeSchema>,
    pub edges: Vec<EdgeSchema>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FieldIdSuffixRule {
    Field(String),
    Spec {
        field: String,
        #[serde(default)]
        strip_prefix: Option<String>,
    },
}

impl FieldIdSuffixRule {
    pub fn field(&self) -> &str {
        match self {
            Self::Field(f) => f,
            Self::Spec { field, .. } => field,
        }
    }

    pub fn strip_prefix(&self) -> Option<&str> {
        match self {
            Self::Field(_) => None,
            Self::Spec { strip_prefix, .. } => strip_prefix.as_deref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclarativeNodeSchema {
    pub kind: NodeKind,
    #[serde(default)]
    pub required_fields: BTreeSet<String>,
    #[serde(default)]
    pub field_types: BTreeMap<String, FieldType>,
    #[serde(default)]
    pub deny_unknown_fields: bool,
    #[serde(default)]
    pub allowed_status_tags: BTreeSet<String>,
    #[serde(default)]
    pub require_status_tag: bool,
    #[serde(default)]
    pub json_schema: Option<Value>,
    #[serde(default)]
    pub id_regex: Option<String>,
    #[serde(default)]
    pub id_prefix: Option<String>,
    #[serde(default)]
    pub field_equals_id_suffix: Vec<FieldIdSuffixRule>,
    #[serde(default)]
    pub exempt_tags: BTreeSet<String>,
}

impl DeclarativeNodeSchema {
    pub fn to_node_schema(&self) -> NodeSchema {
        NodeSchema {
            kind: self.kind.clone(),
            required_fields: self.required_fields.clone(),
            field_types: self.field_types.clone(),
            deny_unknown_fields: self.deny_unknown_fields,
            allowed_status_tags: self.allowed_status_tags.clone(),
            require_status_tag: self.require_status_tag,
            json_schema: self.json_schema.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// 4. policy:table_rules
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyTableRulesDoc {
    pub tables: BTreeMap<String, TablePolicyRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableOpKind {
    Put,
    Patch,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PkPartKind {
    NonEmpty,
    Caller,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TablePkPart {
    pub col: String,
    pub kind: PkPartKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TablePkFormat {
    SelfLengthPrefixed {
        prefix: String,
        #[serde(default)]
        principal_col: Option<String>,
        #[serde(default)]
        scope_col: Option<String>,
        #[serde(default)]
        id_col: Option<String>,
        #[serde(default)]
        max_scope_bytes: Option<usize>,
    },
    CompositeDelimited {
        delimiter: String,
        parts: Vec<TablePkPart>,
    },
    CallerSelf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TableTargetNodeCheck {
    pub col: String,
    pub must_exist: bool,
    pub check_scope_acl_read: bool,
    pub check_scope_acl_write: bool,
    pub required_tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AclScopeColRule {
    pub col: String,
    #[serde(default)]
    pub strip_prefix: Option<String>,
    #[serde(default)]
    pub require_read: bool,
    #[serde(default)]
    pub require_write: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableFkLookup {
    pub col: String,
    pub target_table: String,
    #[serde(default)]
    pub active_col: Option<String>,
    #[serde(default)]
    pub active_val: Option<SqlVal>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TablePolicyRule {
    pub pk_format: Option<TablePkFormat>,
    pub caller_col: Option<String>,
    pub allowed_ops: Option<Vec<TableOpKind>>,
    pub allowed_columns: Option<BTreeSet<String>>,
    pub require_silent: Option<bool>,
    pub monotonic_max_cols: Vec<String>,
    pub non_negative_cols: Vec<String>,
    pub stamp_now_cols: Vec<String>,
    pub target_node_checks: Vec<TableTargetNodeCheck>,
    pub acl_scope_col: Option<AclScopeColRule>,
    pub fk_lookups: Vec<TableFkLookup>,
    pub reject_untrusted_provenance: bool,
}

// ---------------------------------------------------------------------------
// 5. policy:tag_rules
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyTagRulesDoc {
    pub rules: Vec<TagNamespaceRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TagNamespaceRule {
    pub prefix: String,
    pub syntax_regex: Option<String>,
    pub max_per_node: Option<usize>,
    pub applies_to_kinds: Vec<String>,
    pub exclude_kinds: Vec<String>,
    pub provenance_min_for_human_target: Option<PolicyProvenance>,
    pub allow_self_human_target: bool,
    pub human_target_prefix: Option<String>,
    pub reject_provenance: Vec<PolicyProvenance>,
    pub single_segment_suffix: bool,
}

// ---------------------------------------------------------------------------
// 6. policy:node_rules
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyNodeRulesDoc {
    pub rules: Vec<NodePolicyRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NodeSelector {
    pub kinds: Vec<String>,
    pub id_prefixes: Vec<String>,
    pub exclude_kinds: Vec<String>,
    pub exclude_id_prefixes: Vec<String>,
    pub require_tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleGatedKindsRule {
    pub field: String,
    #[serde(default)]
    pub fallback_field: Option<String>,
    pub roles: BTreeMap<String, PolicyRole>,
    #[serde(default)]
    pub check_on_create: bool,
    #[serde(default = "default_true")]
    pub check_on_resolve: bool,
    #[serde(default)]
    pub resolve_tags: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ForbidRegexFieldsRule {
    pub fields: Vec<String>,
    pub all_string_fields: bool,
    pub patterns: Vec<String>,
    pub forbid_bool_true_fields: Vec<String>,
    #[serde(default = "default_true")]
    pub case_insensitive: bool,
    pub apply_when_prev_matched: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaFromFieldRule {
    pub schema_field: String,
    pub target_field: String,
    #[serde(default)]
    pub require_when_tags: Vec<String>,
    #[serde(default)]
    pub target_must_be_present_when_tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UniqueActiveLockRule {
    pub paths_field: String,
    #[serde(default)]
    pub path_field: Option<String>,
    pub mode_field: String,
    #[serde(default)]
    pub expires_at_ms_field: Option<String>,
    #[serde(default)]
    pub claim_edge_kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForbidSelfExemptRule {
    #[serde(default)]
    pub exempt_tags: Vec<String>,
    #[serde(default)]
    pub exempt_bool_false_fields: Vec<String>,
    pub min_exempt_role: PolicyRole,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NodePolicyRule {
    pub selector: NodeSelector,
    pub human_only_fields: Vec<String>,
    pub human_only_tag_values: Vec<String>,
    pub role_gated_fields: BTreeMap<String, PolicyRole>,
    pub role_gated_kinds: Option<RoleGatedKindsRule>,
    pub reject_provenance: Vec<PolicyProvenance>,
    pub role_gated_tags: BTreeMap<String, PolicyRole>,
    pub forbid_tags: Vec<String>,
    pub forbid_tag_prefixes: Vec<String>,
    pub forbid_regex_fields: Option<ForbidRegexFieldsRule>,
    pub monotonic_min_enum: BTreeMap<String, Vec<String>>,
    pub monotonic_max_fields: Vec<String>,
    pub monotonic_false_only_fields: Vec<String>,
    pub immutable_fields_for_non_human: Vec<String>,
    pub max_body_bytes: Option<usize>,
    pub forbid_proto_keys: bool,
    pub schema_from_field: Option<SchemaFromFieldRule>,
    pub json_schema: Option<Value>,
    pub unique_active_lock: Option<UniqueActiveLockRule>,
    pub forbid_self_exempt: Option<ForbidSelfExemptRule>,
}

// ---------------------------------------------------------------------------
// 7. policy:edge_rules
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyEdgeRulesDoc {
    pub rules: BTreeMap<String, EdgePolicyRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcyclicEdgeRule {
    #[serde(default = "default_max_bfs_depth")]
    pub max_depth: usize,
    #[serde(default = "default_max_bfs_visited")]
    pub max_visited: usize,
    #[serde(default)]
    pub reverse_kinds: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForbidDstPrefixRule {
    pub src_tags: Vec<String>,
    pub dst_prefixes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ForbidDstPrefixesWhenSrcTags {
    Map(BTreeMap<String, Vec<String>>),
    Rules(Vec<ForbidDstPrefixRule>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EdgePolicyRule {
    pub src_must_equal_caller: bool,
    pub forbid_self_target_owner: bool,
    pub owner_fields: Vec<String>,
    pub implementer_edge_kinds: Vec<String>,
    pub check_controller_conflict: bool,
    pub mutually_exclusive_with: Vec<String>,
    pub acyclic: Option<AcyclicEdgeRule>,
    pub check_lock_conflict_on_put: bool,
    pub require_src_exists: bool,
    pub require_dst_exists: bool,
    pub forbid_dst_prefixes_when_src_tags: Option<ForbidDstPrefixesWhenSrcTags>,
}

// ---------------------------------------------------------------------------
// 8. policy:state_machine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyStateMachineDoc {
    pub machines: Vec<StateMachineRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequireIncomingEdgesRule {
    pub status: String,
    pub edge_kind: String,
    #[serde(default)]
    pub count_field: Option<String>,
    #[serde(default = "default_one")]
    pub default_count: usize,
    #[serde(default)]
    pub blocking_edge_kinds: Vec<String>,
    #[serde(default)]
    pub exempt_when_child_edge_kind: Option<String>,
    #[serde(default)]
    pub bypass_roles: Vec<PolicyRole>,
    #[serde(default)]
    pub collapse_by_controller: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BlockTagsWhileOpenEdgesRule {
    pub edge_kinds: Vec<String>,
    pub reverse_edge_kinds: Vec<String>,
    pub blocked_tags: Vec<String>,
    pub resolved_tags: Vec<String>,
    pub resolved_body_fields: BTreeMap<String, Value>,
    pub bypass_roles: Vec<PolicyRole>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RequireFieldIfTagRule {
    pub tag: String,
    pub selector_tags: Vec<String>,
    pub trigger_when_fields_present: Vec<String>,
    pub required_fields_any: Vec<String>,
    pub required_tags_any_prefix: Vec<String>,
    pub positive_int_fields: Vec<String>,
    pub require_true_fields: Vec<String>,
    pub exempt_tags: Vec<String>,
    pub exempt_field_values: BTreeMap<String, Vec<String>>,
    pub exempt_bool_false_field: Option<String>,
    pub exempt_when_child_edge_kind: Option<String>,
    pub bypass_roles: Vec<PolicyRole>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RequireLinkedNodeOrFieldRule {
    pub tag: String,
    pub trigger_fields_any: Vec<String>,
    pub required_fields_any: Vec<String>,
    pub linked_edge_kind: Option<String>,
    pub linked_node_kind: Option<String>,
    pub linked_match_field: Option<String>,
    pub exempt_tags: Vec<String>,
    pub exempt_field_values: BTreeMap<String, Vec<String>>,
    pub exempt_when_child_edge_kind: Option<String>,
    pub bypass_roles: Vec<PolicyRole>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StateMachineRule {
    pub kind: String,
    pub tag_prefix: String,
    pub single_value: bool,
    pub allowed_values: Vec<String>,
    pub require_incoming_edges: Vec<RequireIncomingEdgesRule>,
    pub block_tags_while_open_edges: Vec<BlockTagsWhileOpenEdgesRule>,
    pub require_field_if_tag: Vec<RequireFieldIfTagRule>,
    pub require_linked_node_or_field: Vec<RequireLinkedNodeOrFieldRule>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn all_eight_policy_docs_deny_unknown_fields_and_roundtrip() {
        assert_eq!(ALL_POLICY_NODE_IDS.len(), 8);
        assert!(is_policy_node_id("policy:rbac"));
        assert!(is_declarative_policy_node_id(POLICY_STATE_MACHINE));
        assert!(!is_declarative_policy_node_id("policy:custom"));

        assert!(serde_json::from_value::<PolicyProtectedWritesDoc>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<PolicyRbacDoc>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<PolicyGraphSchemaDoc>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<PolicyTableRulesDoc>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<PolicyTagRulesDoc>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<PolicyNodeRulesDoc>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<PolicyEdgeRulesDoc>(json!({"bogus": 1})).is_err());
        assert!(serde_json::from_value::<PolicyStateMachineDoc>(json!({"bogus": 1})).is_err());

        let rbac = PolicyRbacDoc {
            roster: Some(StoreRoster::solo("human:owner")),
            ..Default::default()
        };
        let raw = serde_json::to_string(&rbac).unwrap();
        assert_eq!(serde_json::from_str::<PolicyRbacDoc>(&raw).unwrap(), rbac);

        let pt = PartyThresholds { human: PolicyRole::Admin, agent: Some(PolicyRole::Admin) };
        assert!(pt.allows(true, Some(PolicyRole::Owner)));
        assert!(!pt.allows(false, Some(PolicyRole::Member)));
        assert!(!pt.allows(true, None));
    }
}
