//! Strict, domain-free declarative `policy:*` document schemas and pre-compiled policy bundle.
//!
//! All policy documents use `#[serde(deny_unknown_fields)]` and compile regex/glob/JSON-Schema
//! rules eagerly so malformed `policy:*` commits fail closed at write time.

use super::pattern::{validate_lock_glob, CompiledRegex};
use super::ProtectedWritesRules;
use crate::backend::{
    is_human_principal, Caller, CommitError, CommitOp, CommitProvenance, Node, NodeKind, NodeQuery,
    Precondition, SqlVal, OMITTED_ACTOR,
};
use crate::orm::{
    is_builtin_store_table, validate_node_kind, EdgeSchema, FieldType, GraphSchemaRegistry,
    NodeSchema,
};
use crate::store::Store;
use impromptu_core::plugin::is_reserved_core_table;
use impromptu_core::pkg::{
    has_proto_key, validate_namespace_underscore_prefix_free, validate_package_namespace, PkgError,
    PkgErrorCode, PolicyOverlayEntry,
};
use impromptu_core::rpc::schema::validate_json_schema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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

/// Returns `true` when `id` (trimmed) is one of the canonical [`ALL_POLICY_NODE_IDS`].
pub fn is_declarative_policy_node_id(id: &str) -> bool {
    ALL_POLICY_NODE_IDS.contains(&id.trim())
}

/// Wire-compatible mirror of the host's volatile boot-scoped HPKE public-key node
/// (`specs/cloud.md` §4.3 Path A; carries public-key material only, never secrets).
pub(crate) const HOST_SEAL_KEY_NODE_ID: &str = "system:host_seal_key";
/// Sole principal permitted to publish, read back, and CAS-rotate `system:host_seal_key`.
pub(super) const HOST_SEAL_KEY_WRITER_PRINCIPAL: &str = "agent:lead";
/// Prefix reserved for host/system nodes excluded from the `Guest` owner-read fallback.
const SYSTEM_NODE_ID_PREFIX: &str = "system:";
/// Prefix reserved for Store control-plane nodes (`store:meta` is `Owner`/`store`-writable; all
/// other `store:*` nodes are reserved strictly for `STORE_PRINCIPAL`).
pub(super) const STORE_NODE_ID_PREFIX: &str = "store:";

/// Returns `true` when `id` (trimmed) is a `store:*` node other than `store:meta`, reserved
/// strictly for `STORE_PRINCIPAL`.
pub(super) fn is_store_only_node_id(id: &str) -> bool {
    let clean = id.trim();
    clean.starts_with(STORE_NODE_ID_PREFIX) && clean != super::STORE_META_NODE_ID
}

/// Returns `true` when `id` (trimmed) names a global control-plane node that no `ScopeToken` may
/// mutate (`store:*`, `system:maintenance`, `system:host_seal_key`, or [`ALL_POLICY_NODE_IDS`]).
pub(crate) fn is_global_control_plane_node_id(id: &str) -> bool {
    let clean = id.trim();
    clean.starts_with(STORE_NODE_ID_PREFIX)
        || clean == crate::command_loop::SYSTEM_MAINTENANCE_NODE_ID
        || clean == HOST_SEAL_KEY_NODE_ID
        || is_declarative_policy_node_id(clean)
}

/// Returns `true` when `table` (trimmed, ASCII case-insensitive) names `store_members`.
pub(crate) fn is_store_members_table_name(table: &str) -> bool {
    table
        .trim()
        .eq_ignore_ascii_case(crate::backend::STORE_MEMBERS_TABLE)
}

/// Returns `true` when a `Guest` with `guest_allow_read_own_node` enabled may read `node_id` via
/// self-identity (`clean == principal`) or the `owner == principal` fallback (excluding
/// `system:`-prefixed and non-`store:meta` `store:`-prefixed node IDs from the owner fallback).
pub(super) fn guest_can_read_own_node(node_id: &str, node_owner: &str, principal: &str) -> bool {
    let clean = node_id.trim();
    if clean == principal {
        return true;
    }
    let bare = clean.strip_prefix("node:").unwrap_or(clean).trim();
    !bare.starts_with(SYSTEM_NODE_ID_PREFIX)
        && !is_store_only_node_id(bare)
        && node_owner.trim() == principal
}

