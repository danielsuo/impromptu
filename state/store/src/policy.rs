//! Built-in `ProtectedWrites` (`store.commit.before`, priority `-100`) and per-principal
//! HMAC-SHA256 OOP `store/commit` capability-token authentication.

pub mod engine;
mod engine_rules;
pub mod lease;
pub mod model;
pub mod pattern;
pub mod scope_rbac;
mod tokens;

pub use engine::{
    register_declarative_policy_pipeline, DeclarativePolicyEngine, DeclarativePolicyNormalizer,
    DeclarativePolicyReadAuthorizer, DeclarativePolicyValidator,
    DECLARATIVE_POLICY_NORMALIZER_NAME, DECLARATIVE_POLICY_READ_AUTHORIZER_NAME,
    DECLARATIVE_POLICY_VALIDATOR_NAME,
};
pub use lease::{
    clamp_lease_ttl_ms, is_lease_node_id, lease_commit_normalizer, lease_commit_validator,
    lease_node_kind, parse_lease_node_id, register_lease_commit_pipeline, LeaseGraphNode,
    LeaseNormalizer, LeaseValidator, DEFAULT_LEASE_TTL_MS, LEASE_COMPLETED_TAG, LEASE_ID_PREFIX,
    LEASE_NODE_KIND, LEASE_NORMALIZER_NAME, LEASE_RESERVED_NAMESPACE, LEASE_VALIDATOR_NAME,
    MAX_LEASE_TTL_MS, MIN_LEASE_TTL_MS,
};
pub use impromptu_core::pkg::PolicyOverlayEntry;
pub use model::{
    apply_bundle_overlay_strict, apply_overlay_json_strict, commit_policy_bundle_cas,
    is_deprecated_node_schema, is_host_seal_key_self_access, is_policy_node_id,
    mark_node_schema_deprecated,
    parse_policy_overlay_value, recompose_and_commit_policy_cas, recompose_policy_bundle_strict,
    store_has_live_namespace_data, validate_lock_globs, AclScopeColRule, AcyclicEdgeRule,
    AtomicTableOpCheck, BlobRefAclRule, BlockTagsWhileOpenEdgesRule, BodyFieldPrefixRoleRule,
    CompiledGraphNodeSchema, CompiledNodeRule, CompiledPolicyBundle, CompiledTagRule,
    DeclarativeNodeSchema, DeprecatedNamespaceSchemas, DeprecatedSchemasDoc, EdgePolicyRule,
    FieldIdSuffixRule, ForbidDstPrefixRule, ForbidDstPrefixesWhenSrcTags, ForbidRegexFieldsRule,
    ForbidSelfExemptRule, NodePolicyRule, NodeSelector, PartyThresholds, PkPartKind,
    PolicyDocBundle, PolicyEdgeRulesDoc, PolicyGraphSchemaDoc, PolicyNodeRulesDoc,
    PolicyProtectedWritesDoc, PolicyProvenance, PolicyRbacDoc, PolicyRole, PolicyStateMachineDoc,
    PolicyTableRulesDoc, PolicyTagRulesDoc, RbacEventRule, RbacNodeRule,
    RbacTableRule, RequireFieldIfTagRule, RequireIncomingEdgesRule,
    RequireLinkedNodeOrFieldRule, RoleGatedKindsRule, SchemaFromFieldRule, ScopeAclRule,
    normalize_policy_rbac_body, resolve_solo_seed_owner_from_rbac, StateMachineRule, StoreRoster,
    TableFkLookup, TableOpKind, TablePkFormat, TablePkPart,
    TablePolicyRule,
    TagNamespaceRule, UniqueActiveLockRule, ALL_POLICY_NODE_IDS, DEPRECATED_SCHEMAS_SCHEMA_VERSION,
    POLICY_EDGE_RULES, POLICY_GRAPH_SCHEMA, POLICY_ID_PREFIX, POLICY_NODE_RULES,
    POLICY_PROTECTED_WRITES, POLICY_RBAC, POLICY_STATE_MACHINE, POLICY_TABLE_RULES,
    POLICY_TAG_RULES,
};
pub(crate) use scope_rbac::{
    closed_subscription, execute_scoped_active_nodes_page, execute_scoped_read,
    execute_scoped_try_read_table_spec, lookup_scoped_commit_dedupe, prepare_scoped_commit,
    read_scope_descriptor_with, resolve_deleted_node_scope, spawn_scoped_subscription,
    stamp_event_payload_scope, stamp_table_event_payload_scope, verify_commit_result_in_scope,
};
pub use scope_rbac::{
    approval_vote_node_id, check_backend_targeted_read, compute_effective_eligible, edge_scope_id,
    eval_scope_access_sync, evaluate_approval_tally, evaluate_scope_chain, event_scope_id,
    is_scope_policy_node_id, node_scope_id, parse_scope_acl_entry, parse_scope_descriptor,
    parse_scope_policy_node_id, scope_descriptor_node_id, scope_policy_node_id,
    verify_scope_token_live, ApprovalPolicy, ApprovalRule, ApprovalTallyOutcome, ApprovalVerdict,
    ApprovalVoteBody, EffectiveScopeEval, ScopeAclEntry, ScopeDescriptor, ScopeOpKind,
    ScopePolicyNodeRef, ScopeReadAuthorizer, ScopeSubject, MAX_SCOPE_INHERITANCE_HOPS,
    MAX_SCOPE_POLICY_KEY_LEN, OPAQUE_PERMISSION_DENIED, POLICY_SCOPE_PREFIX,
    SCOPE_READ_AUTHORIZER_NAME,
};
pub(crate) use tokens::{ct_eq_32, decode_hex_32, validate_scope_attenuation};
pub use tokens::{
    generate_store_secret, hmac_sha256, is_store_secret_env, is_strict_child_scope,
    mint_child_scope_token, mint_delegated_tag_token, mint_delegated_tag_token_with_rules,
    mint_scope_token, mint_store_auth_token, normalize_auth_scope, read_admin_token_env,
    read_admin_token_file, scope_id_tag, socket_admin_token_path, validate_scope_id,
    verify_delegated_tag_token, verify_delegated_tag_token_with_rules, verify_scope_token,
    verify_store_auth_token, write_admin_token_file, ScopeError, ScopeToken, ScopeTokenClaims,
    DEFAULT_SCOPE_ID, INITIAL_SCOPE_EPOCH, MAX_SCOPE_ID_LEN, MAX_SCOPE_TOKEN_ID_LEN,
    SCOPE_ID_FIELD, SCOPE_ID_TAG_PREFIX, SCOPE_TOKEN_PREFIX,
};

use crate::backend::{
    is_actor_principal, is_agent_principal, is_human_principal, is_store_principal, normalize_tag,
    normalize_tags, validate_edge_kind, validate_put_edge_kind, CommitError, CommitOp, Edge, Handle,
    Node, NodeTagEntry, Precondition, SqlVal, OMITTED_ACTOR,
};
use crate::orm::{
    EdgeSchema, GraphSchemaHandle, GraphSchemaRegistry, NodeSchema, TypedEdge, TypedNode,
};
use crate::pipeline::{CommitValidateContext, CommitValidator, CommitValidatorHandle};
use crate::store::Store;
use impromptu_core::{state_get_typed, Context, Func, Output, Plugin, StateFn};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Privileged `role:*` tags that only a `human:*` caller (or internal `"store"`) may grant
/// and that can never be delegated via self-node tag delegation.
pub use impromptu_core::state::{
    actor_has_fork_marker, can_act_in_owner_namespace, check_controller_conflict,
    controller_of_backend, controller_of_state, count_distinct_approvers_backend,
    effective_controller_backend, effective_controller_state, format_state_node_id,
    has_fork_suffix, host_protected_writes_rules, immediate_parent_agents,
    is_authorized_self_target_caller, is_reserved_member_id, is_valid_handle_segment,
    node_has_visibility_marker, owned_agent_namespace_owner, parse_actor_state_node_id,
    parse_owned_agent_id, validate_member_id, validate_team_agent_id,
    value_has_visibility_marker, ProtectedWritesRules, DEFAULT_AUTH_SCOPE,
    MAX_AGENT_PRINCIPAL_LEN, MAX_MEMBER_ID_LEN, MAX_OWNED_AGENT_LOCAL_LEN, MAX_TEAM_AGENT_ID_LEN,
    OWNER_HANDLE_DELIM, PERMISSION_DENIED_PREFIX, PRIVILEGED_ROLE_TAGS, PROTECTED_WRITES_PLUGIN,
    PROTECTED_WRITES_PRIORITY, RESERVED_MEMBER_IDS, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
    STORE_DELEGATED_TAG_SCOPE_PREFIX, STORE_META_NODE_ID,
};

/// Single authoritative, immutable agent-ownership edge kind (mirrors
/// [`impromptu_core::state::EDGE_KIND_OWNED_BY`]; kept as a `const &str` literal in `plugins/` so
/// static `TypedEdge::KIND` ↔ TS `CANONICAL_WRITE_EDGE_KINDS` parity scans resolve it directly).
pub const EDGE_KIND_OWNED_BY: &str = "owned_by";
const _: () = {
    let (a, b) = (EDGE_KIND_OWNED_BY.as_bytes(), impromptu_core::state::EDGE_KIND_OWNED_BY.as_bytes());
    assert!(a.len() == b.len());
    let mut i = 0;
    while i < a.len() {
        assert!(a[i] == b[i]);
        i += 1;
    }
};

#[derive(Debug, Clone, Default)]
struct PolicyEngineHandle(Arc<DeclarativePolicyEngine>);

impl PartialEq for PolicyEngineHandle {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for PolicyEngineHandle {}

/// Configurable `store.commit.before` write-protection policy (`impl core::Plugin`).
///
/// The mechanism is domain-free; default rule sets come from
/// [`host_protected_writes_rules`] and can be extended via
/// [`ProtectedWrites::with_rules`] or cleared via [`ProtectedWrites::empty`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProtectedWrites {
    pub protected_node_tags: BTreeSet<String>,
    pub protected_node_id_prefixes: Vec<String>,
    pub protected_tag_prefixes: Vec<String>,
    pub human_only_tables: BTreeSet<String>,
    pub self_pk_tables: BTreeSet<String>,
    pub actor_subject_edge_kinds: BTreeSet<String>,
    pub privileged_role_tags: BTreeSet<String>,
    pub delegable_tag_prefixes: Vec<String>,
    pub mutable_tag_prefixes: Vec<String>,
    pub store_mutable_tag_prefixes: Vec<String>,
    pub self_target_event_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "schema_handle_is_inactive")]
    schema_registry: GraphSchemaHandle,
    #[serde(skip)]
    validators: CommitValidatorHandle,
    #[serde(skip)]
    policy_engine: PolicyEngineHandle,
}

fn schema_handle_is_inactive(handle: &GraphSchemaHandle) -> bool {
    handle.snapshot().is_inactive()
}

/// Collects sorted, deduplicated, normalized visibility markers from `tags`,
/// `body["visibility"]`, and `body["tags"]` (lowercased, `visibility:` prefix
/// stripped, and `owner-only` canonicalized to `owner_only`).
pub fn node_visibility_markers(tags: &[String], body: &serde_json::Value) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut push = |raw: &str| {
        let low = raw.trim().to_ascii_lowercase();
        let bare = low.strip_prefix("visibility:").unwrap_or(&low).trim();
        if bare.is_empty() {
            return;
        }
        if bare == "owner-only" {
            out.insert("owner_only".to_string());
        } else {
            out.insert(bare.to_string());
        }
    };
    let push_tag = |raw: &str, push: &mut dyn FnMut(&str)| {
        let low = raw.trim().to_ascii_lowercase();
        if let Some(rest) = low.strip_prefix("visibility:") {
            push(rest);
        }
    };
    for t in tags {
        push_tag(t, &mut push);
    }
    match body.get("visibility") {
        Some(serde_json::Value::String(s)) => push(s),
        Some(serde_json::Value::Array(arr)) => {
            for s in arr.iter().filter_map(serde_json::Value::as_str) {
                push(s);
            }
        }
        _ => {}
    }
    if let Some(arr) = body.get("tags").and_then(serde_json::Value::as_array) {
        for t in arr.iter().filter_map(serde_json::Value::as_str) {
            push_tag(t, &mut push);
        }
    }
    out.into_iter().collect()
}

/// Denies mutations/probes targeting an existing active visibility-restricted node (`SingleUser`
/// helper; `ProtectedWrites` evaluates `Owner`-only privilege on `MultiUser` stores internally):
/// - `visibility:owner_only` / `visibility:owner-only` requires `store` or `human:*`.
/// - `visibility:private` / `visibility:self` requires `store` or `node.owner == caller`.
pub fn check_node_visibility_write(caller: &str, node: &Node) -> Result<(), CommitError> {
    let c = caller.trim();
    check_node_visibility_write_priv(c, node, is_store_principal(c) || is_human_principal(c))
}

fn check_node_visibility_write_priv(caller: &str, node: &Node, is_privileged: bool) -> Result<(), CommitError> {
    let is_store = is_store_principal(caller);
    if (node_has_visibility_marker(node, "owner_only")
        || node_has_visibility_marker(node, "owner-only"))
        && !is_privileged
        && !is_host_seal_key_self_access(caller, &node.id, &node.owner)
    {
        return Err(deny(format!(
            "caller '{caller}' cannot modify owner-only node '{}'",
            node.id
        )));
    }
    if (node_has_visibility_marker(node, "private") || node_has_visibility_marker(node, "self"))
        && !is_store
        && node.owner != caller
    {
        return Err(deny(format!(
            "caller '{caller}' cannot modify private node '{}'",
            node.id
        )));
    }
    Ok(())
}

fn check_node_vis_opaque(caller: &str, node: &Node, is_privileged: bool) -> Result<(), CommitError> {
    check_node_visibility_write_priv(caller, node, is_privileged)
        .map_err(|_| CommitError::PermissionDenied(super::policy::OPAQUE_PERMISSION_DENIED.to_string()))
}

fn tags_have_owner_only(tags: &[String]) -> bool {
    node_visibility_markers(tags, &serde_json::Value::Null)
        .iter()
        .any(|m| m == "owner_only")
}

/// Requires an exact single-prefix `visibility:owner_only` or `visibility:owner-only` tag so
/// malformed double-prefixed tags cannot satisfy the write gate while bypassing `Node::has_tag`.
fn has_canonical_owner_only_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| {
        normalize_tag(t)
            .is_ok_and(|n| matches!(n.as_str(), "visibility:owner_only" | "visibility:owner-only"))
    })
}

/// Denies any node mutation on `system:host_seal_key` from callers other than unscoped
/// `agent:lead` (returning [`OPAQUE_PERMISSION_DENIED`] for unprivileged non-`agent:lead` callers
/// so absent and present denials match).
fn check_host_seal_key_callers(
    caller: &str,
    is_privileged: bool,
    has_scope_token: bool,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    if caller == model::HOST_SEAL_KEY_WRITER_PRINCIPAL && !has_scope_token {
        return Ok(());
    }
    let touches = ops.iter().any(|op| {
        let target = match op {
            CommitOp::PutNode { id, .. } => id.as_deref().map(str::trim),
            CommitOp::PatchNode { id, .. }
            | CommitOp::DeleteNode { id, .. }
            | CommitOp::AddTags { id, .. }
            | CommitOp::RemoveTags { id, .. } => Some(id.trim()),
            _ => None,
        };
        target == Some(model::HOST_SEAL_KEY_NODE_ID)
    });
    if !touches {
        return Ok(());
    }
    if !is_privileged && caller != model::HOST_SEAL_KEY_WRITER_PRINCIPAL {
        return Err(CommitError::PermissionDenied(
            OPAQUE_PERMISSION_DENIED.to_string(),
        ));
    }
    if has_scope_token && caller == model::HOST_SEAL_KEY_WRITER_PRINCIPAL {
        return Err(deny(format!(
            "scope-bound caller '{caller}' cannot modify '{}'",
            model::HOST_SEAL_KEY_NODE_ID
        )));
    }
    Err(deny(format!(
        "caller '{caller}' cannot modify '{}' (writable solely by {})",
        model::HOST_SEAL_KEY_NODE_ID,
        model::HOST_SEAL_KEY_WRITER_PRINCIPAL
    )))
}

impl From<ProtectedWritesRules> for ProtectedWrites {
    fn from(r: ProtectedWritesRules) -> Self {
        Self {
            protected_node_tags: r.protected_node_tags,
            protected_node_id_prefixes: r.protected_node_id_prefixes,
            protected_tag_prefixes: r.protected_tag_prefixes,
            human_only_tables: r.human_only_tables,
            self_pk_tables: r.self_pk_tables,
            actor_subject_edge_kinds: r.caller_subject_edge_kinds,
            privileged_role_tags: r.non_delegable_tags,
            delegable_tag_prefixes: r.delegable_tag_prefixes,
            mutable_tag_prefixes: r.mutable_tag_prefixes,
            store_mutable_tag_prefixes: r.store_mutable_tag_prefixes,
            self_target_event_prefixes: r.self_target_event_prefixes,
            schema_registry: GraphSchemaHandle::default(),
            validators: CommitValidatorHandle::default(),
            policy_engine: PolicyEngineHandle::default(),
        }
    }
}

impl Default for ProtectedWrites {
    fn default() -> Self {
        Self::from(host_protected_writes_rules())
    }
}

impl ProtectedWrites {
    pub fn empty() -> Self {
        Self::from(ProtectedWritesRules::default())
    }

    pub fn extend_rules(&mut self, rules: ProtectedWritesRules) {
        self.protected_node_tags.extend(rules.protected_node_tags);
        for p in rules.protected_node_id_prefixes {
            if !self.protected_node_id_prefixes.contains(&p) {
                self.protected_node_id_prefixes.push(p);
            }
        }
        for p in rules.protected_tag_prefixes {
            if !self.protected_tag_prefixes.contains(&p) {
                self.protected_tag_prefixes.push(p);
            }
        }
        self.human_only_tables.extend(rules.human_only_tables);
        self.self_pk_tables.extend(rules.self_pk_tables);
        self.actor_subject_edge_kinds
            .extend(rules.caller_subject_edge_kinds);
        self.privileged_role_tags.extend(rules.non_delegable_tags);
        for p in rules.delegable_tag_prefixes {
            if !self.delegable_tag_prefixes.contains(&p) {
                self.delegable_tag_prefixes.push(p);
            }
        }
        for p in rules.mutable_tag_prefixes {
            if !self.mutable_tag_prefixes.contains(&p) {
                self.mutable_tag_prefixes.push(p);
            }
        }
        for p in rules.store_mutable_tag_prefixes {
            if !self.store_mutable_tag_prefixes.contains(&p) {
                self.store_mutable_tag_prefixes.push(p);
            }
        }
        for p in rules.self_target_event_prefixes {
            if !self.self_target_event_prefixes.contains(&p) {
                self.self_target_event_prefixes.push(p);
            }
        }
    }

    pub fn with_rules(mut self, rules: ProtectedWritesRules) -> Self {
        self.extend_rules(rules);
        self
    }

    pub fn with_schema_registry(self, registry: GraphSchemaRegistry) -> Self {
        self.schema_registry.replace(registry);
        self
    }

    pub fn schema_registry(&self) -> GraphSchemaRegistry {
        (*self.schema_registry.snapshot()).clone()
    }

    pub fn register_node_schema(&self, schema: NodeSchema) -> Result<(), String> {
        self.schema_registry.try_mutate(|reg| reg.register_node(schema))
    }

    pub fn register_edge_schema(&self, schema: EdgeSchema) -> Result<(), String> {
        self.schema_registry.try_mutate(|reg| reg.register_edge(schema))
    }

    pub fn register_typed_node<T: TypedNode>(&self) -> Result<(), String> {
        self.schema_registry.try_mutate(GraphSchemaRegistry::register_typed_node::<T>)
    }

    pub fn register_typed_edge<E: TypedEdge>(&self) -> Result<(), String> {
        self.schema_registry.try_mutate(GraphSchemaRegistry::register_typed_edge::<E>)
    }

    pub fn set_enforce_registered_schemas(&self, enforce: bool) {
        self.schema_registry.mutate(|reg| reg.enforce_registered_schemas = enforce);
    }

    pub fn set_require_non_empty_edge_kinds(&self, require: bool) {
        self.schema_registry.mutate(|reg| reg.require_non_empty_edge_kinds = require);
    }

    pub fn set_schema_warn_only(&self, warn_only: bool) {
        self.schema_registry.mutate(|reg| reg.warn_only = warn_only);
    }

    /// Registers a read-only [`CommitValidator`] executed inside this `ProtectedWrites`
    /// hook without adding an extra `store.commit.before` hook.
    pub fn register_commit_validator(
        &self,
        validator: Arc<dyn CommitValidator>,
    ) -> Result<(), String> {
        self.validators.register(validator)
    }

    pub fn has_commit_validator(&self, name: &str) -> bool {
        self.validators.has(name)
    }

    pub fn commit_validator_names(&self) -> Vec<String> {
        self.validators.names()
    }

    pub(crate) fn schema_handle(&self) -> GraphSchemaHandle {
        self.schema_registry.share()
    }

    pub(crate) fn set_schema_handle(&mut self, handle: GraphSchemaHandle) {
        self.schema_registry = handle;
    }

    pub(crate) fn validator_handle(&self) -> CommitValidatorHandle {
        self.validators.share()
    }

    pub(crate) fn set_validator_handle(&mut self, handle: CommitValidatorHandle) {
        self.validators = handle;
    }

    pub(crate) fn policy_engine(&self) -> Arc<DeclarativePolicyEngine> {
        Arc::clone(&self.policy_engine.0)
    }

    pub(crate) fn set_policy_engine(&mut self, engine: Arc<DeclarativePolicyEngine>) {
        self.policy_engine = PolicyEngineHandle(engine);
    }

    pub(crate) fn shared_clone(&self) -> Self {
        let mut out = self.clone();
        out.schema_registry = self.schema_registry.share();
        out.validators = self.validators.share();
        out.policy_engine = self.policy_engine.clone();
        out
    }

    pub fn is_delegable_tag(&self, tag: &str) -> bool {
        let clean = tag.trim().to_ascii_lowercase();
        !clean.is_empty()
            && self
                .delegable_tag_prefixes
                .iter()
                .any(|p| clean.starts_with(p.as_str()))
            && !self.privileged_role_tags.contains(&clean)
    }

    pub fn is_mutable_tag(&self, tag: &str) -> bool {
        let clean = tag.trim().to_ascii_lowercase();
        !clean.is_empty()
            && !self.is_protected_tag(&clean)
            && self
                .mutable_tag_prefixes
                .iter()
                .any(|p| !p.is_empty() && clean.starts_with(p.to_ascii_lowercase().as_str()))
    }