/// Returns `true` strictly when `principal` is `agent:lead` accessing its own
/// `system:host_seal_key` public-key node (`owner == "agent:lead"`).
///
/// Allows `agent:lead` to read back and CAS-rotate its `visibility:owner_only` seal key over
/// `store_http` across restarts and TTL refreshes without granting access to any other
/// `owner_only` node.
pub fn is_host_seal_key_self_access(principal: &str, node_id: &str, node_owner: &str) -> bool {
    principal.trim() == HOST_SEAL_KEY_WRITER_PRINCIPAL
        && node_id.trim() == HOST_SEAL_KEY_NODE_ID
        && node_owner.trim() == HOST_SEAL_KEY_WRITER_PRINCIPAL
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

pub use impromptu_core::state::{PartyThresholds, PolicyRole, ScopeAclRule};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum PolicyTenancyMode {
    SingleUser {
        owner: String,
    },
    MultiUser {
        owners: BTreeSet<String>,
        #[serde(default)]
        members: BTreeMap<String, PolicyRole>,
    },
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
    pub tenancy: Option<PolicyTenancyMode>,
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
    #[serde(default = "default_true")]
    pub enforce_owner_only_in_multi_user: bool,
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
            tenancy: None,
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
            enforce_owner_only_in_multi_user: true,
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

// ---------------------------------------------------------------------------
// Pre-compiled policy bundle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledGraphNodeSchema {
    pub schema: DeclarativeNodeSchema,
    pub id_regex: Option<CompiledRegex>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledTagRule {
    pub rule: TagNamespaceRule,
    pub syntax_regex: Option<CompiledRegex>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledNodeRule {
    pub rule: NodePolicyRule,
    pub forbid_patterns: Vec<CompiledRegex>,
}

#[derive(Debug, Clone, Default)]
pub struct CompiledPolicyBundle {
    pub has_any: bool,
    pub protected_writes: Option<PolicyProtectedWritesDoc>,
    pub rbac: Option<PolicyRbacDoc>,
    pub graph_schema_doc: Option<PolicyGraphSchemaDoc>,
    pub graph_schema_registry: GraphSchemaRegistry,
    pub compiled_graph_nodes: Vec<CompiledGraphNodeSchema>,
    pub table_rules: PolicyTableRulesDoc,
    pub tag_rules: Vec<CompiledTagRule>,
    pub node_rules: Vec<CompiledNodeRule>,
    pub edge_rules: PolicyEdgeRulesDoc,
    pub state_machines: PolicyStateMachineDoc,
}

impl CompiledPolicyBundle {
    pub fn compile_policy_node(id: &str, body: &Value) -> Result<(), String> {
        let _ = Self::parse_one(id, body)?;
        Ok(())
    }

    pub fn from_raw_docs(docs: &BTreeMap<String, Value>) -> Result<Self, String> {
        let mut bundle = Self {
            has_any: !docs.is_empty(),
            ..Default::default()
        };
        for (id, body) in docs {
            let parsed = Self::parse_one(id, body)?;
            match parsed {
                ParsedPolicyDoc::ProtectedWrites(pw) => bundle.protected_writes = Some(pw),
                ParsedPolicyDoc::Rbac(rbac) => bundle.rbac = Some(*rbac),
                ParsedPolicyDoc::GraphSchema(gs, reg, compiled_nodes) => {
                    bundle.graph_schema_doc = Some(gs);
                    bundle.graph_schema_registry = reg;
                    bundle.compiled_graph_nodes = compiled_nodes;
                }
                ParsedPolicyDoc::TableRules(tr) => bundle.table_rules = tr,
                ParsedPolicyDoc::TagRules(compiled_tags) => bundle.tag_rules = compiled_tags,
                ParsedPolicyDoc::NodeRules(compiled_nodes) => bundle.node_rules = compiled_nodes,
                ParsedPolicyDoc::EdgeRules(er) => bundle.edge_rules = er,
                ParsedPolicyDoc::StateMachine(sm) => bundle.state_machines = sm,
            }
        }
        Ok(bundle)
    }

    fn parse_one(id: &str, body: &Value) -> Result<ParsedPolicyDoc, String> {
        let clean_id = id.trim();
        if !body.is_object() {
            return Err(format!("policy node '{clean_id}' body must be a JSON object"));
        }
        match clean_id {
            POLICY_PROTECTED_WRITES => {
                let doc: PolicyProtectedWritesDoc = serde_json::from_value(body.clone())
                    .map_err(|e| format!("invalid {POLICY_PROTECTED_WRITES}: {e}"))?;
                Ok(ParsedPolicyDoc::ProtectedWrites(doc))
            }
            POLICY_RBAC => {
                let doc: PolicyRbacDoc = serde_json::from_value(body.clone())
                    .map_err(|e| format!("invalid {POLICY_RBAC}: {e}"))?;
                validate_rbac_doc(&doc)?;
                Ok(ParsedPolicyDoc::Rbac(Box::new(doc)))
            }
            POLICY_GRAPH_SCHEMA => {
                let doc: PolicyGraphSchemaDoc = serde_json::from_value(body.clone())
                    .map_err(|e| format!("invalid {POLICY_GRAPH_SCHEMA}: {e}"))?;
                let (reg, compiled) = compile_graph_schema(&doc)?;
                Ok(ParsedPolicyDoc::GraphSchema(doc, reg, compiled))
            }
            POLICY_TABLE_RULES => {
                let doc: PolicyTableRulesDoc = serde_json::from_value(body.clone())
                    .map_err(|e| format!("invalid {POLICY_TABLE_RULES}: {e}"))?;
                validate_table_rules_doc(&doc)?;
                Ok(ParsedPolicyDoc::TableRules(doc))
            }
            POLICY_TAG_RULES => {
                let doc: PolicyTagRulesDoc = serde_json::from_value(body.clone())
                    .map_err(|e| format!("invalid {POLICY_TAG_RULES}: {e}"))?;
                let compiled = compile_tag_rules(&doc)?;
                Ok(ParsedPolicyDoc::TagRules(compiled))
            }
            POLICY_NODE_RULES => {
                let doc: PolicyNodeRulesDoc = serde_json::from_value(body.clone())
                    .map_err(|e| format!("invalid {POLICY_NODE_RULES}: {e}"))?;
                let compiled = compile_node_rules(&doc)?;
                Ok(ParsedPolicyDoc::NodeRules(compiled))
            }
            POLICY_EDGE_RULES => {
                let doc: PolicyEdgeRulesDoc = serde_json::from_value(body.clone())
                    .map_err(|e| format!("invalid {POLICY_EDGE_RULES}: {e}"))?;
                validate_edge_rules_doc(&doc)?;
                Ok(ParsedPolicyDoc::EdgeRules(doc))
            }
            POLICY_STATE_MACHINE => {
                let doc: PolicyStateMachineDoc = serde_json::from_value(body.clone())
                    .map_err(|e| format!("invalid {POLICY_STATE_MACHINE}: {e}"))?;
                validate_state_machine_doc(&doc)?;
                Ok(ParsedPolicyDoc::StateMachine(doc))
            }
            other => Err(format!("unknown policy node id '{other}'")),
        }
    }
}

enum ParsedPolicyDoc {
    ProtectedWrites(PolicyProtectedWritesDoc),
    Rbac(Box<PolicyRbacDoc>),
    GraphSchema(PolicyGraphSchemaDoc, GraphSchemaRegistry, Vec<CompiledGraphNodeSchema>),
    TableRules(PolicyTableRulesDoc),
    TagRules(Vec<CompiledTagRule>),
    NodeRules(Vec<CompiledNodeRule>),
    EdgeRules(PolicyEdgeRulesDoc),
    StateMachine(PolicyStateMachineDoc),
}

fn validate_rbac_doc(doc: &PolicyRbacDoc) -> Result<(), String> {
    if let Some(PolicyTenancyMode::SingleUser { owner }) = &doc.tenancy {
        if owner.trim().is_empty() {
            return Err("policy:rbac single_user tenancy requires non-empty owner".into());
        }
    }
    if let Some(PolicyTenancyMode::MultiUser { owners, .. }) = &doc.tenancy {
        if owners.is_empty() {
            return Err("policy:rbac multi_user tenancy requires at least one owner".into());
        }
    }
    for (k, r) in &doc.node_kind_rules {
        if k.trim().is_empty() {
            return Err("policy:rbac node_kind_rules key must be non-empty".into());
        }
        for br in &r.body_field_prefix_min_roles {
            if br.field.trim().is_empty() || br.prefix.trim().is_empty() {
                return Err("policy:rbac body_field_prefix_min_roles requires non-empty field and prefix".into());
            }
        }
    }
    Ok(())
}

fn compile_graph_schema(
    doc: &PolicyGraphSchemaDoc,
) -> Result<(GraphSchemaRegistry, Vec<CompiledGraphNodeSchema>), String> {
    let mut reg = GraphSchemaRegistry::new()
        .with_enforce_registered_schemas(doc.enforce_registered_schemas)
        .with_require_non_empty_edge_kinds(doc.require_non_empty_edge_kinds);
    reg.warn_only = doc.warn_only;
    let mut compiled = Vec::with_capacity(doc.nodes.len());
    for node in &doc.nodes {
        validate_node_kind(node.kind.as_str())?;
        reg.register_node(node.to_node_schema())?;
        let id_regex = match node.id_regex.as_deref() {
            Some(pat) => Some(CompiledRegex::compile(pat, false)?),
            None => None,
        };
        compiled.push(CompiledGraphNodeSchema {
            schema: node.clone(),
            id_regex,
        });
    }
    for edge in &doc.edges {
        reg.register_edge(edge.clone())?;
    }
    Ok((reg, compiled))
}

fn validate_table_rules_doc(doc: &PolicyTableRulesDoc) -> Result<(), String> {
    for (tbl, rule) in &doc.tables {
        if tbl.trim().is_empty() {
            return Err("policy:table_rules table name must not be empty".into());
        }
        if let Some(TablePkFormat::SelfLengthPrefixed { prefix, .. }) = &rule.pk_format {
            if prefix.is_empty() {
                return Err(format!("policy:table_rules '{tbl}' self_length_prefixed prefix must be non-empty"));
            }
        }
        if let Some(TablePkFormat::CompositeDelimited { delimiter, parts }) = &rule.pk_format {
            if delimiter.is_empty() || parts.is_empty() {
                return Err(format!("policy:table_rules '{tbl}' composite_delimited requires non-empty delimiter and parts"));
            }
        }
    }
    Ok(())
}

fn compile_tag_rules(doc: &PolicyTagRulesDoc) -> Result<Vec<CompiledTagRule>, String> {
    let mut out = Vec::with_capacity(doc.rules.len());
    for rule in &doc.rules {
        if rule.prefix.trim().is_empty() {
            return Err("policy:tag_rules rule prefix must be non-empty".into());
        }
        let syntax_regex = match rule.syntax_regex.as_deref() {
            Some(pat) => Some(CompiledRegex::compile(pat, false)?),
            None => None,
        };
        out.push(CompiledTagRule {
            rule: rule.clone(),
            syntax_regex,
        });
    }
    Ok(out)
}

fn compile_node_rules(doc: &PolicyNodeRulesDoc) -> Result<Vec<CompiledNodeRule>, String> {
    let mut out = Vec::with_capacity(doc.rules.len());
    for rule in &doc.rules {
        if let Some(ref js) = rule.json_schema {
            // Probe schema compilation on an empty object to catch malformed `$ref` / type keywords.
            // (We only reject structural schema errors, not validation failures against `{}`.)
            validate_json_schema_structure(js)?;
        }
        let mut forbid_patterns = Vec::new();
        if let Some(ref fr) = rule.forbid_regex_fields {
            for pat in &fr.patterns {
                forbid_patterns.push(CompiledRegex::compile(pat, fr.case_insensitive)?);
            }
        }
        if let Some(ref lock_rule) = rule.unique_active_lock {
            if lock_rule.paths_field.trim().is_empty() || lock_rule.mode_field.trim().is_empty() {
                return Err("policy:node_rules unique_active_lock requires non-empty paths_field and mode_field".into());
            }
        }
        out.push(CompiledNodeRule {
            rule: rule.clone(),
            forbid_patterns,
        });
    }
    Ok(out)
}

fn validate_json_schema_structure(schema: &Value) -> Result<(), String> {
    if !schema.is_object() && !schema.is_boolean() {
        return Err("policy:node_rules json_schema must be a JSON object or boolean".into());
    }
    let tmp_kind = NodeKind::parse("policy_probe")?;
    let mut ns = NodeSchema::new(tmp_kind);
    ns.json_schema = Some(schema.clone());
    // `GraphSchemaRegistry::register_node` runs `CompiledNodeSchema::compile`, validating `$ref`,
    // `type`, `required`, `properties`, `allOf`/`anyOf`/`oneOf`, `minLength`/`maxLength`, etc.
    let mut probe = GraphSchemaRegistry::new();
    probe.register_node(ns)?;
    let _ = validate_json_schema;
    Ok(())
}

fn validate_edge_rules_doc(doc: &PolicyEdgeRulesDoc) -> Result<(), String> {
    for (kind, rule) in &doc.rules {
        if kind.trim().is_empty() {
            return Err("policy:edge_rules edge kind must be non-empty".into());
        }
        if let Some(ref acy) = rule.acyclic {
            if acy.max_depth == 0 || acy.max_depth > 256 {
                return Err(format!("policy:edge_rules '{kind}' acyclic.max_depth must be in 1..=256"));
            }
            if acy.max_visited == 0 || acy.max_visited > 10_000 {
                return Err(format!("policy:edge_rules '{kind}' acyclic.max_visited must be in 1..=10000"));
            }
        }
        if let Some(ref fdp) = rule.forbid_dst_prefixes_when_src_tags {
            match fdp {
                ForbidDstPrefixesWhenSrcTags::Map(m) => {
                    for (tag, prefixes) in m {
                        if tag.trim().is_empty() || prefixes.iter().any(|p| p.trim().is_empty()) {
                            return Err(format!(
                                "policy:edge_rules '{kind}' forbid_dst_prefixes_when_src_tags entries must be non-empty"
                            ));
                        }
                    }
                }
                ForbidDstPrefixesWhenSrcTags::Rules(rs) => {
                    for r in rs {
                        if r.src_tags.is_empty()
                            || r.src_tags.iter().any(|t| t.trim().is_empty())
                            || r.dst_prefixes.is_empty()
                            || r.dst_prefixes.iter().any(|p| p.trim().is_empty())
                        {
                            return Err(format!(
                                "policy:edge_rules '{kind}' forbid_dst_prefixes_when_src_tags rules require non-empty src_tags and dst_prefixes"
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_state_machine_doc(doc: &PolicyStateMachineDoc) -> Result<(), String> {
    for sm in &doc.machines {
        if sm.kind.trim().is_empty() || sm.tag_prefix.trim().is_empty() {
            return Err("policy:state_machine requires non-empty kind and tag_prefix".into());
        }
    }
    Ok(())
}

/// Validates a list of lock glob paths using bounded pure-Rust glob parsing.
pub fn validate_lock_globs(lock_id: &str, paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Err(format!("lock node '{lock_id}' must declare non-empty paths"));
    }
    for pat in paths {
        validate_lock_glob(pat)
            .map_err(|e| format!("invalid path glob '{pat}' on '{lock_id}': {e}"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Packages W3.2b (FB-3): Strict policy:* overlay composition & deprecated_schemas.json
// ---------------------------------------------------------------------------

pub const DEPRECATED_SCHEMAS_SCHEMA_VERSION: u32 = 1;
const DEPRECATED_JSON_SCHEMA_KEY: &str = "deprecated";
const DEPRECATED_EDGE_MARKER_SUFFIX: &str = "._deprecated";
const MAX_POLICY_OVERLAY_KEYS: usize = 8;

/// Complete 8-document declarative `policy:*` bundle (`ALL_POLICY_NODE_IDS`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PolicyDocBundle {
    pub protected_writes: PolicyProtectedWritesDoc,
    pub rbac: PolicyRbacDoc,
    pub graph_schema: PolicyGraphSchemaDoc,
    pub table_rules: PolicyTableRulesDoc,
    pub tag_rules: PolicyTagRulesDoc,
    pub node_rules: PolicyNodeRulesDoc,
    pub edge_rules: PolicyEdgeRulesDoc,
    pub state_machine: PolicyStateMachineDoc,
}

impl PolicyDocBundle {
    pub fn to_raw_docs(&self) -> Result<BTreeMap<String, Value>, String> {
        let mut docs = BTreeMap::new();
        docs.insert(
            POLICY_PROTECTED_WRITES.to_string(),
            serde_json::to_value(&self.protected_writes).map_err(|e| e.to_string())?,
        );
        docs.insert(POLICY_RBAC.to_string(), serde_json::to_value(&self.rbac).map_err(|e| e.to_string())?);
        docs.insert(
            POLICY_GRAPH_SCHEMA.to_string(),
            serde_json::to_value(&self.graph_schema).map_err(|e| e.to_string())?,
        );
        docs.insert(
            POLICY_TABLE_RULES.to_string(),
            serde_json::to_value(&self.table_rules).map_err(|e| e.to_string())?,
        );
        docs.insert(
            POLICY_TAG_RULES.to_string(),
            serde_json::to_value(&self.tag_rules).map_err(|e| e.to_string())?,
        );
        docs.insert(
            POLICY_NODE_RULES.to_string(),
            serde_json::to_value(&self.node_rules).map_err(|e| e.to_string())?,
        );
        docs.insert(
            POLICY_EDGE_RULES.to_string(),
            serde_json::to_value(&self.edge_rules).map_err(|e| e.to_string())?,
        );
        docs.insert(
            POLICY_STATE_MACHINE.to_string(),
            serde_json::to_value(&self.state_machine).map_err(|e| e.to_string())?,
        );
        Ok(docs)
    }

    pub fn from_raw_docs(docs: &BTreeMap<String, Value>) -> Result<Self, String> {
        CompiledPolicyBundle::from_raw_docs(docs)?;
        let mut out = Self::default();
        if let Some(v) = docs.get(POLICY_PROTECTED_WRITES) {
            out.protected_writes = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        }
        if let Some(v) = docs.get(POLICY_RBAC) {
            out.rbac = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        }
        if let Some(v) = docs.get(POLICY_GRAPH_SCHEMA) {
            out.graph_schema = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        }
        if let Some(v) = docs.get(POLICY_TABLE_RULES) {
            out.table_rules = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        }
        if let Some(v) = docs.get(POLICY_TAG_RULES) {
            out.tag_rules = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        }
        if let Some(v) = docs.get(POLICY_NODE_RULES) {
            out.node_rules = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        }
        if let Some(v) = docs.get(POLICY_EDGE_RULES) {
            out.edge_rules = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        }
        if let Some(v) = docs.get(POLICY_STATE_MACHINE) {
            out.state_machine = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        }
        Ok(out)
    }

    pub fn compile(&self) -> Result<CompiledPolicyBundle, String> {
        let raw = self.to_raw_docs()?;
        CompiledPolicyBundle::from_raw_docs(&raw)
    }
}

/// Host-owned retained read-only/deprecated schemas for uninstalled namespaces with live Store data
/// (`packages/.generated/deprecated_schemas.json`, `specs/packages.md` §§3.1, 4.5.4, 5.2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeprecatedNamespaceSchemas {
    pub nodes: Vec<DeclarativeNodeSchema>,
    pub edges: Vec<EdgeSchema>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeprecatedSchemasDoc {
    pub schema_version: u32,
    #[serde(default)]
    pub namespaces: BTreeMap<String, DeprecatedNamespaceSchemas>,
}

impl Default for DeprecatedSchemasDoc {
    fn default() -> Self {
        Self {
            schema_version: DEPRECATED_SCHEMAS_SCHEMA_VERSION,
            namespaces: BTreeMap::new(),
        }
    }
}

/// Returns `true` when a `DeclarativeNodeSchema` is marked read-only/deprecated.
pub fn is_deprecated_node_schema(schema: &DeclarativeNodeSchema) -> bool {
    schema
        .json_schema
        .as_ref()
        .and_then(|v| v.get(DEPRECATED_JSON_SCHEMA_KEY))
        .and_then(Value::as_bool)
        == Some(true)
}

/// Marks a `DeclarativeNodeSchema` stub as read-only/deprecated without changing wire struct fields.
pub fn mark_node_schema_deprecated(schema: &mut DeclarativeNodeSchema) {
    match &mut schema.json_schema {
        Some(Value::Object(obj)) => {
            obj.insert(DEPRECATED_JSON_SCHEMA_KEY.to_string(), Value::Bool(true));
        }
        _ => {
            schema.json_schema = Some(json!({
                "type": "object",
                DEPRECATED_JSON_SCHEMA_KEY: true
            }));
        }
    }
}

impl DeprecatedSchemasDoc {
    pub fn parse_json(raw: &str) -> Result<Self, PkgError> {
        let val: Value = serde_json::from_str(raw).map_err(|e| {
            PkgError::at(PkgErrorCode::SchemaInvalid, "deprecated_schemas.json", format!("invalid deprecated_schemas.json: {e}"))
        })?;
        if has_proto_key(&val, 0) {
            return Err(PkgError::at(PkgErrorCode::SchemaInvalid, "deprecated_schemas.json", "deprecated_schemas.json contains forbidden prototype key"));
        }
        let doc: Self = serde_json::from_value(val).map_err(|e| {
            PkgError::at(PkgErrorCode::SchemaInvalid, "deprecated_schemas.json", format!("invalid deprecated_schemas.json: {e}"))
        })?;
        if doc.schema_version != DEPRECATED_SCHEMAS_SCHEMA_VERSION {
            return Err(PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "deprecated_schemas.json.schema_version",
                format!("unsupported deprecated_schemas.json schema_version {} (expected {DEPRECATED_SCHEMAS_SCHEMA_VERSION})", doc.schema_version),
            ));
        }
        for (ns, entry) in &doc.namespaces {
            validate_overlay_namespace(ns, true)?;
            let dot_pfx = format!("{ns}.");
            for n in &entry.nodes {
                if !n.kind.as_str().starts_with(&dot_pfx)
                    || n.id_prefix.as_deref().is_some_and(|p| !is_ns_colon_prefix(ns, p))
                {
                    return Err(PkgError::at(PkgErrorCode::ScopeEscape, "deprecated_schemas.json", format!("deprecated node schema '{}' escapes namespace '{ns}'", n.kind)));
                }
            }
            for e in &entry.edges {
                if !e.kind.as_str().starts_with(&dot_pfx) {
                    return Err(PkgError::at(PkgErrorCode::ScopeEscape, "deprecated_schemas.json", format!("deprecated edge schema '{}' escapes namespace '{ns}'", e.kind)));
                }
            }
        }
        Ok(doc)
    }

    pub fn to_json_pretty(&self) -> Result<String, PkgError> {
        serde_json::to_string_pretty(self).map_err(|e| {
            PkgError::at(
                PkgErrorCode::SchemaInvalid,
                "deprecated_schemas.json",
                format!("failed to serialize deprecated_schemas.json: {e}"),
            )
        })
    }

    /// Extracts deprecated `<ns>.*` stubs already stored in `policy:graph_schema` so recomposition
    /// retains historical schemas even if `.generated/deprecated_schemas.json` was cleared or run on
    /// another host.
    pub fn extract_from_graph_schema(gs: &PolicyGraphSchemaDoc) -> Self {
        let mut out = Self::default();
        let mut active_namespaces = BTreeSet::new();
        for n in &gs.nodes {
            if let Some((ns, _)) = n.kind.as_str().split_once('.') {
                if is_deprecated_node_schema(n) {
                    out.namespaces
                        .entry(ns.to_string())
                        .or_default()
                        .nodes
                        .push(n.clone());
                } else {
                    active_namespaces.insert(ns.to_string());
                }
            }
        }
        for e in &gs.edges {
            if let Some((ns, _)) = e.kind.as_str().split_once('.') {
                if out.namespaces.contains_key(ns) && !active_namespaces.contains(ns) {
                    out.namespaces
                        .entry(ns.to_string())
                        .or_default()
                        .edges
                        .push(e.clone());
                }
            }
        }
        out.canonicalize();
        out
    }

    /// Returns the deterministic union of `self` and `other` (sorted by namespace and kind).
    pub fn union_with(&self, other: &Self) -> Self {
        let mut out = self.clone();
        for (ns, rhs) in &other.namespaces {
            let dst = out.namespaces.entry(ns.clone()).or_default();
            for n in &rhs.nodes {
                let mut marked = n.clone();
                mark_node_schema_deprecated(&mut marked);
                if !dst.nodes.iter().any(|cur| cur.kind == marked.kind) {
                    dst.nodes.push(marked);
                }
            }
            for e in &rhs.edges {
                if !dst.edges.iter().any(|cur| cur.kind == e.kind) {
                    dst.edges.push(e.clone());
                }
            }
        }
        out.canonicalize();
        out
    }

    /// Captures all `<ns>.*` node/edge schemas from `bundle` as read-only/deprecated stubs.
    pub fn deprecate_namespace(&mut self, ns: &str, bundle: &PolicyDocBundle) {
        let dot_pfx = format!("{ns}.");
        let entry = self.namespaces.entry(ns.to_string()).or_default();
        for n in &bundle.graph_schema.nodes {
            if n.kind.as_str().starts_with(&dot_pfx) {
                let mut stub = n.clone();
                mark_node_schema_deprecated(&mut stub);
                if let Some(cur) = entry.nodes.iter_mut().find(|c| c.kind == stub.kind) {
                    *cur = stub;
                } else {
                    entry.nodes.push(stub);
                }
            }
        }
        for e in &bundle.graph_schema.edges {
            if e.kind.as_str().starts_with(&dot_pfx)
                && !entry.edges.iter().any(|cur| cur.kind == e.kind)
            {
                entry.edges.push(e.clone());
            }
        }
        if entry.nodes.is_empty() && !entry.edges.is_empty() {
            if let Ok(marker_kind) = NodeKind::parse(&format!("{ns}{DEPRECATED_EDGE_MARKER_SUFFIX}"))
            {
                let mut marker = DeclarativeNodeSchema {
                    kind: marker_kind,
                    required_fields: BTreeSet::new(),
                    field_types: BTreeMap::new(),
                    deny_unknown_fields: false,
                    allowed_status_tags: BTreeSet::new(),
                    require_status_tag: false,
                    json_schema: None,
                    id_regex: None,
                    id_prefix: None,
                    field_equals_id_suffix: Vec::new(),
                    exempt_tags: BTreeSet::new(),
                };
                mark_node_schema_deprecated(&mut marker);
                entry.nodes.push(marker);
            }
        }
        if entry.nodes.is_empty() && entry.edges.is_empty() {
            self.namespaces.remove(ns);
        } else {
            self.canonicalize();
        }
    }

    pub fn remove_namespace(&mut self, ns: &str) {
        self.namespaces.remove(ns);
    }

    fn canonicalize(&mut self) {
        self.namespaces.retain(|_, v| !v.nodes.is_empty() || !v.edges.is_empty());
        for entry in self.namespaces.values_mut() {
            for n in &mut entry.nodes {
                mark_node_schema_deprecated(n);
            }
            entry.nodes.sort_by(|a, b| a.kind.cmp(&b.kind));
            entry.edges.sort_by(|a, b| a.kind.cmp(&b.kind));
        }
    }
}

fn overlay_denied(path: impl Into<String>, msg: impl Into<String>) -> PkgError {
    PkgError::at(PkgErrorCode::OverlayDenied, path, msg)
}

fn validate_overlay_namespace(ns: &str, allow_ring1a: bool) -> Result<(), PkgError> {
    validate_package_namespace(ns, allow_ring1a, false, &[])?;
    if is_builtin_store_table(ns) {
        return Err(PkgError::at(PkgErrorCode::ReservedName, "namespace", format!("overlay namespace '{ns}' is reserved")));
    }
    Ok(())
}

fn is_ns_colon_item(ns: &str, val: &str) -> bool {
    let pfx = format!("{ns}:");
    val.starts_with(&pfx)
        && val.len() > pfx.len()
        && !val.chars().any(char::is_control)
        && !val.contains('*')
}

fn is_ns_colon_prefix(ns: &str, val: &str) -> bool {
    let pfx = format!("{ns}:");
    val.starts_with(&pfx) && !val.chars().any(char::is_control) && !val.contains('*')
}

fn is_ns_dot_item(ns: &str, val: &str) -> bool {
    let pfx = format!("{ns}.");
    val.starts_with(&pfx)
        && val.len() > pfx.len()
        && !val.chars().any(char::is_control)
        && !val.contains('*')
}

fn is_ns_dot_prefix(ns: &str, val: &str) -> bool {
    let pfx = format!("{ns}.");
    val.starts_with(&pfx) && !val.chars().any(char::is_control) && !val.contains('*')
}

fn is_ns_table(ns: &str, tbl: &str) -> bool {
    let pfx = format!("{ns}_");
    tbl.starts_with(&pfx)
        && tbl.len() > pfx.len()
        && tbl.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !is_reserved_core_table(tbl)
        && !is_builtin_store_table(tbl)
}

fn has_table_key_ci<V>(map: &BTreeMap<String, V>, tbl: &str) -> bool {
    map.keys().any(|k| k.trim().eq_ignore_ascii_case(tbl.trim()))
}

fn is_rbac_system_table(rbac: &PolicyRbacDoc, tbl: &str) -> bool {
    let eq = |t: &str| t.trim().eq_ignore_ascii_case(tbl.trim());
    rbac.acl_tables.iter().any(|t| eq(t))
        || rbac.members_table.as_deref().is_some_and(eq)
        || rbac.scope_acl_table.as_deref().is_some_and(eq)
        || rbac.elevations_table.as_deref().is_some_and(eq)
}

fn is_ns_scope_id(ns: &str, scope: &str) -> bool {
    (scope == ns || is_ns_colon_item(ns, scope) || is_ns_dot_item(ns, scope))
        && !scope.chars().any(char::is_control)
}

fn extend_unique_strings(dst: &mut Vec<String>, src: Vec<String>) {
    for item in src {
        if !dst.contains(&item) {
            dst.push(item);
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOverlayArrayEntry {
    id: String,
    body: Value,
}

/// Parses a package `policy_overlay` JSON document (object keyed by `policy:*` or array of
/// `{ id, body }`) fail-closed into a `BTreeMap<String, Value>`.
pub fn parse_policy_overlay_value(root: &Value) -> Result<BTreeMap<String, Value>, PkgError> {
    if has_proto_key(root, 0) {
        return Err(overlay_denied("policy_overlay", "policy overlay contains forbidden prototype key"));
    }
    let mut out = BTreeMap::new();
    match root {
        Value::Object(map) => {
            if map.len() > MAX_POLICY_OVERLAY_KEYS {
                return Err(overlay_denied(
                    "policy_overlay",
                    "policy overlay contains too many entries",
                ));
            }
            for (k, v) in map {
                if !is_declarative_policy_node_id(k) {
                    return Err(overlay_denied(
                        format!("policy_overlay.{k}"),
                        format!("overlay contains unknown policy key '{k}'"),
                    ));
                }
                if !v.is_object() {
                    return Err(overlay_denied(
                        format!("policy_overlay.{k}"),
                        format!("overlay document '{k}' must be a JSON object"),
                    ));
                }
                out.insert(k.clone(), v.clone());
            }
        }
        Value::Array(arr) => {
            if arr.len() > MAX_POLICY_OVERLAY_KEYS {
                return Err(overlay_denied(
                    "policy_overlay",
                    "policy overlay contains too many entries",
                ));
            }
            let entries: Vec<RawOverlayArrayEntry> =
                serde_json::from_value(root.clone()).map_err(|e| {
                    overlay_denied("policy_overlay", format!("invalid overlay array: {e}"))
                })?;
            for entry in entries {
                if !is_declarative_policy_node_id(&entry.id) {
                    return Err(overlay_denied(
                        format!("policy_overlay.{}", entry.id),
                        format!("overlay contains unknown policy id '{}'", entry.id),
                    ));
                }
                if !entry.body.is_object() {
                    return Err(overlay_denied(
                        format!("policy_overlay.{}", entry.id),
                        format!("overlay document '{}' must be a JSON object", entry.id),
                    ));
                }
                if out.insert(entry.id.clone(), entry.body).is_some() {
                    return Err(overlay_denied(
                        format!("policy_overlay.{}", entry.id),
                        format!("overlay contains duplicate policy entry '{}'", entry.id),
                    ));
                }
            }
        }
        _ => {
            return Err(overlay_denied(
                "policy_overlay",
                "policy overlay must be a JSON object keyed by policy:* or array of {id, body}",
            ));
        }
    }
    Ok(out)
}

fn check_ns_all<'a, I>(items: I, pred: impl Fn(&str) -> bool, path: &str, expect: &str) -> Result<(), PkgError>
where
    I: IntoIterator<Item = &'a String>,
{
    for item in items {
        if !pred(item) {
            return Err(overlay_denied(path, format!("entry '{item}' must be {expect}")));
        }
    }
    Ok(())
}

/// Strictly validates and applies a single package's `<ns>`-scoped `policy:*` overlay onto
/// `bundle` (`specs/packages.md` §4.5.4 `FB-3`). Atomic: on error `bundle` is left unmodified.
pub fn apply_bundle_overlay_strict(
    bundle: &mut PolicyDocBundle,
    namespace: &str,
    overlay: &BTreeMap<String, Value>,
) -> Result<(), PkgError> {
    validate_overlay_namespace(namespace, false)?;
    let mut staged = bundle.clone();
    for (id, body) in overlay {
        if has_proto_key(body, 0) {
            return Err(overlay_denied(format!("policy_overlay.{id}"), format!("overlay '{id}' contains forbidden prototype key")));
        }
        let Some(obj) = body.as_object() else {
            return Err(overlay_denied(format!("policy_overlay.{id}"), format!("overlay '{id}' must be a JSON object")));
        };
        let parse_err = |e: serde_json::Error| {
            overlay_denied(format!("policy_overlay.{id}"), format!("overlay '{namespace}' failed schema for '{id}': {e}"))
        };
        match id.as_str() {
            POLICY_PROTECTED_WRITES => {
                if obj.get("replace_defaults") == Some(&Value::Bool(true)) {
                    return Err(overlay_denied("policy:protected_writes.replace_defaults", "cannot set replace_defaults = true"));
                }
                if obj.get("enforce_leases") == Some(&Value::Bool(false)) {
                    return Err(overlay_denied("policy:protected_writes.enforce_leases", "cannot weaken enforce_leases to false"));
                }
                let ov: PolicyProtectedWritesDoc = serde_json::from_value(body.clone()).map_err(parse_err)?;
                if ov.replace_defaults {
                    return Err(overlay_denied("policy:protected_writes.replace_defaults", "cannot set replace_defaults = true"));
                }
                let ns_tag = format!("'{namespace}:*'");
                let ns_pfx = format!("'{namespace}:' prefix");
                let ns_tbl = format!("'{namespace}_*' non-core table");
                let ns_kind = format!("'{namespace}.*'");
                let ns_ev = format!("'{namespace}.' prefix");
                check_ns_all(&ov.protected_node_tags, |s| is_ns_colon_item(namespace, s), "policy:protected_writes.protected_node_tags", &ns_tag)?;
                check_ns_all(&ov.protected_node_id_prefixes, |s| is_ns_colon_prefix(namespace, s), "policy:protected_writes.protected_node_id_prefixes", &ns_pfx)?;
                check_ns_all(&ov.protected_tag_prefixes, |s| is_ns_colon_prefix(namespace, s), "policy:protected_writes.protected_tag_prefixes", &ns_pfx)?;
                check_ns_all(&ov.human_only_tables, |s| is_ns_table(namespace, s), "policy:protected_writes.human_only_tables", &ns_tbl)?;
                check_ns_all(&ov.self_pk_tables, |s| is_ns_table(namespace, s), "policy:protected_writes.self_pk_tables", &ns_tbl)?;
                check_ns_all(&ov.caller_subject_edge_kinds, |s| is_ns_dot_item(namespace, s), "policy:protected_writes.caller_subject_edge_kinds", &ns_kind)?;
                check_ns_all(&ov.non_delegable_tags, |s| is_ns_colon_item(namespace, s), "policy:protected_writes.non_delegable_tags", &ns_tag)?;
                check_ns_all(&ov.delegable_tag_prefixes, |s| is_ns_colon_prefix(namespace, s), "policy:protected_writes.delegable_tag_prefixes", &ns_pfx)?;
                check_ns_all(&ov.mutable_tag_prefixes, |s| is_ns_colon_prefix(namespace, s), "policy:protected_writes.mutable_tag_prefixes", &ns_pfx)?;
                check_ns_all(&ov.store_mutable_tag_prefixes, |s| is_ns_colon_prefix(namespace, s), "policy:protected_writes.store_mutable_tag_prefixes", &ns_pfx)?;
                check_ns_all(&ov.self_target_event_prefixes, |s| is_ns_dot_prefix(namespace, s), "policy:protected_writes.self_target_event_prefixes", &ns_ev)?;
                check_ns_all(&ov.isolated_edge_kinds, |s| is_ns_dot_item(namespace, s), "policy:protected_writes.isolated_edge_kinds", &ns_kind)?;

                let pw = &mut staged.protected_writes;
                pw.enforce_leases |= ov.enforce_leases;
                pw.protected_node_tags.extend(ov.protected_node_tags);
                extend_unique_strings(&mut pw.protected_node_id_prefixes, ov.protected_node_id_prefixes);
                extend_unique_strings(&mut pw.protected_tag_prefixes, ov.protected_tag_prefixes);
                pw.human_only_tables.extend(ov.human_only_tables);
                pw.self_pk_tables.extend(ov.self_pk_tables);
                pw.caller_subject_edge_kinds.extend(ov.caller_subject_edge_kinds);
                pw.non_delegable_tags.extend(ov.non_delegable_tags);
                extend_unique_strings(&mut pw.delegable_tag_prefixes, ov.delegable_tag_prefixes);
                extend_unique_strings(&mut pw.mutable_tag_prefixes, ov.mutable_tag_prefixes);
                extend_unique_strings(&mut pw.store_mutable_tag_prefixes, ov.store_mutable_tag_prefixes);
                extend_unique_strings(&mut pw.self_target_event_prefixes, ov.self_target_event_prefixes);
                pw.isolated_edge_kinds.extend(ov.isolated_edge_kinds);
            }
            POLICY_RBAC => {
                const ALLOWED_RBAC_KEYS: &[&str] = &[
                    "restricted_read_tables", "table_rules", "node_kind_rules",
                    "node_id_prefix_rules", "event_rules", "scope_acl_rules",
                ];
                for key in obj.keys() {
                    if !ALLOWED_RBAC_KEYS.contains(&key.as_str()) {
                        return Err(overlay_denied(format!("policy:rbac.{key}"), format!("cannot mutate global policy:rbac field '{key}'")));
                    }
                }
                let ov: PolicyRbacDoc = serde_json::from_value(body.clone()).map_err(parse_err)?;
                check_ns_all(&ov.restricted_read_tables, |s| is_ns_table(namespace, s) && !is_rbac_system_table(&staged.rbac, s), "policy:rbac.restricted_read_tables", "namespace table")?;
                for (tbl, rule) in ov.table_rules {
                    if !is_ns_table(namespace, &tbl) || is_rbac_system_table(&staged.rbac, &tbl) || has_table_key_ci(&staged.rbac.table_rules, &tbl) {
                        return Err(overlay_denied("policy:rbac.table_rules", format!("invalid or duplicate table_rules '{tbl}'")));
                    }
                    staged.rbac.table_rules.insert(tbl, rule);
                }
                for (kind, rule) in ov.node_kind_rules {
                    if !is_ns_dot_item(namespace, &kind) || staged.rbac.node_kind_rules.contains_key(&kind) {
                        return Err(overlay_denied("policy:rbac.node_kind_rules", format!("invalid or duplicate node_kind_rules '{kind}'")));
                    }
                    staged.rbac.node_kind_rules.insert(kind, rule);
                }
                for (pfx, rule) in ov.node_id_prefix_rules {
                    if !is_ns_colon_prefix(namespace, &pfx) || staged.rbac.node_id_prefix_rules.contains_key(&pfx) {
                        return Err(overlay_denied("policy:rbac.node_id_prefix_rules", format!("invalid or duplicate node_id_prefix_rules '{pfx}'")));
                    }
                    staged.rbac.node_id_prefix_rules.insert(pfx, rule);
                }
                for (ev, rule) in ov.event_rules {
                    if !is_ns_dot_prefix(namespace, &ev)
                        || rule.require_atomic_table_op.as_ref().is_some_and(|a| !is_ns_table(namespace, &a.table))
                        || staged.rbac.event_rules.contains_key(&ev)
                    {
                        return Err(overlay_denied("policy:rbac.event_rules", format!("invalid or duplicate event_rules '{ev}'")));
                    }
                    staged.rbac.event_rules.insert(ev, rule);
                }
                for (scope_id, rule) in ov.scope_acl_rules {
                    if !is_ns_scope_id(namespace, &scope_id)
                        || rule.parent_scope_id.as_deref().is_some_and(|p| !is_ns_scope_id(namespace, p))
                        || staged.rbac.scope_acl_rules.contains_key(&scope_id)
                    {
                        return Err(overlay_denied("policy:rbac.scope_acl_rules", format!("invalid or duplicate scope_acl_rules '{scope_id}'")));
                    }
                    staged.rbac.scope_acl_rules.insert(scope_id, rule);
                }
                staged.rbac.restricted_read_tables.extend(ov.restricted_read_tables);
            }
            POLICY_GRAPH_SCHEMA => {
                if obj.get("enforce_registered_schemas") == Some(&Value::Bool(false)) {
                    return Err(overlay_denied("policy:graph_schema.enforce_registered_schemas", "cannot weaken enforce_registered_schemas to false"));
                }
                if obj.get("require_non_empty_edge_kinds") == Some(&Value::Bool(false)) {
                    return Err(overlay_denied("policy:graph_schema.require_non_empty_edge_kinds", "cannot weaken require_non_empty_edge_kinds to false"));
                }
                if obj.get("warn_only") == Some(&Value::Bool(true)) {
                    return Err(overlay_denied("policy:graph_schema.warn_only", "cannot set warn_only = true"));
                }
                let ov: PolicyGraphSchemaDoc = serde_json::from_value(body.clone()).map_err(parse_err)?;
                check_ns_all(&ov.isolated_edge_kinds, |s| is_ns_dot_item(namespace, s), "policy:graph_schema.isolated_edge_kinds", "namespace edge kind")?;
                let deprecated_edges: BTreeSet<String> = DeprecatedSchemasDoc::extract_from_graph_schema(&bundle.graph_schema)
                    .namespaces.get(namespace).map(|d| d.edges.iter().map(|e| e.kind.to_string()).collect()).unwrap_or_default();
                let reactivating = !ov.nodes.is_empty() || !ov.edges.is_empty();
                for ns_schema in ov.nodes {
                    if !is_ns_dot_item(namespace, ns_schema.kind.as_str())
                        || ns_schema.id_prefix.as_deref().is_some_and(|p| !is_ns_colon_prefix(namespace, p))
                    {
                        return Err(overlay_denied("policy:graph_schema.nodes", format!("node schema '{}' escapes '{namespace}'", ns_schema.kind)));
                    }
                    if let Some(existing) = staged.graph_schema.nodes.iter_mut().find(|c| c.kind == ns_schema.kind) {
                        if is_deprecated_node_schema(existing) {
                            *existing = ns_schema;
                        } else {
                            return Err(overlay_denied("policy:graph_schema.nodes", format!("cannot overwrite existing node schema '{}'", ns_schema.kind)));
                        }
                    } else {
                        staged.graph_schema.nodes.push(ns_schema);
                    }
                }
                for es in ov.edges {
                    if !is_ns_dot_item(namespace, es.kind.as_str()) {
                        return Err(overlay_denied("policy:graph_schema.edges", format!("edge schema '{}' escapes '{namespace}'", es.kind)));
                    }
                    if let Some(existing) = staged.graph_schema.edges.iter_mut().find(|c| c.kind == es.kind) {
                        if deprecated_edges.contains(es.kind.as_str()) {
                            *existing = es;
                        } else {
                            return Err(overlay_denied("policy:graph_schema.edges", format!("cannot overwrite existing edge schema '{}'", es.kind)));
                        }
                    } else {
                        staged.graph_schema.edges.push(es);
                    }
                }
                if reactivating {
                    let marker = format!("{namespace}{DEPRECATED_EDGE_MARKER_SUFFIX}");
                    staged.graph_schema.nodes.retain(|n| !(n.kind.as_str() == marker && is_deprecated_node_schema(n)));
                }
                staged.graph_schema.enforce_registered_schemas |= ov.enforce_registered_schemas;
                staged.graph_schema.require_non_empty_edge_kinds |= ov.require_non_empty_edge_kinds;
                extend_unique_strings(&mut staged.graph_schema.isolated_edge_kinds, ov.isolated_edge_kinds);
            }
            POLICY_TABLE_RULES => {
                let ov: PolicyTableRulesDoc = serde_json::from_value(body.clone()).map_err(parse_err)?;
                for (tbl, rule) in ov.tables {
                    if !is_ns_table(namespace, &tbl) || is_rbac_system_table(&staged.rbac, &tbl) || has_table_key_ci(&staged.table_rules.tables, &tbl) {
                        return Err(overlay_denied("policy:table_rules.tables", format!("invalid or duplicate table rule '{tbl}'")));
                    }
                    staged.table_rules.tables.insert(tbl, rule);
                }
            }
            POLICY_TAG_RULES => {
                let ov: PolicyTagRulesDoc = serde_json::from_value(body.clone()).map_err(parse_err)?;
                for rule in ov.rules {
                    if !is_ns_colon_prefix(namespace, &rule.prefix) || staged.tag_rules.rules.iter().any(|c| c.prefix == rule.prefix) {
                        return Err(overlay_denied("policy:tag_rules.rules", format!("invalid or duplicate tag rule '{}'", rule.prefix)));
                    }
                    staged.tag_rules.rules.push(rule);
                }
            }
            POLICY_NODE_RULES => {
                let ov: PolicyNodeRulesDoc = serde_json::from_value(body.clone()).map_err(parse_err)?;
                for rule in ov.rules {
                    if (rule.selector.kinds.is_empty() && rule.selector.id_prefixes.is_empty())
                        || !rule.selector.kinds.iter().all(|k| is_ns_dot_item(namespace, k))
                        || !rule.selector.id_prefixes.iter().all(|p| is_ns_colon_prefix(namespace, p))
                    {
                        return Err(overlay_denied("policy:node_rules.rules", format!("node rule selector must be non-empty and confined to '{namespace}'")));
                    }
                    staged.node_rules.rules.push(rule);
                }
            }
            POLICY_EDGE_RULES => {
                let ov: PolicyEdgeRulesDoc = serde_json::from_value(body.clone()).map_err(parse_err)?;
                for (kind, rule) in ov.rules {
                    if !is_ns_dot_item(namespace, &kind) || staged.edge_rules.rules.contains_key(&kind) {
                        return Err(overlay_denied("policy:edge_rules.rules", format!("invalid or duplicate edge rule '{kind}'")));
                    }
                    staged.edge_rules.rules.insert(kind, rule);
                }
            }
            POLICY_STATE_MACHINE => {
                let ov: PolicyStateMachineDoc = serde_json::from_value(body.clone()).map_err(parse_err)?;
                for sm in ov.machines {
                    let valid_tag = sm.tag_prefix == "status:" || is_ns_colon_prefix(namespace, &sm.tag_prefix);
                    if !is_ns_dot_item(namespace, &sm.kind)
                        || !valid_tag
                        || staged.state_machine.machines.iter().any(|c| c.kind == sm.kind && c.tag_prefix == sm.tag_prefix)
                    {
                        return Err(overlay_denied("policy:state_machine.machines", format!("invalid or duplicate state machine ({}, {})", sm.kind, sm.tag_prefix)));
                    }
                    staged.state_machine.machines.push(sm);
                }
            }
            other => return Err(overlay_denied(format!("policy_overlay.{other}"), format!("unknown policy document '{other}'"))),
        }
    }
    staged.compile().map_err(|e| overlay_denied("policy_overlay", format!("composed policy invalid after '{namespace}' overlay: {e}")))?;
    *bundle = staged;
    Ok(())
}

/// Parses and strictly applies `overlay_json` for `namespace` onto `bundle`.
pub fn apply_overlay_json_strict(
    bundle: &mut PolicyDocBundle,
    namespace: &str,
    overlay_json: &Value,
) -> Result<(), PkgError> {
    let overlay = parse_policy_overlay_value(overlay_json)?;
    apply_bundle_overlay_strict(bundle, namespace, &overlay)
}

/// Deterministically recomposes a `PolicyDocBundle` from `base` + retained deprecated schemas (for
/// namespaces not present in active `overlays`) + `overlays` folded in lexicographic `namespace` order.
pub fn recompose_policy_bundle_strict(
    base: &PolicyDocBundle,
    overlays: &[PolicyOverlayEntry],
    deprecated: &DeprecatedSchemasDoc,
) -> Result<PolicyDocBundle, PkgError> {
    let mut sorted: Vec<&PolicyOverlayEntry> = overlays.iter().collect();
    sorted.sort_by(|a, b| a.namespace.cmp(&b.namespace));

    let mut seen_ns = Vec::<&str>::with_capacity(sorted.len());
    for entry in &sorted {
        let ns = entry.namespace.as_str();
        validate_overlay_namespace(ns, false)?;
        if seen_ns.contains(&ns) {
            return Err(overlay_denied(
                "policy_overlay",
                format!("duplicate active overlay for namespace '{ns}'"),
            ));
        }
        validate_namespace_underscore_prefix_free(ns, &seen_ns, false)?;
        seen_ns.push(ns);
    }

    let active_set: BTreeSet<&str> = seen_ns.iter().copied().collect();
    let mut out = base.clone();

    // Fold retained read-only/deprecated stubs in deterministic namespace/kind order for
    // namespaces that do NOT have an active overlay superseding them.
    for (ns, stubs) in &deprecated.namespaces {
        if active_set.contains(ns.as_str()) {
            continue;
        }
        validate_overlay_namespace(ns, true)?;
        validate_namespace_underscore_prefix_free(ns, &seen_ns, false)?;
        let dot_pfx = format!("{ns}.");
        let mut nodes = stubs.nodes.clone();
        nodes.sort_by(|a, b| a.kind.cmp(&b.kind));
        for mut n in nodes {
            if !n.kind.as_str().starts_with(&dot_pfx)
                || n.id_prefix.as_deref().is_some_and(|p| !is_ns_colon_prefix(ns, p))
            {
                return Err(PkgError::at(PkgErrorCode::ScopeEscape, "deprecated_schemas.json", format!("deprecated node schema '{}' escapes namespace '{ns}'", n.kind)));
            }
            mark_node_schema_deprecated(&mut n);
            if let Some(cur) = out.graph_schema.nodes.iter_mut().find(|c| c.kind == n.kind) {
                if is_deprecated_node_schema(cur) {
                    *cur = n;
                }
            } else {
                out.graph_schema.nodes.push(n);
            }
        }
        let mut edges = stubs.edges.clone();
        edges.sort_by(|a, b| a.kind.cmp(&b.kind));
        for e in edges {
            if !e.kind.as_str().starts_with(&dot_pfx) {
                return Err(PkgError::at(
                    PkgErrorCode::ScopeEscape,
                    "deprecated_schemas.json",
                    format!("deprecated edge schema '{}' escapes namespace '{ns}'", e.kind),
                ));
            }
            if !out.graph_schema.edges.iter().any(|c| c.kind == e.kind) {
                out.graph_schema.edges.push(e);
            }
        }
    }

    for entry in sorted {
        apply_overlay_json_strict(&mut out, &entry.namespace, &entry.overlay_json)?;
    }

    out.compile().map_err(|e| {
        overlay_denied("policy_overlay", format!("recomposed policy failed compilation: {e}"))
    })?;
    Ok(out)
}

/// Checks if `store` currently contains any live `<ns>.*` nodes or `<ns>.*` edges.
pub fn store_has_live_namespace_data(store: &Store, namespace: &str) -> Result<bool, PkgError> {
    let dot_pfx = format!("{namespace}.");
    let tag_counts = store.tag_counts(Some(&dot_pfx)).map_err(|e| {
        overlay_denied("store", format!("failed to query live tags for '{namespace}': {e}"))
    })?;
    if tag_counts.iter().any(|tc| tc.count > 0) {
        return Ok(true);
    }
    let colon_pfx = format!("{namespace}:");
    let colon_counts = store.tag_counts(Some(&colon_pfx)).map_err(|e| {
        overlay_denied("store", format!("failed to query live tags for '{namespace}': {e}"))
    })?;
    if colon_counts.iter().any(|tc| tc.count > 0) {
        return Ok(true);
    }
    let gs_node = store.node_get(POLICY_GRAPH_SCHEMA).map_err(|e| {
        overlay_denied("store", format!("failed to read {POLICY_GRAPH_SCHEMA}: {e}"))
    })?;
    if let Some(node) = gs_node.filter(|n| !n.deleted) {
        let gs: PolicyGraphSchemaDoc = serde_json::from_value(node.body).map_err(|e| {
            overlay_denied("store", format!("invalid {POLICY_GRAPH_SCHEMA}: {e}"))
        })?;
        for n in &gs.nodes {
            if n.kind.as_str().starts_with(&dot_pfx) {
                let found = store
                    .node_query(NodeQuery { tags: vec![n.kind.to_string()], limit: Some(1), ..Default::default() })
                    .map_err(|e| overlay_denied("store", e))?;
                if !found.is_empty() {
                    return Ok(true);
                }
            }
        }
        for e in &gs.edges {
            if e.kind.as_str().starts_with(&dot_pfx) {
                let edges = store.edge_list_kind(None, None, Some(e.kind.as_str())).map_err(|err| overlay_denied("store", err))?;
                if !edges.is_empty() {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn read_policy_snapshot(store: &Store) -> Result<BTreeMap<String, Option<Node>>, PkgError> {
    let mut snapshot = BTreeMap::new();
    for id in ALL_POLICY_NODE_IDS {
        let node = store.node_get(id).map_err(|e| overlay_denied(id, format!("node_get('{id}') failed: {e}")))?;
        snapshot.insert(id.to_string(), node);
    }
    Ok(snapshot)
}

fn commit_policy_bundle_cas_from_snapshot(
    store: &Store,
    caller: &Caller,
    bundle: &PolicyDocBundle,
    caller_is_owner: bool,
    snapshot: &BTreeMap<String, Option<Node>>,
    pin_graph_schema: bool,
) -> Result<usize, PkgError> {
    if !caller_is_owner || !is_human_principal(&caller.principal) {
        return Err(overlay_denied("caller", "policy:* overlay recomposition requires authenticated human Owner"));
    }
    let docs = bundle.to_raw_docs().map_err(|e| overlay_denied("policy_overlay", e))?;
    CompiledPolicyBundle::from_raw_docs(&docs).map_err(|e| overlay_denied("policy_overlay", e))?;

    let (mut preconditions, mut ops) = (Vec::new(), Vec::new());
    let expected_tags = vec!["policy".to_string()];
    let mut pinned_gs = false;

    for id in ALL_POLICY_NODE_IDS {
        let body = docs.get(id).ok_or_else(|| overlay_denied(id, format!("missing policy document '{id}'")))?;
        let existing = snapshot.get(id).and_then(Option::as_ref);
        if existing.is_some_and(|n| !n.deleted && n.tags == expected_tags && &n.body == body) {
            continue;
        }
        pinned_gs |= id == POLICY_GRAPH_SCHEMA;
        preconditions.push(Precondition::NodeVersion { id: id.to_string(), expected: existing.map_or(0, |n| n.version) });
        ops.push(CommitOp::PutNode { id: Some(id.to_string()), tags: expected_tags.clone(), owner: OMITTED_ACTOR.to_string(), body: body.clone() });
    }
    if ops.is_empty() {
        return Ok(0);
    }
    if pin_graph_schema && !pinned_gs {
        let gs_ver = snapshot.get(POLICY_GRAPH_SCHEMA).and_then(Option::as_ref).map_or(0, |n| n.version);
        preconditions.push(Precondition::NodeVersion { id: POLICY_GRAPH_SCHEMA.to_string(), expected: gs_ver });
    }
    let updated = ops.len();
    store.commit_as(caller, &preconditions, &ops).map_err(|e| overlay_denied("policy:*", format!("CAS commit rejected: {e}")))?;
    Ok(updated)
}

/// Atomically commits modified `policy:*` documents in `bundle` using `Precondition::NodeVersion`
/// CAS, returning the number of `policy:*` documents updated/created.
pub fn commit_policy_bundle_cas(
    store: &Store,
    caller: &Caller,
    bundle: &PolicyDocBundle,
    caller_is_owner: bool,
) -> Result<usize, PkgError> {
    if !caller_is_owner || !is_human_principal(&caller.principal) {
        return Err(overlay_denied("caller", "policy:* overlay recomposition requires authenticated human Owner"));
    }
    let snapshot = read_policy_snapshot(store)?;
    commit_policy_bundle_cas_from_snapshot(store, caller, bundle, caller_is_owner, &snapshot, false)
}

/// Deterministic Store + `deprecated_schemas.json` recomposition for install/upgrade/uninstall:
/// unions `file_deprecated` with any deprecated stubs already stored in `Store`'s `policy:graph_schema`,
/// optionally captures deprecated stubs for `uninstalling_ns` if `enforce_registered_schemas` is on
/// and live `<ns>.*` data exists, recomposes `PolicyDocBundle`, and commits via `Precondition::NodeVersion` CAS.
pub fn recompose_and_commit_policy_cas(
    store: &Store,
    caller: &Caller,
    caller_is_owner: bool,
    base: &PolicyDocBundle,
    overlays: &[PolicyOverlayEntry],
    file_deprecated: &DeprecatedSchemasDoc,
    uninstalling_ns: Option<&str>,
) -> Result<(PolicyDocBundle, DeprecatedSchemasDoc, usize), PkgError> {
    if !caller_is_owner || !is_human_principal(&caller.principal) {
        return Err(overlay_denied(
            "caller",
            "policy:* overlay recomposition requires authenticated human Owner",
        ));
    }

    let snapshot = read_policy_snapshot(store)?;
    let mut current_raw = BTreeMap::new();
    for (id, node_opt) in &snapshot {
        if let Some(node) = node_opt.as_ref().filter(|n| !n.deleted) {
            current_raw.insert(id.clone(), node.body.clone());
        }
    }
    let current_bundle = if current_raw.is_empty() {
        base.clone()
    } else {
        PolicyDocBundle::from_raw_docs(&current_raw)
            .map_err(|e| overlay_denied("policy:*", format!("invalid current Store policy: {e}")))?
    };

    let store_deprecated = DeprecatedSchemasDoc::extract_from_graph_schema(&current_bundle.graph_schema);
    let mut merged_deprecated = file_deprecated.union_with(&store_deprecated);

    if let Some(ns) = uninstalling_ns {
        validate_overlay_namespace(ns, false)?;
        if current_bundle.graph_schema.enforce_registered_schemas
            && store_has_live_namespace_data(store, ns)?
        {
            merged_deprecated.deprecate_namespace(ns, &current_bundle);
        } else {
            merged_deprecated.remove_namespace(ns);
        }
    }

    for entry in overlays {
        merged_deprecated.remove_namespace(&entry.namespace);
    }

    let recomposed = recompose_policy_bundle_strict(base, overlays, &merged_deprecated)?;
    let changed = commit_policy_bundle_cas_from_snapshot(store, caller, &recomposed, caller_is_owner, &snapshot, true)?;
    Ok((recomposed, merged_deprecated, changed))
}

/// Enforces read-only/deprecated `<ns>.*` schemas in `DeclarativePolicyValidator::validate_graph_schema`
/// (`reads pass, new writes fail`).
pub(super) fn check_deprecated_graph_writes(
    gs: &PolicyGraphSchemaDoc,
    eval: &super::engine::CommitEvalContext<'_>,
) -> Result<(), CommitError> {
    let deprecated_nodes: Vec<&DeclarativeNodeSchema> = gs.nodes.iter().filter(|n| is_deprecated_node_schema(n)).collect();
    if deprecated_nodes.is_empty() {
        return Ok(());
    }
    let active_namespaces: BTreeSet<&str> = gs.nodes.iter()
        .filter(|n| !is_deprecated_node_schema(n))
        .filter_map(|n| n.kind.as_str().split_once('.').map(|(ns, _)| ns))
        .collect();
    let deprecated_namespaces: BTreeSet<&str> = deprecated_nodes.iter()
        .filter_map(|n| n.kind.as_str().split_once('.').map(|(ns, _)| ns))
        .filter(|ns| !active_namespaces.contains(ns))
        .collect();

    for anon in &eval.anon_nodes {
        for dn in &deprecated_nodes {
            if anon.tags.iter().any(|t| t == dn.kind.as_str()) {
                return Err(CommitError::Validation(format!("policy_engine: schema for node kind '{}' is deprecated and read-only", dn.kind)));
            }
        }
    }
    let all_nids: BTreeSet<&str> = eval.staged_nodes.keys().chain(eval.prior_nodes.keys()).map(String::as_str).collect();
    for nid in all_nids {
        let touched = eval.ops.iter().any(|op| match op {
            CommitOp::PutNode { id: Some(id), .. } => id.trim() == nid,
            CommitOp::PatchNode { id, .. }
            | CommitOp::DeleteNode { id, .. }
            | CommitOp::AddTags { id, .. }
            | CommitOp::RemoveTags { id, .. } => id.trim() == nid,
            _ => false,
        });
        if !touched {
            continue;
        }
        let prior = eval.prior_nodes.get(nid).and_then(Option::as_ref).filter(|n| !n.deleted);
        let staged = eval.staged_nodes.get(nid).and_then(Option::as_ref);
        if prior.is_none() && staged.is_none() {
            continue;
        }
        for dn in &deprecated_nodes {
            let has_tag = |n: Option<&Node>| n.is_some_and(|nd| nd.tags.iter().any(|t| t == dn.kind.as_str()));
            let matches_pfx = dn.id_prefix.as_deref().is_some_and(|p| nid.starts_with(p));
            if has_tag(prior) || has_tag(staged) || matches_pfx {
                return Err(CommitError::Validation(format!("policy_engine: schema for node kind '{}' is deprecated and read-only", dn.kind)));
            }
        }
    }
    for (_, _, kind) in eval.added_edges.iter().chain(&eval.deleted_edges) {
        if let Some((ns, _)) = kind.split_once('.') {
            if deprecated_namespaces.contains(ns) {
                return Err(CommitError::Validation(format!("policy_engine: edge kind '{kind}' belongs to deprecated read-only namespace '{ns}'")));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod overlay_tests {
    use super::*;
    use crate::memory::in_memory_store;

    fn baseline_bundle() -> PolicyDocBundle {
        let mut b = PolicyDocBundle::default();
        b.protected_writes.enforce_leases = true;
        b.protected_writes.protected_node_tags.insert("policy".into());
        b.protected_writes.protected_node_id_prefixes.push("policy:".into());
        b.protected_writes.protected_tag_prefixes.push("role:".into());
        b.protected_writes.human_only_tables.insert("store_members".into());
        b.rbac.enabled = true;
        b.rbac.node_kind_rules.insert(
            "policy".into(),
            RbacNodeRule { min_write_role: Some(PolicyRole::Owner), ..Default::default() },
        );
        b.rbac.node_id_prefix_rules.insert(
            "policy:".into(),
            RbacNodeRule { min_write_role: Some(PolicyRole::Owner), ..Default::default() },
        );
        b.rbac.table_rules.insert("alpha_existing".into(), RbacTableRule::default());
        b.rbac.acl_tables.insert("alpha_acl".into());
        b.table_rules.tables.insert("alpha_EXISTING_T".into(), TablePolicyRule::default());
        b.graph_schema.enforce_registered_schemas = true;
        b.graph_schema.require_non_empty_edge_kinds = true;
        b.graph_schema.nodes.push(DeclarativeNodeSchema {
            kind: NodeKind::parse("task").unwrap(),
            required_fields: BTreeSet::new(),
            field_types: BTreeMap::new(),
            deny_unknown_fields: false,
            allowed_status_tags: BTreeSet::new(),
            require_status_tag: false,
            json_schema: None,
            id_regex: None,
            id_prefix: Some("task:".into()),
            field_equals_id_suffix: Vec::new(),
            exempt_tags: BTreeSet::new(),
        });
        b.state_machine.machines.push(StateMachineRule {
            kind: "task".into(),
            tag_prefix: "status:".into(),
            single_value: true,
            allowed_values: vec!["todo".into(), "done".into()],
            ..Default::default()
        });
        b
    }

    fn alpha_overlay() -> Value {
        json!({
            "policy:protected_writes": {
                "protected_node_tags": ["alpha:sealed"],
                "protected_node_id_prefixes": ["alpha:"],
                "human_only_tables": ["alpha_audit"],
                "delegable_tag_prefixes": ["alpha:role:"]
            },
            "policy:rbac": {
                "restricted_read_tables": ["alpha_audit"],
                "node_kind_rules": { "alpha.item": { "min_write_role": "agent" } },
                "scope_acl_rules": { "alpha:room": { "isolated": true } }
            },
            "policy:graph_schema": {
                "nodes": [
                    { "kind": "alpha.item", "id_prefix": "alpha:", "required_fields": ["title"], "deny_unknown_fields": true },
                    { "kind": "alpha.free", "required_fields": ["title"] }
                ],
                "edges": [{ "kind": "alpha.links" }]
            },
            "policy:table_rules": { "tables": { "alpha_audit": { "reject_untrusted_provenance": true } } },
            "policy:tag_rules": { "rules": [{ "prefix": "alpha:tag:", "syntax_regex": "^[a-z0-9_]+$" }] },
            "policy:node_rules": { "rules": [{ "selector": { "kinds": ["alpha.item"] }, "forbid_proto_keys": true }] },
            "policy:edge_rules": { "rules": { "alpha.links": { "require_src_exists": true } } },
            "policy:state_machine": {
                "machines": [{ "kind": "alpha.item", "tag_prefix": "status:", "single_value": true, "allowed_values": ["open", "closed"] }]
            }
        })
    }

    fn beta_overlay() -> Value {
        json!({
            "policy:graph_schema": {
                "nodes": [{ "kind": "beta.note", "id_prefix": "beta:", "required_fields": ["body"] }]
            }
        })
    }

    #[test]
    fn strict_overlay_rejects_core_weakening_and_cross_namespace_tampering() {
        let base = baseline_bundle();
        let adversarial = [
            json!({"policy:protected_writes": {"replace_defaults": true}}),
            json!({"policy:protected_writes": {"enforce_leases": false}}),
            json!({"policy:protected_writes": {"protected_node_tags": ["beta:tag"]}}),
            json!({"policy:protected_writes": {"human_only_tables": ["nodes"]}}),
            json!({"policy:protected_writes": {"delegable_tag_prefixes": ["role:"]}}),
            json!({"policy:rbac": {"tenancy": {"mode": "single_user", "owner": "human:eve"}}}),
            json!({"policy:rbac": {"guest_write_allow_tags": ["message"]}}),
            json!({"policy:rbac": {"enforce_scope_acls": false}}),
            json!({"policy:rbac": {"enforce_scope_acls": true}}),
            json!({"policy:rbac": {"table_rules": {"store_members": {}}}}),
            json!({"policy:rbac": {"table_rules": {"alpha_EXISTING": {}}}}),
            json!({"policy:rbac": {"table_rules": {"alpha_existing ": {}}}}),
            json!({"policy:rbac": {"table_rules": {"alpha_acl": {}}}}),
            json!({"policy:table_rules": {"tables": {"alpha_existing_t": {}}}}),
            json!({"policy:table_rules": {"tables": {"alpha_acl": {}}}}),
            json!({"policy:table_rules": {"tables": {"alpha_*": {}}}}),
            json!({"policy:graph_schema": {"nodes": [{"kind": "alpha.p", "json_schema": {"__proto__": {}}}]}}),
            json!({"policy:rbac": {"node_kind_rules": {"beta.item": {}}}}),
            json!({"policy:rbac": {"scope_acl_rules": {"general": {"isolated": false}}}}),
            json!({"policy:graph_schema": {"enforce_registered_schemas": false}}),
            json!({"policy:graph_schema": {"require_non_empty_edge_kinds": false}}),
            json!({"policy:graph_schema": {"warn_only": true}}),
            json!({"policy:graph_schema": {"nodes": [{"kind": "task"}]}}),
            json!({"policy:graph_schema": {"nodes": [{"kind": "beta.item"}]}}),
            json!({"policy:graph_schema": {"nodes": [{"kind": "alpha.item", "id_prefix": "beta:"}]}}),
            json!({"policy:table_rules": {"tables": {"nodes": {}}}}),
            json!({"policy:tag_rules": {"rules": [{"prefix": "status:"}]}}),
            json!({"policy:tag_rules": {"rules": [{"prefix": "alpha:*"}]}}),
            json!({"policy:node_rules": {"rules": [{"forbid_proto_keys": false}]}}),
            json!({"policy:node_rules": {"rules": [{"selector": {"kinds": ["task"]}}]}}),
            json!({"policy:edge_rules": {"rules": {"approves": {}}}}),
            json!({"policy:state_machine": {"machines": [{"kind": "task", "tag_prefix": "status:", "allowed_values": ["hacked"]}]}}),
            json!({"policy:state_machine": {"machines": [{"kind": "alpha.item", "tag_prefix": "role:"}]}}),
        ];
        for bad in adversarial {
            let mut b = base.clone();
            let err = apply_overlay_json_strict(&mut b, "alpha", &bad).unwrap_err();
            assert_eq!(err.code, PkgErrorCode::OverlayDenied, "expected OverlayDenied for {bad}: {err}");
            assert_eq!(b, base, "bundle must remain unchanged on rejected overlay {bad}");
        }

        // Underscore prefix collision (`foo` vs `foo_bar`) & reserved namespace (`wc`, `policy`) rejected.
        let entries = vec![
            PolicyOverlayEntry { package_name: "foo".into(), namespace: "foo".into(), overlay_json: json!({}) },
            PolicyOverlayEntry { package_name: "foo-bar".into(), namespace: "foo_bar".into(), overlay_json: json!({}) },
        ];
        assert_eq!(
            recompose_policy_bundle_strict(&base, &entries, &DeprecatedSchemasDoc::default()).unwrap_err().code,
            PkgErrorCode::ReservedName
        );
        for reserved in ["wc", "policy", "store", "cmd", "core_x", "store_x", "ac_x", "wc_x", "policy_x", "role_x"] {
            let mut b = base.clone();
            assert_eq!(apply_overlay_json_strict(&mut b, reserved, &json!({})).unwrap_err().code, PkgErrorCode::ReservedName, "{reserved}");
        }
        // DeprecatedSchemasDoc rejects proto keys and escaping id_prefix.
        assert!(DeprecatedSchemasDoc::parse_json(r#"{"schema_version":1,"namespaces":{"alpha":{"nodes":[{"kind":"alpha.x","id_prefix":"task:"}]}}}"#).is_err());
        assert!(DeprecatedSchemasDoc::parse_json(r#"{"schema_version":1,"namespaces":{"alpha":{"nodes":[{"kind":"alpha.x","id_prefix":""}]}}}"#).is_err());
        assert!(DeprecatedSchemasDoc::parse_json(r#"{"schema_version":1,"namespaces":{"alpha":{"nodes":[{"kind":"alpha.x","json_schema":{"constructor":{}}}]}}}"#).is_err());
    }

    #[test]
    fn recomposition_commutes_and_deprecated_schemas_persist_readonly_across_later_installs() {
        let base = baseline_bundle();
        let a = PolicyOverlayEntry { package_name: "alpha".into(), namespace: "alpha".into(), overlay_json: alpha_overlay() };
        let b = PolicyOverlayEntry { package_name: "beta".into(), namespace: "beta".into(), overlay_json: beta_overlay() };

        let ab = recompose_policy_bundle_strict(&base, &[a.clone(), b.clone()], &DeprecatedSchemasDoc::default()).unwrap();
        let ba = recompose_policy_bundle_strict(&base, &[b.clone(), a.clone()], &DeprecatedSchemasDoc::default()).unwrap();
        assert_eq!(ab.to_raw_docs().unwrap(), ba.to_raw_docs().unwrap(), "recomposition must be order-independent");

        // Full Store + CAS + deprecated_schemas.json lifecycle (`T-PKG-11`).
        let store = in_memory_store();
        let owner = Caller::new("human:alice");
        let non_owner = Caller::new("agent:w1");

        // Non-owner fails fail-closed with zero Store writes.
        assert_eq!(
            recompose_and_commit_policy_cas(&store, &owner, false, &base, std::slice::from_ref(&a), &DeprecatedSchemasDoc::default(), None).unwrap_err().code,
            PkgErrorCode::OverlayDenied
        );
        assert_eq!(
            recompose_and_commit_policy_cas(&store, &non_owner, true, &base, std::slice::from_ref(&a), &DeprecatedSchemasDoc::default(), None).unwrap_err().code,
            PkgErrorCode::OverlayDenied
        );
        assert!(store.node_get(POLICY_GRAPH_SCHEMA).unwrap().is_none());

        // Owner installs alpha + beta.
        let (_, dep0, updated) = recompose_and_commit_policy_cas(
            &store, &owner, true, &base, &[a.clone(), b.clone()], &DeprecatedSchemasDoc::default(), None,
        ).unwrap();
        assert_eq!(updated, 8);
        assert!(dep0.namespaces.is_empty());

        // Write live alpha.item + unprefixed alpha.free + beta.note nodes + alpha.links edge.
        store.commit_as(&owner, &[], &[
            CommitOp::PutNode { id: Some("alpha:1".into()), tags: vec!["alpha.item".into(), "status:open".into()], owner: OMITTED_ACTOR.into(), body: json!({"title": "Live item"}) },
            CommitOp::PutNode { id: Some("free-1".into()), tags: vec!["alpha.free".into()], owner: OMITTED_ACTOR.into(), body: json!({"title": "Free item"}) },
            CommitOp::PutNode { id: Some("beta:1".into()), tags: vec!["beta.note".into()], owner: OMITTED_ACTOR.into(), body: json!({"body": "Keep active"}) },
            CommitOp::PutEdge { actor: OMITTED_ACTOR.into(), src: "alpha:1".into(), dst: crate::backend::Handle::Node("beta:1".into()), kind: Some("alpha.links".into()) },
        ]).unwrap();

        // Owner uninstalls alpha -> alpha.item becomes read-only/deprecated in Store & deprecated_schemas.json.
        let (_, dep_after_uninstall, _) = recompose_and_commit_policy_cas(
            &store, &owner, true, &base, std::slice::from_ref(&b), &dep0, Some("alpha"),
        ).unwrap();
        assert!(dep_after_uninstall.namespaces.contains_key("alpha"));
        let dep_json = dep_after_uninstall.to_json_pretty().unwrap();
        let dep_reloaded = DeprecatedSchemasDoc::parse_json(&dep_json).unwrap();
        assert_eq!(dep_reloaded, dep_after_uninstall);

        // Reads pass; new writes, patches, deletes, edge deletes, and tag-stripping fail; beta remains active.
        assert!(store.node_get("alpha:1").unwrap().is_some());
        assert!(store.commit_as(&owner, &[], &[CommitOp::PutNode { id: Some("alpha:2".into()), tags: vec!["alpha.item".into()], owner: OMITTED_ACTOR.into(), body: json!({"title": "no"}) }]).is_err());
        assert!(store.commit_as(&owner, &[], &[CommitOp::PatchNode { id: "alpha:1".into(), patch: json!({"title": "no"}), actor: OMITTED_ACTOR.into() }]).is_err());
        assert!(store.commit_as(&owner, &[], &[CommitOp::DeleteNode { id: "alpha:1".into(), actor: OMITTED_ACTOR.into() }]).is_err());
        assert!(store.commit_as(&owner, &[], &[CommitOp::DeleteEdge { actor: OMITTED_ACTOR.into(), src: "alpha:1".into(), dst: crate::backend::Handle::Node("beta:1".into()), kind: Some("alpha.links".into()) }]).is_err());
        assert!(store.commit_as(&owner, &[], &[CommitOp::RemoveTags { id: "free-1".into(), tags: vec!["alpha.free".into()], actor: OMITTED_ACTOR.into() }]).is_err());
        assert!(store.commit_as(&owner, &[], &[CommitOp::PutNode { id: Some("free-1".into()), tags: vec!["other".into()], owner: OMITTED_ACTOR.into(), body: json!({}) }]).is_err());
        // Direct apply_overlay_json_strict onto deprecated stubs reactivates both nodes and edges, and drops ._deprecated marker.
        let mut with_dep = recompose_policy_bundle_strict(&base, &[], &dep_after_uninstall).unwrap();
        apply_overlay_json_strict(&mut with_dep, "alpha", &alpha_overlay()).unwrap();
        let mut edge_only = base.clone();
        let eo_ov = json!({"policy:graph_schema": {"edges": [{"kind": "eo.rel"}]}});
        apply_overlay_json_strict(&mut edge_only, "eo", &eo_ov).unwrap();
        let mut eo_dep = DeprecatedSchemasDoc::default();
        eo_dep.deprecate_namespace("eo", &edge_only);
        let mut eo_re = recompose_policy_bundle_strict(&base, &[], &eo_dep).unwrap();
        apply_overlay_json_strict(&mut eo_re, "eo", &eo_ov).unwrap();
        assert!(!eo_re.graph_schema.nodes.iter().any(|n| n.kind.as_str() == "eo._deprecated"));
        // Stale snapshot CAS rejects concurrent policy:graph_schema drift.
        let stale_snap = read_policy_snapshot(&store).unwrap();
        store.commit_as(&owner, &[], &[CommitOp::PutNode {
            id: Some("beta:2".into()),
            tags: vec!["beta.note".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({"body": "Beta untouched"}),
        }]).unwrap();

        // Install gamma even with an empty file_deprecated (simulating cleared .generated/):
        // Store-retained deprecated stub for alpha is unioned automatically!
        let gamma = PolicyOverlayEntry {
            package_name: "gamma".into(),
            namespace: "gamma".into(),
            overlay_json: json!({"policy:graph_schema": {"nodes": [{"kind": "gamma.run", "id_prefix": "gamma:"}]}}),
        };
        let (_, dep_after_gamma, _) = recompose_and_commit_policy_cas(
            &store, &owner, true, &base, &[b.clone(), gamma.clone()], &DeprecatedSchemasDoc::default(), None,
        ).unwrap();
        assert!(dep_after_gamma.namespaces.contains_key("alpha"));
        assert!(commit_policy_bundle_cas_from_snapshot(&store, &owner, &base, true, &stale_snap, true).is_err());
        assert!(store.node_get("alpha:1").unwrap().is_some());
        assert!(store.commit_as(&owner, &[], &[CommitOp::PutNode {
            id: Some("alpha:3".into()),
            tags: vec!["alpha.item".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({"title": "Still read-only after gamma"}),
        }]).is_err());

        // Re-installing alpha with Owner approval supersedes its deprecated stub cleanly.
        let (_, dep_reinstalled, _) = recompose_and_commit_policy_cas(
            &store, &owner, true, &base, &[a, b, gamma], &dep_after_gamma, None,
        ).unwrap();
        assert!(!dep_reinstalled.namespaces.contains_key("alpha"));
        store.commit_as(&owner, &[], &[CommitOp::PutNode {
            id: Some("alpha:4".into()),
            tags: vec!["alpha.item".into(), "status:open".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({"title": "Active again"}),
        }]).unwrap();
    }
}