    pub fn is_store_mutable_tag(&self, tag: &str) -> bool {
        let clean = tag.trim().to_ascii_lowercase();
        !clean.is_empty()
            && !self.is_protected_tag(&clean)
            && self
                .store_mutable_tag_prefixes
                .iter()
                .any(|p| !p.is_empty() && clean.starts_with(p.to_ascii_lowercase().as_str()))
    }

    pub fn is_protected_node_id(&self, id: &str) -> bool {
        let clean = id.trim();
        !clean.is_empty()
            && (clean.starts_with(model::STORE_NODE_ID_PREFIX)
                || clean == crate::command_loop::SYSTEM_MAINTENANCE_NODE_ID
                || model::is_declarative_policy_node_id(clean)
                || self
                    .protected_node_id_prefixes
                    .iter()
                    .any(|p| clean.starts_with(p.as_str())))
    }

    pub fn is_protected_node_tag(&self, tag: &str) -> bool {
        let clean = tag.trim().to_ascii_lowercase();
        !clean.is_empty() && self.protected_node_tags.contains(&clean)
    }

    pub fn is_protected_tag(&self, tag: &str) -> bool {
        let clean = tag.trim().to_ascii_lowercase();
        !clean.is_empty()
            && (self.protected_node_tags.contains(&clean)
                || self
                    .protected_tag_prefixes
                    .iter()
                    .any(|p| clean.starts_with(p.as_str())))
    }

    pub fn is_privileged_role_tag(&self, tag: &str) -> bool {
        let clean = tag.trim().to_ascii_lowercase();
        self.privileged_role_tags.contains(&clean)
    }

    pub fn is_protected_node(&self, id: Option<&str>, tags: &[String]) -> bool {
        id.is_some_and(|i| self.is_protected_node_id(i))
            || tags.iter().any(|t| self.is_protected_node_tag(t))
    }

    pub fn is_human_only_table(&self, table: &str) -> bool {
        let clean = table.trim().to_ascii_lowercase();
        !clean.is_empty()
            && (clean == crate::backend::STORE_MEMBERS_TABLE
                || self.human_only_tables.contains(&clean))
    }

    pub fn is_self_pk_table(&self, table: &str) -> bool {
        let clean = table.trim().to_ascii_lowercase();
        !clean.is_empty() && self.self_pk_tables.contains(&clean)
    }

    pub fn is_actor_subject_edge(&self, kind: &str) -> bool {
        let clean = kind.trim().to_ascii_lowercase();
        !clean.is_empty() && self.actor_subject_edge_kinds.contains(&clean)
    }

    /// Checks `state:*`, reserved non-`store:meta` `store:*`, and `lease:store:*` namespace
    /// isolation:
    /// - `store:*` (except `store:meta`): only `"store"` may mutate/delete.
    /// - `lease:store:*`: only `"store"` may mutate/delete.
    /// - `state:store:*`: only `"store"` may mutate/delete.
    /// - `state:human:<id>:<key>` and `state:agent:<id>:<key>`: only that exact `<actor>` or
    ///   `"store"` may mutate/delete.
    /// - Any other `state:*` key: only `"store"` may mutate/delete.
    pub fn check_state_namespace(&self, id: &str, caller: &str) -> Result<(), CommitError> {
        let clean = id.trim();
        if model::is_store_only_node_id(clean) {
            if is_store_principal(caller) {
                return Ok(());
            }
            return Err(deny(format!(
                "caller '{caller}' cannot modify reserved store node '{clean}'"
            )));
        }
        if clean.starts_with(crate::backend::STORE_LEASE_PREFIX) {
            if is_store_principal(caller) {
                return Ok(());
            }
            return Err(deny(format!(
                "caller '{caller}' cannot modify reserved store lease node '{clean}'"
            )));
        }
        let Some(rest) = clean.strip_prefix("state:") else {
            return Ok(());
        };
        if is_store_principal(caller) {
            return Ok(());
        }
        if rest.starts_with("store:") {
            return Err(deny(format!(
                "caller '{caller}' cannot modify reserved store state node '{clean}'"
            )));
        }
        if let Some((actor, key)) = parse_actor_state_node_id(clean) {
            if !key.is_empty() && caller.trim() == actor {
                return Ok(());
            }
        }
        Err(deny(format!(
            "caller '{caller}' cannot modify foreign state node '{clean}'"
        )))
    }

    fn check_state_namespace_for_commit(
        &self,
        id: &str,
        caller: &str,
        allow_owner_store_state: bool,
    ) -> Result<(), CommitError> {
        if allow_owner_store_state
            && impromptu_core::state::is_owner_writable_store_state_id(id)
        {
            return Ok(());
        }
        self.check_state_namespace(id, caller)
    }

    /// Validates a batch of [`CommitOp`]s for `caller` against existing node and tag-provenance
    /// lookups. Shared by the `ProtectedWrites` `store.commit.before` `Func` and direct checks.
    pub async fn validate_commit_async(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &BTreeSet<String>,
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        use crate::backend::{resolve_human_auth_from_state, CommitPrivilege};
        let c = caller.trim();
        let auth = crate::hooks::current_commit_meta().caller_auth;
        if let Some(a) = auth {
            let p = if is_human_principal(c) { a.privilege } else { CommitPrivilege::None };
            return self
                .validate_commit_inner(c, preconditions, ops, delegated_tags, state, p)
                .await;
        }
        if !is_human_principal(c) {
            return self
                .validate_commit_inner(
                    c,
                    preconditions,
                    ops,
                    delegated_tags,
                    state,
                    CommitPrivilege::None,
                )
                .await;
        }
        // Strict-first so ordinary canonical human commits avoid reading `store_members`.
        match self
            .validate_commit_inner(
                c,
                preconditions,
                ops,
                delegated_tags,
                state,
                CommitPrivilege::None,
            )
            .await
        {
            Err(CommitError::PermissionDenied(msg)) => {
                crate::hooks::set_validator_error(None);
                let mut p = resolve_human_auth_from_state(c, state).await?;
                let cm = crate::hooks::current_commit_meta();
                if cm.provenance == Some(crate::backend::CommitProvenance::UntrustedData)
                    || (p == CommitPrivilege::Owner
                        && cm.provenance == Some(crate::backend::CommitProvenance::Request))
                {
                    p = CommitPrivilege::None;
                }
                if let Some(cp) = cm.caller_privilege {
                    p = p.min(cp);
                }
                if p == CommitPrivilege::None {
                    let err = CommitError::PermissionDenied(msg);
                    crate::hooks::set_validator_error(Some(err.clone()));
                    return Err(err);
                }
                self.validate_commit_inner(c, preconditions, ops, delegated_tags, state, p)
                    .await
            }
            other => other,
        }
    }

    async fn validate_commit_inner(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &BTreeSet<String>,
        state: &Option<StateFn>,
        priv_tier: crate::backend::CommitPrivilege,
    ) -> Result<(), CommitError> {
        let caller = caller.trim();
        if !is_store_principal(caller) && !is_actor_principal(caller) {
            return Err(deny(format!(
                "caller '{caller}' must be canonical 'human:<id>', 'agent:<id>', or 'store'"
            )));
        }
        let is_store = is_store_principal(caller);
        let is_human = is_human_principal(caller);
        let cm = crate::hooks::current_commit_meta();
        let server_now_ms = cm.server_now_ms.unwrap_or_else(crate::backend::epoch_now_ms);
        let (_, bundle) = self.policy_engine.0.load_bundle_with_state(state).await?;
        let active_rbac = bundle.rbac.as_ref().filter(|r| r.enabled);
        let subj_auth = engine::SubjectAuth {
            auth_priv: priv_tier,
            priv_cap: cm.caller_privilege,
            explicit_prov: cm.provenance,
            server_now_ms,
        };
        let (is_privileged, is_admin) =
            engine::resolve_effective_privilege(caller, subj_auth, active_rbac, state).await?;
        let merged_pw = bundle.protected_writes.as_ref().map(|pw| {
            let mut eff = if pw.replace_defaults {
                Self::from(pw.into_rules())
            } else {
                let mut cloned = self.shared_clone();
                cloned.extend_rules(pw.into_rules());
                cloned
            };
            eff.set_schema_handle(self.schema_registry.share());
            eff
        });
        let core_rules = merged_pw.as_ref().unwrap_or(self);
        check_host_seal_key_callers(caller, is_privileged, cm.scope_token.is_some(), ops)?;
        core_rules
            .validate_core_rules(
                caller,
                preconditions,
                ops,
                delegated_tags,
                state,
                (is_store, is_human, is_privileged, is_admin),
            )
            .await?;
        let scope_caller = scope_rbac::ScopePolicyCaller {
            caller,
            is_store,
            is_human,
            is_privileged,
            provenance: cm.provenance,
            has_scope_token: cm.scope_token.is_some(),
        };
        if let Err(err) =
            scope_rbac::validate_scope_policy_ops_async(&scope_caller, preconditions, ops, state)
                .await
        {
            crate::hooks::set_validator_error(Some(err.clone()));
            return Err(err);
        }

        let validators = self.validators.snapshot();
        let vctx = CommitValidateContext {
            caller: crate::backend::Caller::raw(caller.to_string()),
            server_now_ms,
            auth: crate::backend::CommitCallerAuth {
                privilege: priv_tier,
                provenance: cm.provenance,
                initiating_principal: cm.initiating_principal.clone(),
            },
            meta: crate::backend::CommitMeta {
                delegated_tags: delegated_tags.iter().cloned().collect(),
                initiating_principal: cm.initiating_principal,
                provenance: cm.provenance,
                caller_privilege: cm.caller_privilege,
                wake_verified: cm.wake_verified,
                ..Default::default()
            },
            mutable_tag_prefixes: core_rules.mutable_tag_prefixes.clone(),
        };
        if !self.validators.has(DECLARATIVE_POLICY_VALIDATOR_NAME) {
            if let Err(err) = self
                .policy_engine
                .0
                .validate_async(&vctx, preconditions, ops, state)
                .await
            {
                crate::hooks::set_validator_error(Some(err.clone()));
                return Err(err);
            }
        }
        for validator in validators.iter() {
            if let Err(err) = validator.validate(&vctx, preconditions, ops, state).await {
                crate::hooks::set_validator_error(Some(err.clone()));
                return Err(err);
            }
        }
        Ok(())
    }

    async fn validate_core_rules(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &BTreeSet<String>,
        state: &Option<StateFn>,
        (is_store, is_human, is_privileged, is_admin): (bool, bool, bool, bool),
    ) -> Result<(), CommitError> {

        // Snapshot the immutable graph schema registry once per commit (O(1) Arc clone, zero
        // lock held across awaits, zero extra `store.commit.before` hooks).
        let allow_owner_store_state =
            is_privileged && crate::hooks::current_commit_meta().scope_token.is_none();
        let schema_reg = self.schema_registry.snapshot();
        let schema_active = !schema_reg.is_inactive();

        // Track nodes created/updated earlier in the same atomic commit so intra-batch
        // AddTags/RemoveTags/DeleteNode/PutEdge see consistent ownership and final tags/body.
        let mut staged_nodes: BTreeMap<String, Option<Node>> = BTreeMap::new();
        let mut initial_node_tags: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
        let mut initial_scope_tags: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut pending_put_edges: BTreeMap<(String, Handle, String), &EdgeSchema> =
            BTreeMap::new();
        let mut staged_owned_by: BTreeMap<String, String> = BTreeMap::new();

        // Check NodeVersion and EdgeExists precondition probes before ops (including create-only
        // expected: 0 CAS) so unauthorized callers cannot probe visibility-restricted nodes.
        for p in preconditions {
            let probe_ids = match p {
                Precondition::NodeVersion { id, .. } => [Some(id.as_str()), None],
                Precondition::EdgeExists { src, dst: Handle::Node(id), .. } => {
                    [Some(src.as_str()), Some(id.as_str())]
                }
                Precondition::EdgeExists { src, .. } => [Some(src.as_str()), None],
                Precondition::TableVersion { .. } => [None, None],
            };
            for raw in probe_ids.into_iter().flatten() {
                let nid = raw.trim();
                if !nid.is_empty() {
                    if let Some(cur) = lookup_active_node(nid, &staged_nodes, state).await? {
                        if check_node_visibility_write_priv(caller, &cur, is_privileged).is_err() {
                            return Err(CommitError::PermissionDenied(
                                super::policy::OPAQUE_PERMISSION_DENIED.to_string(),
                            ));
                        }
                    }
                }
            }
        }

        for (op_idx, op) in ops.iter().enumerate() {
            match op {
                CommitOp::PutNode {
                    id,
                    tags,
                    owner,
                    body,
                } => {
                    let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                    let clean_id = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if let Some(nid) = clean_id {
                        self.check_state_namespace_for_commit(nid, caller, allow_owner_store_state)?;
                        if nid == model::HOST_SEAL_KEY_NODE_ID
                            && !has_canonical_owner_only_tag(&norm_tags)
                        {
                            return Err(deny(format!(
                                "'{nid}' must carry visibility:owner_only"
                            )));
                        }
                    }
                    // Symmetric actor identity isolation: non-privileged callers can only
                    // create/update their own `agent:<id>` actor node and never a `human:*` node.
                    if let Some(nid) = clean_id {
                        if (nid.starts_with("human:") || nid.starts_with("agent:"))
                            && !is_privileged
                            && !crate::backend::is_self_or_owned_actor_node(caller, nid)
                        {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify actor node '{nid}'"
                            )));
                        }
                    }
                    if !(is_privileged || is_human && clean_id == Some(caller)) && norm_tags.iter().any(|t| t == "human") {
                        return Err(deny(format!("caller '{caller}' cannot assign 'human' tag")));
                    }

                    // If the caller explicitly requested create-only CAS (`NodeVersion { id, expected: 0 }`)
                    // and a node already exists, validate as an insert so `backend.commit` surfaces the
                    // canonical `CommitError::PreconditionFailed` (after protected-prefix, state, actor,
                    // owner-self, and tag-grant checks still pass).
                    let create_only_cas = clean_id.is_some_and(|nid| {
                        preconditions.iter().any(|p| {
                            matches!(
                                p,
                                Precondition::NodeVersion { id: pid, expected: 0 }
                                    if pid.trim() == nid
                            )
                        })
                    });
                    let existing = match clean_id {
                        Some(_nid) if create_only_cas => None,
                        Some(nid) => lookup_active_node(nid, &staged_nodes, state).await?,
                        None => None,
                    };
                    if let Some(nid) = clean_id {
                        check_human_actor_profile_write(
                            nid,
                            caller,
                            is_store,
                            existing.as_ref().map(|cur| &cur.body),
                            body,
                            false,
                        )?;
                    }

                    match &existing {
                        None => {
                            let eff_owner = if owner == OMITTED_ACTOR {
                                caller
                            } else {
                                owner.trim()
                            };
                            if !is_store && eff_owner != caller {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot insert node owned by '{eff_owner}'"
                                )));
                            }
                            if let Some(nid) = clean_id {
                                if self.is_protected_node_id(nid) && !is_privileged {
                                    return Err(deny(format!(
                                        "caller '{caller}' cannot create protected node '{nid}'"
                                    )));
                                }
                            }
                            for tag in &norm_tags {
                                self.check_tag_grant(
                                    caller,
                                    clean_id,
                                    tag,
                                    is_privileged,
                                    delegated_tags,
                                )?;
                            }
                            if let Some(nid) = clean_id {
                                let prev_scope =
                                    initial_scope_tags.get(nid).and_then(Option::as_deref);
                                scope_rbac::check_unscoped_scope_tag_transition(
                                    nid, prev_scope, &norm_tags, body, None,
                                )?;
                                if prev_scope.is_none() {
                                    if let Some(s) = scope_rbac::extract_scope_tag(&norm_tags)? {
                                        initial_scope_tags.insert(nid.to_string(), Some(s));
                                    }
                                }
                                if schema_active {
                                    initial_node_tags.entry(nid.to_string()).or_insert(None);
                                }
                                staged_nodes.insert(
                                    nid.to_string(),
                                    Some(Node {
                                        id: nid.to_string(),
                                        tags: norm_tags,
                                        owner: eff_owner.to_string(),
                                        body: body.clone(),
                                        version: 1,
                                        updated_at: 0,
                                        deleted: false,
                                    }),
                                );
                            } else if schema_active {
                                finish_schema_check(
                                    schema_reg.warn_only,
                                    validate_node_with_builtin_state(
                                        &schema_reg,
                                        None,
                                        None,
                                        &norm_tags,
                                        body,
                                    ),
                                )?;
                            }
                        }
                        Some(cur) => {
                            let nid = cur.id.as_str();
                            check_node_vis_opaque(caller, cur, is_privileged)?;
                            let eff_owner = if owner == OMITTED_ACTOR {
                                cur.owner.as_str()
                            } else {
                                owner.trim()
                            };
                            if !is_privileged && eff_owner != cur.owner {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot take over owner of node '{nid}' ('{}' -> '{eff_owner}')",
                                    cur.owner
                                )));
                            }
                            if !is_store
                                && owner != OMITTED_ACTOR
                                && eff_owner != caller
                                && eff_owner != cur.owner
                            {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot spoof owner '{eff_owner}' on node '{nid}'"
                                )));
                            }
                            if self.is_protected_node(Some(nid), &cur.tags) && !is_privileged {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot modify protected node '{nid}'"
                                )));
                            }
                            let final_tags = if norm_tags.is_empty() {
                                cur.tags.clone()
                            } else {
                                // Added tags
                                for tag in &norm_tags {
                                    if !cur.has_tag(tag) {
                                        self.check_tag_grant(
                                            caller,
                                            Some(nid),
                                            tag,
                                            is_privileged,
                                            delegated_tags,
                                        )?;
                                    }
                                }
                                // Removed tags
                                let removed: Vec<&String> =
                                    cur.tags.iter().filter(|t| !norm_tags.contains(t)).collect();
                                if !removed.is_empty() {
                                    for tag in &removed {
                                        if self.is_protected_tag(tag) && !is_privileged {
                                            return Err(deny(format!(
                                                "caller '{caller}' cannot remove protected tag '{tag}' on '{nid}'"
                                            )));
                                        }
                                    }
                                    if !is_human {
                                        let entries = lookup_tag_entries(nid, state).await?;
                                        for tag in &removed {
                                            if self.is_mutable_tag(tag) || (is_store && self.is_store_mutable_tag(tag)) {
                                                continue;
                                            }
                                            if entries.iter().any(|e| {
                                                &e.tag == *tag
                                                    && (is_human_principal(&e.source)
                                                        || (!is_store
                                                            && is_store_principal(&e.source)))
                                            }) {
                                                return Err(deny(format!(
                                                    "caller '{caller}' cannot remove privileged tag '{tag}' on '{nid}'"
                                                )));
                                            }
                                        }
                                    }
                                }
                                norm_tags
                            };
                            if !initial_scope_tags.contains_key(nid) {
                                initial_scope_tags.insert(
                                    nid.to_string(),
                                    scope_rbac::extract_scope_tag(&cur.tags)?,
                                );
                            }
                            let prev_scope =
                                initial_scope_tags.get(nid).and_then(Option::as_deref);
                            scope_rbac::check_unscoped_scope_tag_transition(
                                nid, prev_scope, &final_tags, body, None,
                            )?;
                            if schema_active {
                                initial_node_tags
                                    .entry(nid.to_string())
                                    .or_insert_with(|| Some(cur.tags.clone()));
                            }
                            staged_nodes.insert(
                                nid.to_string(),
                                Some(Node {
                                    id: nid.to_string(),
                                    tags: final_tags,
                                    owner: eff_owner.to_string(),
                                    body: body.clone(),
                                    version: cur.version + 1,
                                    updated_at: cur.updated_at,
                                    deleted: false,
                                }),
                            );
                        }
                    }
                }
                CommitOp::PatchNode { id, patch, actor } => {
                    if actor != OMITTED_ACTOR {
                        check_op_actor(caller, actor, is_store)?;
                    }
                    let nid = id.trim();
                    self.check_state_namespace_for_commit(nid, caller, allow_owner_store_state)?;
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && !crate::backend::is_self_or_owned_actor_node(caller, nid)
                    {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify actor node '{nid}'"
                        )));
                    }
                    let create_only_cas =
                        crate::backend::has_create_if_absent_node_pre(preconditions, nid);
                    let existing = if let Some(staged) = staged_nodes.get(nid) {
                        staged.clone()
                    } else if create_only_cas {
                        None
                    } else {
                        lookup_active_node(nid, &staged_nodes, state).await?
                    };
                    check_human_actor_profile_write(
                        nid,
                        caller,
                        is_store,
                        existing.as_ref().map(|cur| &cur.body),
                        patch,
                        true,
                    )?;
                    if nid == model::HOST_SEAL_KEY_NODE_ID
                        && !existing
                            .as_ref()
                            .is_some_and(|cur| has_canonical_owner_only_tag(&cur.tags))
                    {
                        return Err(deny(format!(
                            "'{nid}' must exist and carry visibility:owner_only before patch"
                        )));
                    }
                    match existing {
                        None => {
                            if self.is_protected_node_id(nid) && !is_privileged {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot modify protected node '{nid}'"
                                )));
                            }
                            if create_only_cas {
                                let mut body = serde_json::json!({});
                                crate::backend::apply_json_merge_patch(&mut body, patch)
                                    .map_err(CommitError::Validation)?;
                                let prev_scope =
                                    initial_scope_tags.get(nid).and_then(Option::as_deref);
                                scope_rbac::check_unscoped_scope_tag_transition(
                                    nid,
                                    prev_scope,
                                    &[],
                                    &body,
                                    Some(patch),
                                )?;
                                if schema_active {
                                    initial_node_tags.entry(nid.to_string()).or_insert(None);
                                }
                                staged_nodes.insert(
                                    nid.to_string(),
                                    Some(Node {
                                        id: nid.to_string(),
                                        tags: Vec::new(),
                                        owner: caller.to_string(),
                                        body,
                                        version: 1,
                                        updated_at: 0,
                                        deleted: false,
                                    }),
                                );
                            }
                        }
                        Some(mut cur) => {
                            check_node_vis_opaque(caller, &cur, is_privileged)?;
                            if self.is_protected_node(Some(nid), &cur.tags) && !is_privileged {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot modify protected node '{nid}'"
                                )));
                            }
                            if !initial_scope_tags.contains_key(nid) {
                                initial_scope_tags.insert(
                                    nid.to_string(),
                                    scope_rbac::extract_scope_tag(&cur.tags)?,
                                );
                            }
                            if schema_active {
                                initial_node_tags
                                    .entry(nid.to_string())
                                    .or_insert_with(|| Some(cur.tags.clone()));
                            }
                            crate::backend::apply_json_merge_patch(&mut cur.body, patch)
                                .map_err(CommitError::Validation)?;
                            let prev_scope =
                                initial_scope_tags.get(nid).and_then(Option::as_deref);
                            scope_rbac::check_unscoped_scope_tag_transition(
                                nid,
                                prev_scope,
                                &cur.tags,
                                &cur.body,
                                Some(patch),
                            )?;
                            cur.version += 1;
                            staged_nodes.insert(nid.to_string(), Some(cur));
                        }
                    }
                }
                CommitOp::DeleteNode { id, actor } => {
                    check_op_actor(caller, actor, is_store)?;
                    let nid = id.trim();
                    self.check_state_namespace_for_commit(nid, caller, allow_owner_store_state)?;
                    if self.is_protected_node_id(nid) && !is_privileged {
                        return Err(deny(format!(
                            "caller '{caller}' cannot delete protected node '{nid}'"
                        )));
                    }
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && !crate::backend::is_self_or_owned_actor_node(caller, nid)
                    {
                        return Err(deny(format!(
                            "caller '{caller}' cannot delete actor node '{nid}'"
                        )));
                    }
                    if let Some(cur) = lookup_active_node(nid, &staged_nodes, state).await? {
                        check_node_vis_opaque(caller, &cur, is_privileged)?;
                        if self.is_protected_node(Some(nid), &cur.tags) && !is_privileged {
                            return Err(deny(format!(
                                "caller '{caller}' cannot delete protected node '{nid}'"
                            )));
                        }
                        if !is_privileged && cur.owner != caller {
                            return Err(deny(format!(
                                "caller '{caller}' cannot delete node '{nid}' owned by '{}'",
                                cur.owner
                            )));
                        }
                        // Prevent `[DeleteNode, PutNode]` (and standalone `DeleteNode`) from
                        // stripping protected tags (`role:*`, `approval:*`, `risk:*`) or
                        // human/store-applied tags. An agent self-deregistering its own
                        // `agent:<self>` actor node (with no subsequent `PutNode` on `nid` in the
                        // same batch) may release its own non-privileged `role:*` tags, but never
                        // any other protected tag or any human/store-sourced tag.
                        let is_self_agent_retire = is_agent_principal(caller)
                            && nid == caller
                            && !ops[op_idx + 1..].iter().any(|next| {
                                matches!(
                                    next,
                                    CommitOp::PutNode { id: Some(pid), .. }
                                        | CommitOp::PatchNode { id: pid, .. }
                                        if pid.trim() == nid
                                )
                            });
                        if !is_privileged {
                            if let Some(tag) = cur.tags.iter().find(|t| {
                                self.is_protected_tag(t)
                                    && !(is_self_agent_retire && self.is_delegable_tag(t))
                            }) {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot delete node '{nid}' carrying protected tag '{tag}'"
                                )));
                            }
                        }
                        if !is_human {
                            let entries = lookup_tag_entries(nid, state).await?;
                            for tag in &cur.tags {
                                if entries.iter().any(|e| {
                                    &e.tag == tag
                                        && (is_human_principal(&e.source)
                                            || (!is_store && is_store_principal(&e.source)))
                                }) {
                                    return Err(deny(format!(
                                        "caller '{caller}' cannot delete node '{nid}' carrying privileged tag '{tag}'"
                                    )));
                                }
                            }
                        }
                        if !initial_scope_tags.contains_key(nid) {
                            initial_scope_tags.insert(
                                nid.to_string(),
                                scope_rbac::extract_scope_tag(&cur.tags)?,
                            );
                        }
                        if schema_active {
                            // Preserve pre-batch tags across `[DeleteNode, PutNode]` on the same
                            // id so a batch cannot smuggle a registered `NodeKind` swap across
                            // surviving incident edges; standalone `DeleteNode` still passes since
                            // `staged_nodes[nid]` becomes `None`.
                            initial_node_tags
                                .entry(nid.to_string())
                                .or_insert_with(|| Some(cur.tags.clone()));
                        }
                    } else if schema_active {
                        initial_node_tags.entry(nid.to_string()).or_insert(None);
                    }
                    staged_nodes.insert(nid.to_string(), None);
                }
                CommitOp::AddTags { id, tags, actor } => {
                    check_op_actor(caller, actor, is_store)?;
                    let nid = id.trim();
                    self.check_state_namespace_for_commit(nid, caller, allow_owner_store_state)?;
                    let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                    if !(is_privileged || is_human && nid == caller) && norm_tags.iter().any(|t| t == "human") {
                        return Err(deny(format!("caller '{caller}' cannot assign 'human' tag")));
                    }
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && !crate::backend::is_self_or_owned_actor_node(caller, nid)
                    {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify tags on actor node '{nid}'"
                        )));
                    }
                    let existing = lookup_active_node(nid, &staged_nodes, state).await?;
                    if let Some(ref cur) = existing {
                        check_node_vis_opaque(caller, cur, is_privileged)?;
                    }
                    let cur_tags = existing.as_ref().map_or(&[][..], |n| n.tags.as_slice());
                    if self.is_protected_node(Some(nid), cur_tags) && !is_privileged {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify tags on protected node '{nid}'"
                        )));
                    }
                    for tag in &norm_tags {
                        if !cur_tags.contains(tag) {
                            self.check_tag_grant(
                                caller,
                                Some(nid),
                                tag,
                                is_privileged,
                                delegated_tags,
                            )?;
                        }
                    }
                    if let Some(mut cur) = existing {
                        if !initial_scope_tags.contains_key(nid) {
                            initial_scope_tags.insert(
                                nid.to_string(),
                                scope_rbac::extract_scope_tag(&cur.tags)?,
                            );
                        }
                        if schema_active {
                            initial_node_tags
                                .entry(nid.to_string())
                                .or_insert_with(|| Some(cur.tags.clone()));
                        }
                        let mut merged: BTreeSet<String> = cur.tags.into_iter().collect();
                        merged.extend(norm_tags);
                        cur.tags = merged.into_iter().collect();
                        let prev_scope = initial_scope_tags.get(nid).and_then(Option::as_deref);
                        scope_rbac::check_unscoped_scope_tag_transition(
                            nid, prev_scope, &cur.tags, &cur.body, None,
                        )?;
                        cur.version += 1;
                        staged_nodes.insert(nid.to_string(), Some(cur));
                    }
                }
                CommitOp::RemoveTags { id, tags, actor } => {
                    check_op_actor(caller, actor, is_store)?;
                    let nid = id.trim();
                    self.check_state_namespace_for_commit(nid, caller, allow_owner_store_state)?;
                    let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                    if nid == model::HOST_SEAL_KEY_NODE_ID
                        && (tags_have_owner_only(&norm_tags) || tags_have_owner_only(tags))
                    {
                        return Err(deny(format!(
                            "cannot strip visibility:owner_only from '{nid}'"
                        )));
                    }
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && !crate::backend::is_self_or_owned_actor_node(caller, nid)
                    {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify tags on actor node '{nid}'"
                        )));
                    }
                    let existing = lookup_active_node(nid, &staged_nodes, state).await?;
                    if let Some(ref cur) = existing {
                        check_node_vis_opaque(caller, cur, is_privileged)?;
                    }
                    let cur_tags = existing.as_ref().map_or(&[][..], |n| n.tags.as_slice());
                    if self.is_protected_node(Some(nid), cur_tags) && !is_privileged {
                        return Err(deny(format!(
                            "caller '{caller}' cannot remove tags on protected node '{nid}'"
                        )));
                    }
                    for tag in &norm_tags {
                        if self.is_protected_tag(tag) && !is_privileged {
                            return Err(deny(format!(
                                "caller '{caller}' cannot remove protected tag '{tag}' on '{nid}'"
                            )));
                        }
                    }
                    if !is_human {
                        let entries = lookup_tag_entries(nid, state).await?;
                        for tag in &norm_tags {
                            if self.is_mutable_tag(tag) || (is_store && self.is_store_mutable_tag(tag)) {
                                continue;
                            }
                            if entries.iter().any(|e| {
                                &e.tag == tag
                                    && (is_human_principal(&e.source)
                                        || (!is_store && is_store_principal(&e.source)))
                            }) {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot remove privileged tag '{tag}' on '{nid}'"
                                )));
                            }
                        }
                    }
                    if let Some(mut cur) = existing {
                        if !initial_scope_tags.contains_key(nid) {
                            initial_scope_tags.insert(
                                nid.to_string(),
                                scope_rbac::extract_scope_tag(&cur.tags)?,
                            );
                        }
                        if schema_active {
                            initial_node_tags
                                .entry(nid.to_string())
                                .or_insert_with(|| Some(cur.tags.clone()));
                        }
                        cur.tags.retain(|t| !norm_tags.contains(t));
                        let prev_scope = initial_scope_tags.get(nid).and_then(Option::as_deref);
                        scope_rbac::check_unscoped_scope_tag_transition(
                            nid, prev_scope, &cur.tags, &cur.body, None,
                        )?;
                        cur.version += 1;
                        staged_nodes.insert(nid.to_string(), Some(cur));
                    }
                }
                CommitOp::PutEdge {
                    actor,
                    src,
                    dst,
                    kind,
                } => {
                    check_op_actor(caller, actor, is_store)?;
                    let k =
                        validate_put_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                    let src_trimmed = src.trim();
                    if k == EDGE_KIND_OWNED_BY {
                        validate_owned_by_put_async(
                            caller,
                            is_store,
                            src_trimmed,
                            dst,
                            &mut staged_owned_by,
                            state,
                        )
                        .await
                        .map_err(deny)?;
                    } else if !is_store
                        && (is_actor_principal(src_trimmed) || self.is_actor_subject_edge(&k))
                        && src_trimmed != caller
                    {
                        return Err(deny(format!(
                            "actor-subject edge '{k}' requires src == caller '{caller}', got '{src_trimmed}'",
                        )));
                    }
                    if schema_active {
                        match schema_reg.validate_put_edge_schema(kind.as_deref(), &k) {
                            Ok(Some(edge_schema))
                                if edge_schema.constrains_source()
                                    || edge_schema.constrains_target() =>
                            {
                                pending_put_edges.insert(
                                    (src_trimmed.to_string(), dst.clone(), k),
                                    edge_schema,
                                );
                            }
                            Ok(_) => {}
                            Err(err) => {
                                finish_schema_check(
                                    schema_reg.warn_only,
                                    Err(CommitError::Validation(err)),
                                )?;
                            }
                        }
                    }
                }
                CommitOp::DeleteEdge {
                    actor,
                    src,
                    dst,
                    kind,
                } => {
                    check_op_actor(caller, actor, is_store)?;
                    let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                    let src_trimmed = src.trim();
                    if k == EDGE_KIND_OWNED_BY {
                        return Err(deny(format!(
                            "edge '{EDGE_KIND_OWNED_BY}' on '{src_trimmed}' is immutable and cannot be deleted"
                        )));
                    }
                    if !is_store
                        && (is_actor_principal(src_trimmed) || self.is_actor_subject_edge(&k))
                        && src_trimmed != caller
                    {
                        return Err(deny(format!(
                            "actor-subject edge '{k}' requires src == caller '{caller}', got '{src_trimmed}'",
                        )));
                    }
                    if !pending_put_edges.is_empty() {
                        pending_put_edges.remove(&(src_trimmed.to_string(), dst.clone(), k));
                    }
                }
                CommitOp::EmitEvent { kind, actor, target, .. } => {
                    check_op_actor(caller, actor, is_store)?;
                    if !is_store && is_structural_event_kind(kind) {
                        return Err(deny(format!(
                            "caller '{caller}' cannot emit raw '{kind}' event"
                        )));
                    }
                    let t = target.trim();
                    for pfx in &self.self_target_event_prefixes {
                        if let Some(suffix) = t.strip_prefix(pfx.as_str()) {
                            if !(is_privileged || (!is_human && is_authorized_self_target_caller(caller, suffix))) {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot emit restricted control event to '{t}'"
                                )));
                            }
                        }
                    }
                }
                CommitOp::TablePut { table, pk, actor, silent, .. }
                | CommitOp::TablePatch { table, pk, actor, silent, .. }
                | CommitOp::TableDelete { table, pk, actor, silent, .. } => {
                    check_op_actor(caller, actor, is_store)?;
                    let is_members = model::is_store_members_table_name(table);
                    if *silent && is_members {
                        return Err(deny(
                            "silent writes to 'store_members' are forbidden (table events are required for membership and ACL invalidation)".into(),
                        ));
                    }
                    if self.is_human_only_table(table) && !is_privileged {
                        if !crate::backend::allows_scoped_human_only_table(table, caller, is_admin, preconditions, op) {
                            return Err(deny(format!("table '{table}' requires owner or store caller, got '{caller}'")));
                        }
                        if is_members {
                            if let Err(err) = validate_admin_store_members_op(caller, pk, op, state).await {
                                if matches!(err, CommitError::Backend(_)) {
                                    crate::hooks::set_validator_error(Some(err.clone()));
                                }
                                return Err(err);
                            }
                        }
                    }
                    if self.is_self_pk_table(table) && !is_store {
                        let pk_str = match pk { SqlVal::Text(s) => s.trim(), _ => "" };
                        if !crate::backend::self_pk_op_matches_caller(table, pk_str, caller, op) {
                            return Err(deny(format!("caller '{caller}' cannot modify row '{pk_str}' in self-pk table '{table}'")));
                        }
                    }
                }
            }
        }
        if schema_active {
            for (nid, final_state) in &staged_nodes {
                if let Some(node) = final_state {
                    let prev = initial_node_tags.get(nid).and_then(Option::as_deref);
                    finish_schema_check(
                        schema_reg.warn_only,
                        validate_node_with_builtin_state(
                            &schema_reg,
                            Some(nid.as_str()),
                            prev,
                            &node.tags,
                            &node.body,
                        ),
                    )?;
                }
            }
            for ((src, dst, _kind), edge_schema) in pending_put_edges {
                let src_node = if !edge_schema.from_kinds.is_empty()
                    && !edge_schema.source_actor_allowed(&src)
                {
                    lookup_active_node(&src, &staged_nodes, state).await?
                } else {
                    None
                };
                let dst_node = if !edge_schema.to_kinds.is_empty()
                    && !edge_schema.target_actor_allowed(&dst)
                {
                    match &dst {
                        Handle::Node(id) => {
                            lookup_active_node(id.trim(), &staged_nodes, state).await?
                        }
                        Handle::Human(_) | Handle::Agent(_) => {
                            let dst_id = dst.as_str();
                            lookup_active_node(&dst_id, &staged_nodes, state).await?
                        }
                        Handle::Role(_) => None,
                    }
                } else {
                    None
                };
                finish_schema_check(
                    schema_reg.warn_only,
                    edge_schema
                        .validate_endpoints(
                            &src,
                            src_node.as_ref().map(|n| n.tags.as_slice()),
                            &dst,
                            dst_node.as_ref().map(|n| n.tags.as_slice()),
                        )
                        .map_err(CommitError::Validation),
                )?;
            }
        }
        Ok(())
    }

    fn check_tag_grant(
        &self,
        caller: &str,
        node_id: Option<&str>,
        tag: &str,
        is_privileged: bool,
        delegated_tags: &BTreeSet<String>,
    ) -> Result<(), CommitError> {
        if !self.is_protected_tag(tag) {
            return Ok(());
        }
        if is_privileged {
            return Ok(());
        }
        // Host-authorized spawn registration may grant an initial delegable tag strictly on the
        // spawned `agent:<id>` node; never any tag in `privileged_role_tags`.
        if self.is_delegable_tag(tag)
            && node_id.is_some_and(|nid| is_agent_principal(nid) && nid == caller)
            && delegated_tags.contains(tag)
        {
            return Ok(());
        }
        Err(deny(format!(
            "caller '{caller}' cannot modify protected tag '{tag}'"
        )))
    }
}

impl Plugin for ProtectedWrites {
    fn name(&self) -> &str {
        PROTECTED_WRITES_PLUGIN
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let policy = self.shared_clone();
        let func = Func::on(
            PROTECTED_WRITES_PLUGIN,
            ["store.commit.before"],
            move |inp, state| {
                let policy = policy.shared_clone();
                async move {
                    let caller = inp
                        .event
                        .payload
                        .get("caller")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            format!(
                                "{PERMISSION_DENIED_PREFIX}missing caller in store.commit.before"
                            )
                        })?;
                    let preconditions: Vec<Precondition> = serde_json::from_value(
                        inp.event
                            .payload
                            .get("preconditions")
                            .cloned()
                            .unwrap_or_else(|| json!([])),
                    )
                    .map_err(|e| format!("invalid commit preconditions: {e}"))?;
                    let ops: Vec<CommitOp> = serde_json::from_value(
                        inp.event
                            .payload
                            .get("ops")
                            .cloned()
                            .unwrap_or_else(|| json!([])),
                    )
                    .map_err(|e| format!("invalid commit ops: {e}"))?;
                    let delegated_tags: BTreeSet<String> = inp
                        .event
                        .meta
                        .get("delegated_tags")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str())
                        .filter_map(|r| normalize_tag(r).ok())
                        .filter(|r| policy.is_delegable_tag(r))
                        .collect();
                    policy
                        .validate_commit_async(
                            caller,
                            &preconditions,
                            &ops,
                            &delegated_tags,
                            &state,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(Output::default())
                }
            },
        )
        .with_priority(PROTECTED_WRITES_PRIORITY);
        let func = impromptu_core::annotate_contract(
            func,
            "Enforce protected-tag write rules on Store pre-commits.",
            &[],
            &["node:*", "tag_entries:*", "table:*", "edges?*"],
            &[],
            &["store"],
        )
        .with_meta_field("scope", json!("store"));
        ctx.func(func);
        Ok(())
    }
}

fn deny(msg: String) -> CommitError {
    if msg.starts_with(PERMISSION_DENIED_PREFIX) {
        CommitError::PermissionDenied(msg)
    } else {
        CommitError::PermissionDenied(format!("{PERMISSION_DENIED_PREFIX}{msg}"))
    }
}

/// Self-owned editable profile fields on canonical `human:<id>` actor nodes.
pub const HUMAN_PROFILE_FIELDS: &[&str] = &["display_name", "handle", "title", "bio", "avatar"];
const MAX_HUMAN_PROFILE_DISPLAY_NAME_CHARS: usize = 128;
const MAX_HUMAN_PROFILE_HANDLE_BYTES: usize = 32;
const MAX_HUMAN_PROFILE_TITLE_CHARS: usize = 128;
const MAX_HUMAN_PROFILE_BIO_CHARS: usize = 500;
const MAX_HUMAN_PROFILE_AVATAR_BYTES: usize = 256;
const HUMAN_PROFILE_BLOB_MARKER: &str = "/api/v1/blobs/";
const HUMAN_PROFILE_BLOB_SHA256_LEN: usize = 64;

fn is_valid_human_profile_avatar_path(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_HUMAN_PROFILE_AVATAR_BYTES || raw != raw.trim() {
        return false;
    }
    let Some((prefix, digest)) = raw.rsplit_once(HUMAN_PROFILE_BLOB_MARKER) else {
        return false;
    };
    if digest.len() != HUMAN_PROFILE_BLOB_SHA256_LEN
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return false;
    }
    if prefix.is_empty() {
        return true;
    }
    let Some(rest) = prefix.strip_prefix('/') else {
        return false;
    };
    let segs: Vec<&str> = rest.split('/').collect();
    segs.len() >= 2
        && segs[segs.len() - 2] == "stores"
        && segs.iter().all(|seg| {
            !seg.is_empty()
                && *seg != "."
                && *seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

fn validate_human_profile_text(
    field: &str,
    raw: &str,
    max_chars: usize,
    allow_newline: bool,
) -> Result<(), CommitError> {
    if raw.chars().any(|c| c.is_control() && !(allow_newline && c == '\n')) {
        return Err(CommitError::Validation(format!(
            "profile field '{field}' must not contain control characters"
        )));
    }
    if raw.trim().is_empty() {
        return Err(CommitError::Validation(format!(
            "profile field '{field}' must not be empty"
        )));
    }
    if raw.chars().count() > max_chars {
        return Err(CommitError::Validation(format!(
            "profile field '{field}' exceeds {max_chars} characters"
        )));
    }
    Ok(())
}

fn validate_human_profile_field(
    field: &str,
    val: &serde_json::Value,
) -> Result<(), CommitError> {
    let Some(raw) = val.as_str() else {
        return Err(CommitError::Validation(format!(
            "profile field '{field}' must be a string"
        )));
    };
    match field {
        "display_name" => {
            validate_human_profile_text(field, raw, MAX_HUMAN_PROFILE_DISPLAY_NAME_CHARS, false)
        }
        "title" => validate_human_profile_text(field, raw, MAX_HUMAN_PROFILE_TITLE_CHARS, false),
        "bio" => validate_human_profile_text(field, raw, MAX_HUMAN_PROFILE_BIO_CHARS, true),
        "handle" => {
            if raw.contains(OWNER_HANDLE_DELIM)
                || !is_valid_handle_segment(raw, MAX_HUMAN_PROFILE_HANDLE_BYTES)
            {
                return Err(CommitError::Validation(format!(
                    "profile field 'handle' must be 1..={MAX_HUMAN_PROFILE_HANDLE_BYTES} lowercase bytes matching [a-z0-9]([a-z0-9._-]*[a-z0-9])? without '{OWNER_HANDLE_DELIM}'"
                )));
            }
            Ok(())
        }
        "avatar" => {
            if !is_valid_human_profile_avatar_path(raw) {
                return Err(CommitError::Validation(
                    "profile field 'avatar' must be a same-origin Store blob path (/api/v1/blobs/<sha256> or [/prefix]/stores/<id>/api/v1/blobs/<sha256>)".into(),
                ));
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Validates and trims an optional JSON object of editable `human:<id>` profile fields
/// (used at sign-up, pairing, and invite-redemption boundaries before consuming one-time
/// credentials). Unknown keys, non-string values, control characters, empty/whitespace
/// strings, oversized values, invalid handles, and unsafe avatar paths fail with
/// [`CommitError::Validation`]. Explicit `null` entries are omitted so sign-up never wipes
/// an existing field.
pub fn normalize_human_profile_fields(
    raw: &serde_json::Value,
) -> Result<std::collections::BTreeMap<String, String>, CommitError> {
    let Some(map) = raw.as_object() else {
        return Err(CommitError::Validation(
            "profile must be a JSON object".into(),
        ));
    };
    let mut out = std::collections::BTreeMap::new();
    for (key, val) in map {
        if !HUMAN_PROFILE_FIELDS.contains(&key.as_str()) {
            return Err(CommitError::Validation(format!(
                "unknown or disallowed profile field '{key}'"
            )));
        }
        if val.is_null() {
            continue;
        }
        let Some(s) = val.as_str() else {
            return Err(CommitError::Validation(format!(
                "profile field '{key}' must be a string"
            )));
        };
        let allow_newline = key == "bio";
        if s.chars()
            .any(|c| c.is_control() && !(allow_newline && c == '\n'))
        {
            return Err(CommitError::Validation(format!(
                "profile field '{key}' must not contain control characters"
            )));
        }
        let trimmed = s.trim().to_string();
        let trimmed_val = serde_json::Value::String(trimmed.clone());
        validate_human_profile_field(key, &trimmed_val)?;
        out.insert(key.clone(), trimmed);
    }
    Ok(out)
}

/// Copies any existing [`HUMAN_PROFILE_FIELDS`] from `existing` into `target` when `target`
/// does not already specify them, so administrative/bootstrap `PutNode` writes preserve
/// saved user profiles verbatim.
pub fn preserve_human_profile_fields(
    existing: Option<&serde_json::Value>,
    target: &mut serde_json::Map<String, serde_json::Value>,
) {
    let Some(prev) = existing.and_then(serde_json::Value::as_object) else {
        return;
    };
    for field in HUMAN_PROFILE_FIELDS {
        if !target.contains_key(*field) {
            if let Some(val) = prev.get(*field) {
                target.insert((*field).to_string(), val.clone());
            }
        }
    }
}

/// Enforces strict self-only ownership (only `caller == nid` or internal `"store"`, never a
/// non-self `Owner`/`Admin`/`Member`/`agent:*`) and field validation for editable profile fields
/// on `human:<id>` actor nodes. Unchanged fields on `PutNode` pass through so administrative
/// non-profile updates and legacy rows stay intact; `null` in RFC 7396 `PatchNode` clears a field.
fn check_human_actor_profile_write(
    nid: &str,
    caller: &str,
    is_store: bool,
    existing_body: Option<&serde_json::Value>,
    incoming: &serde_json::Value,
    is_patch: bool,
) -> Result<(), CommitError> {
    if !nid.starts_with("human:") {
        return Ok(());
    }
    let is_self_or_store = is_store || caller == nid;
    if is_patch {
        let Some(map) = incoming.as_object() else {
            return Ok(());
        };
        for field in HUMAN_PROFILE_FIELDS {
            let Some(val) = map.get(*field) else {
                continue;
            };
            if !is_self_or_store {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify profile field '{field}' on actor node '{nid}'"
                )));
            }
            if !val.is_null() {
                validate_human_profile_field(field, val)?;
            }
        }
        return Ok(());
    }
    for field in HUMAN_PROFILE_FIELDS {
        let prev = existing_body.and_then(|b| b.get(*field));
        let next = incoming.get(*field);
        if prev != next {
            if !is_self_or_store {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify profile field '{field}' on actor node '{nid}'"
                )));
            }
            if let Some(val) = next {
                validate_human_profile_field(field, val)?;
            }
        }
    }
    Ok(())
}

fn check_op_actor(caller: &str, actor: &str, is_store: bool) -> Result<(), CommitError> {
    let a = if actor == OMITTED_ACTOR {
        caller
    } else {
        actor.trim()
    };
    if !is_store && a != caller {
        return Err(deny(format!("caller '{caller}' cannot spoof actor '{a}'")));
    }
    Ok(())
}

fn finish_schema_check(warn_only: bool, res: Result<(), CommitError>) -> Result<(), CommitError> {
    match res {
        Ok(()) => Ok(()),
        Err(err) if warn_only => {
            eprintln!("[store] schema warning (schema_mode=warn): {err}");
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Validates a node against `schema_reg`, exempting Store's own built-in `state:<scope>:<key>` KV
/// rows (`"state"` tag) and `lease:store:<key>` rows (`"lease"` tag) from
/// `enforce_registered_schemas` unless a plugin explicitly registered the matching [`NodeSchema`].
pub fn validate_node_with_builtin_state(
    schema_reg: &GraphSchemaRegistry,
    node_id: Option<&str>,
    prev_tags: Option<&[String]>,
    next_tags: &[String],
    body: &serde_json::Value,
) -> Result<(), CommitError> {
    let is_untyped_tag = |tag: &str, ts: &[String]| {
        ts.iter().any(|t| t == tag) && matches!(schema_reg.node_kind_of(ts), Ok(None))
    };
    if schema_reg.node_schema("state").is_none()
        && is_untyped_tag("state", next_tags)
        && prev_tags.is_none_or(|ts| is_untyped_tag("state", ts))
        && node_id.is_some_and(|nid| {
            parse_actor_state_node_id(nid).is_some()
                || nid.strip_prefix("state:store:").is_some_and(|k| !k.is_empty())
        })
    {
        return Ok(());
    }
    if schema_reg.node_schema(crate::backend::LEASE_NODE_TAG).is_none()
        && is_untyped_tag(crate::backend::LEASE_NODE_TAG, next_tags)
        && prev_tags.is_none_or(|ts| is_untyped_tag(crate::backend::LEASE_NODE_TAG, ts))
        && node_id.is_some_and(|nid| {
            nid.trim()
                .strip_prefix(crate::backend::STORE_LEASE_PREFIX)
                .is_some_and(|k| !k.is_empty())
        })
    {
        return Ok(());
    }
    schema_reg
        .validate_node(node_id, prev_tags, next_tags, body)
        .map_err(CommitError::Validation)
}

async fn lookup_active_node(
    id: &str,
    staged: &BTreeMap<String, Option<Node>>,
    state: &Option<StateFn>,
) -> Result<Option<Node>, CommitError> {
    if let Some(entry) = staged.get(id) {
        return Ok(entry.clone());
    }
    let key = format!("node:{id}");
    let node: Option<Node> = state_get_typed(state, &key)
        .await
        .map_err(CommitError::Backend)?;
    Ok(node.filter(|n| !n.deleted))
}

async fn lookup_tag_entries(
    id: &str,
    state: &Option<StateFn>,
) -> Result<Vec<NodeTagEntry>, CommitError> {
    let key = format!("tag_entries:{id}");
    Ok(state_get_typed::<Vec<NodeTagEntry>>(state, &key)
        .await
        .map_err(CommitError::Backend)?
        .unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Canonical multi-user principal/handle grammar & O(1) `owned_by` ownership
// ---------------------------------------------------------------------------

fn is_structural_event_kind(kind: &str) -> bool {
    let low = kind.trim().to_ascii_lowercase();
    low.starts_with("node.") || low.starts_with("table.") || low.starts_with("edge.")
}

async fn validate_admin_store_members_op(
    caller: &str,
    pk: &SqlVal,
    op: &CommitOp,
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    use crate::backend::{
        is_non_privileged_member_role, member_status_is_active, store_members_is_populated_state,
        STORE_MEMBERS_TABLE,
    };
    let Some(sf) = state.as_ref() else {
        return Err(deny(format!(
            "caller '{caller}' cannot modify '{STORE_MEMBERS_TABLE}' without state verification"
        )));
    };
    let pk_str = match pk {
        SqlVal::Text(s) if !s.is_empty() && s == s.trim() => s.as_str(),
        SqlVal::Text(s) => {
            return Err(deny(format!(
                "{STORE_MEMBERS_TABLE} primary key '{s}' must be non-empty without leading or trailing whitespace"
            )));
        }
        _ => return Err(deny(format!("{STORE_MEMBERS_TABLE} primary key must be text"))),
    };
    let incoming = match op {
        CommitOp::TablePut { values, .. } => Some((values, true)),
        CommitOp::TablePatch { fields, .. } => Some((fields, false)),
        CommitOp::TableDelete { .. } => None,
        _ => return Err(deny(format!("unsupported {STORE_MEMBERS_TABLE} write for '{caller}'"))),
    };
    if let Some((cols, is_put)) = incoming {
        if pk_str.eq_ignore_ascii_case(crate::backend::DEFAULT_HUMAN_PRINCIPAL) {
            return Err(deny(format!(
                "caller '{caller}' cannot write reserved principal '{pk_str}' in '{STORE_MEMBERS_TABLE}'"
            )));
        }
        if is_put && !is_human_principal(pk_str) {
            return Err(deny(format!(
                "{STORE_MEMBERS_TABLE} primary key '{pk_str}' must be a canonical human principal"
            )));
        }
        if let Some(p) = cols.get("principal") {
            if !matches!(p, SqlVal::Text(s) if s == pk_str) {
                return Err(deny(format!(
                    "{STORE_MEMBERS_TABLE} row principal must match primary key '{pk_str}'"
                )));
            }
        }
        match cols.get("status") {
            Some(SqlVal::Text(st)) => {
                member_status_is_active(st).map_err(deny)?;
            }
            None if !is_put => {}
            _ => return Err(deny(format!("{STORE_MEMBERS_TABLE} requires a valid text status"))),
        }
    }
    let existing = match engine::read_table_row_state(sf, STORE_MEMBERS_TABLE, pk_str).await? {
        None => None,
        Some(serde_json::Value::Object(row)) => Some(row),
        Some(_) => {
            return Err(CommitError::Backend("invalid store_members row state payload".into()));
        }
    };
    match existing {
        Some(row) => {
            let role_ok = row
                .get("role")
                .and_then(serde_json::Value::as_str)
                .is_some_and(is_non_privileged_member_role);
            if !role_ok {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify or remove '{STORE_MEMBERS_TABLE}' row '{pk_str}' (owner-only)"
                )));
            }
            if let Some((cols, is_put)) = incoming {
                for col in ["external_iss", "external_sub"] {
                    let Some(prev) = row.get(col).filter(|v| !v.is_null()) else {
                        continue;
                    };
                    let same = match cols.get(col) {
                        None => !is_put,
                        Some(SqlVal::Text(next)) => prev.as_str() == Some(next.as_str()),
                        Some(_) => false,
                    };
                    if !same {
                        return Err(deny(format!(
                            "{col} binding on '{pk_str}' in '{STORE_MEMBERS_TABLE}' is immutable"
                        )));
                    }
                }
            }
        }
        None if matches!(incoming, Some((_, true))) => {
            if !store_members_is_populated_state(sf).await.map_err(CommitError::Backend)? {
                return Err(deny(format!(
                    "caller '{caller}' cannot seed empty '{STORE_MEMBERS_TABLE}' (owner-only)"
                )));
            }
        }
        None => {}
    }
    Ok(())
}

/// Authoritative `O(1)` `controller_of(p)` using strictly the direct `owned_by -> human:<x>` edge
/// (zero `body.controller` read and zero transitive `spawned_by` ancestor walk).
pub fn controller_of_in_store(store: &Store, principal: &str) -> Result<Option<String>, String> {
    controller_of_backend(store.backend().as_ref(), principal)
}

/// Fail-closed controller lookup for conflict-of-interest vetoes: reads the direct `owned_by` edge
/// first and falls back to the reserved `agent:<owner>--*` prefix only when an actor node has not
/// yet been registered on a Store without `Rbac` (never reads `body.controller`).
pub fn effective_controller_in_store(
    store: &Store,
    principal: &str,
) -> Result<Option<String>, String> {
    effective_controller_backend(store.backend().as_ref(), principal)
}

/// Counts distinct counting approvers, collapsing multiple actors sharing one `Some(controller)`
/// to a single vote while counting each unowned (`None`) actor independently.
pub fn count_distinct_approvers_in_store<'a>(
    store: &Store,
    approvers: impl IntoIterator<Item = &'a str>,
) -> Result<usize, String> {
    count_distinct_approvers_backend(store.backend().as_ref(), approvers)
}

/// Validates a single `PutEdge` of `owned_by` (`agent:<owner>--<name> -> human:<owner>`),
/// enforcing namespace binding and immutability against both staged and persisted edges.
pub async fn validate_owned_by_put_async(
    caller: &str,
    is_system: bool,
    src: &str,
    dst: &Handle,
    staged: &mut BTreeMap<String, String>,
    state: &Option<StateFn>,
) -> Result<(), String> {
    let bare = src.strip_prefix("agent:").ok_or_else(|| {
        format!("edge '{EDGE_KIND_OWNED_BY}' source '{src}' must be a user-owned 'agent:<owner>--<name>' principal")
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
            .map_err(|e| format!("failed to verify existing '{EDGE_KIND_OWNED_BY}' edge on '{src}': {e}"))?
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
) -> Result<Option<serde_json::Value>, String> {
    let Some(sf) = state.as_ref() else {
        return Ok(None);
    };
    let val = sf(format!("node:{id}")).await?;
    Ok(val.filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true)))
}

fn actor_json_tags(node: &serde_json::Value) -> Vec<String> {
    node.get("tags")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(|s| s.trim().to_string())
        .collect()
}

/// Caller and tenancy inputs for [`validate_handles_and_ownership_batch_async`].
pub struct OwnershipBatchCtx<'a> {
    pub caller: &'a str,
    pub is_system: bool,
    pub is_store_owner: bool,
    pub roster_humans: &'a BTreeSet<String>,
    pub meta: &'a serde_json::Value,
    pub state: &'a Option<StateFn>,
}

async fn check_parent_ownership_inheritance(
    id: &str,
    tags: &[String],
    meta: Option<&serde_json::Value>,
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

/// Validates multi-user `--` handle grammar, reserved member tokens, human/team-agent bare-ID
/// uniqueness, `agent:<owner>--*` namespace binding, zero `body.controller`, and immutable direct
/// `owned_by` edges across a single commit batch (zero transitive walks, zero external I/O).
pub async fn validate_handles_and_ownership_batch_async(
    ctx: &OwnershipBatchCtx<'_>,
    ops: &[CommitOp],
) -> Result<(), String> {
    let OwnershipBatchCtx {
        caller,
        is_system,
        is_store_owner,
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
                if model::is_store_only_node_id(id) && !(is_system && is_store_principal(caller)) {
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
                if model::is_store_only_node_id(id) && !(is_system && is_store_principal(caller)) {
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

    if !is_system {
        if let Some(bare) = caller.strip_prefix("agent:") {
            if bare.contains(OWNER_HANDLE_DELIM) {
                let (owner, _) = parse_owned_agent_id(bare, true)?;
                for key in ["session_principal", "delegated_by", "controller"] {
                    if let Some(bound) = meta
                        .get(key)
                        .and_then(serde_json::Value::as_str)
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
                if state.is_some() {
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
                        if !is_system && !is_store_owner && !can_act_in_owner_namespace(caller, owner)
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
                                    || crate::backend::REVOKED_NODE_TAGS.contains(&lc.as_str())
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
    body: &serde_json::Value,
    is_patch: bool,
) -> Result<(), String> {
    let OwnershipBatchCtx { caller, is_system, roster_humans, state, .. } = *batch.ctx;
    if let Some(bare) = id.strip_prefix("human:") {
        if bare.contains(OWNER_HANDLE_DELIM) {
            return Err(format!(
                "invalid human principal '{id}': '{OWNER_HANDLE_DELIM}' is reserved for user-owned agent handles"
            ));
        }
        if fetch_live_actor_json(state, id).await?.is_none() {
            if !(id == crate::backend::DEFAULT_HUMAN_PRINCIPAL
                && (is_system || roster_humans.contains("owner")))
            {
                validate_member_id(bare)?;
            }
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
    } else if existing.is_none() {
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
mod store_members_guard_tests {
    use super::*;
    use crate::backend::CommitPrivilege;
    use impromptu_core::BoxFut;
    use serde_json::Value;

    fn member_put(pk: &str) -> CommitOp {
        CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(pk.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(pk.into())),
                ("role".into(), SqlVal::Text("member".into())),
                ("status".into(), SqlVal::Text("active".into())),
            ]),
            actor: "human:bob".into(),
            silent: false,
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn admin_store_members_rejects_missing_state_and_bad_limit_probe() {
        let pw = ProtectedWrites::default();
        let tags = BTreeSet::new();
        let ops = [
            member_put("human:eve"),
            CommitOp::TablePatch {
                table: "store_members".into(),
                pk: SqlVal::Text("human:eve".into()),
                fields: BTreeMap::from([("status".into(), SqlVal::Text("suspended".into()))]),
                actor: "human:bob".into(),
                silent: false,
            },
            CommitOp::TableDelete {
                table: "store_members".into(),
                pk: SqlVal::Text("human:eve".into()),
                actor: "human:bob".into(),
                silent: false,
            },
        ];
        for op in &ops {
            let res = pw
                .validate_commit_inner(
                    "human:bob",
                    &[],
                    std::slice::from_ref(op),
                    &tags,
                    &None,
                    CommitPrivilege::Admin,
                )
                .await;
            assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "{op:?}: {res:?}");
        }
        // Owner and SingleUser remain unaffected when state is absent.
        for auth in [CommitPrivilege::Owner] {
            pw.validate_commit_inner("human:alice", &[], &[CommitOp::TableDelete {
                table: "store_members".into(),
                pk: SqlVal::Text("human:eve".into()),
                actor: "human:alice".into(),
                silent: false,
            }], &tags, &None, auth)
                .await
                .unwrap();
        }
        // Absent/empty limit=1 denies Admin insert; non-array or error propagates as Backend.
        for (probe, want_backend) in [
            (Ok(None), false),
            (Ok(Some(json!([]))), false),
            (Ok(Some(json!({}))), true),
            (Ok(Some(json!("bad"))), true),
            (Ok(Some(Value::Null)), true),
            (Ok(Some(json!(7))), true),
            (Err("limit probe failed".to_string()), true),
        ] {
            let sf: Option<StateFn> = Some(Arc::new(
                move |key: String| -> BoxFut<Result<Option<Value>, String>> {
                    let out = if key == "table:store_members?limit=1" {
                        probe.clone()
                    } else {
                        Ok(None)
                    };
                    Box::pin(async move { out })
                },
            ));
            let res = pw
                .validate_commit_inner(
                    "human:bob",
                    &[],
                    &[member_put("human:eve")],
                    &tags,
                    &sf,
                    CommitPrivilege::Admin,
                )
                .await;
            if want_backend {
                assert!(matches!(res, Err(CommitError::Backend(_))), "{res:?}");
            } else {
                assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "{res:?}");
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn human_actor_profile_fields_are_self_only_and_validated() {
        let pw = ProtectedWrites::default();
        let tags = BTreeSet::new();
        let sha = "b".repeat(64);
        let existing_alice = json!({
            "id": "human:alice",
            "tags": ["actor", "human", "role:member"],
            "owner": "human:alice",
            "body": { "display_name": "Alice", "bio": "Keep me" },
            "version": 1,
            "updated_at": 10,
            "deleted": false,
        });
        let sf: Option<StateFn> = Some(Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
            let out = if key == "node:human:alice" {
                Ok(Some(existing_alice.clone()))
            } else {
                Ok(None)
            };
            Box::pin(async move { out })
        }));

        // Owner `human:bob` may update non-profile fields/tags when preserving Alice's profile,
        // but cannot overwrite, patch, or wipe any profile field on `human:alice`.
        pw.validate_commit_inner(
            "human:bob",
            &[],
            &[CommitOp::PutNode {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "human".into(), "role:member".into()],
                owner: "human:alice".into(),
                body: json!({ "display_name": "Alice", "bio": "Keep me", "meta": { "ok": true } }),
            }],
            &tags,
            &sf,
            CommitPrivilege::Owner,
        )
        .await
        .expect("owner preserving identical profile fields succeeds");

        for bad_op in [
            CommitOp::PutNode {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "human".into()],
                owner: "human:alice".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("human:alice".into()),
                tags: vec!["actor".into(), "human".into()],
                owner: "human:alice".into(),
                body: json!({ "display_name": "Evil", "bio": "Keep me" }),
            },
            CommitOp::PatchNode {
                id: "human:alice".into(),
                patch: json!({ "display_name": null }),
                actor: "human:bob".into(),
            },
            CommitOp::PatchNode {
                id: "human:alice".into(),
                patch: json!({ "title": "Spoof" }),
                actor: "human:bob".into(),
            },
        ] {
            let res = pw
                .validate_commit_inner("human:bob", &[], &[bad_op], &tags, &sf, CommitPrivilege::Owner)
                .await;
            assert!(matches!(res, Err(CommitError::PermissionDenied(_))), "{res:?}");
        }

        // Self `human:alice` can patch valid fields (including proxied blob avatar with base path)
        // and clear via null, while invalid values and PutNode nulls fail validation.
        pw.validate_commit_inner(
            "human:alice",
            &[],
            &[CommitOp::PatchNode {
                id: "human:alice".into(),
                patch: json!({
                    "display_name": "Alice Chen",
                    "handle": "alice_1",
                    "title": "Engineer",
                    "bio": null,
                    "avatar": format!("/imp/stores/team-a/api/v1/blobs/{sha}"),
                }),
                actor: "human:alice".into(),
            }],
            &tags,
            &sf,
            CommitPrivilege::None,
        )
        .await
        .expect("self valid profile patch succeeds");

        for bad_patch in [
            json!({ "display_name": "" }),
            json!({ "display_name": "   " }),
            json!({ "display_name": "x".repeat(129) }),
            json!({ "display_name": "a\nb" }),
            json!({ "handle": "bad--id" }),
            json!({ "handle": "UPPER" }),
            json!({ "title": "x".repeat(129) }),
            json!({ "bio": "x".repeat(501) }),
            json!({ "avatar": "javascript:alert(1)" }),
            json!({ "avatar": format!("//evil.test/stores/a/api/v1/blobs/{sha}") }),
            json!({ "avatar": format!("/stores/../api/v1/blobs/{sha}") }),
            json!({ "avatar": format!("/other/api/v1/blobs/{sha}") }),
        ] {
            let res = pw
                .validate_commit_inner(
                    "human:alice",
                    &[],
                    &[CommitOp::PatchNode {
                        id: "human:alice".into(),
                        patch: bad_patch.clone(),
                        actor: "human:alice".into(),
                    }],
                    &tags,
                    &sf,
                    CommitPrivilege::None,
                )
                .await;
            assert!(matches!(res, Err(CommitError::Validation(_))), "{bad_patch}: {res:?}");
        }

        let put_null = pw
            .validate_commit_inner(
                "human:alice",
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "human".into()],
                    owner: "human:alice".into(),
                    body: json!({ "display_name": null }),
                }],
                &tags,
                &None,
                CommitPrivilege::None,
            )
            .await;
        assert!(matches!(put_null, Err(CommitError::Validation(_))), "{put_null:?}");
    }
}
