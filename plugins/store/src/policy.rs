//! Built-in `ProtectedWrites` (`store.commit.before`, priority `-100`) and per-principal
//! HMAC-SHA256 OOP `store/commit` capability-token authentication.

use crate::backend::{
    is_actor_principal, is_agent_principal, is_human_principal, is_store_principal, normalize_tag,
    normalize_tags, validate_edge_kind, validate_put_edge_kind, CommitError, CommitOp, Edge, Handle,
    Node, NodeTagEntry, Precondition, SqlVal, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use crate::orm::{
    EdgeSchema, GraphSchemaHandle, GraphSchemaRegistry, NodeSchema, TypedEdge, TypedNode,
};
use crate::store::Store;
use impromptu_core::{state_get_typed, Context, Func, Output, Plugin, StateFn};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Privileged `role:*` tags that only a `human:*` caller (or internal `"store"`) may grant
/// and that can never be delegated via self-node tag delegation.
pub const PRIVILEGED_ROLE_TAGS: &[&str] = &["role:owner", "role:admin", "role:editor"];

/// Declarative Store pre-commit write-protection rules injected into [`ProtectedWrites`].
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
        for p in other.protected_node_id_prefixes {
            if !self.protected_node_id_prefixes.contains(&p) {
                self.protected_node_id_prefixes.push(p);
            }
        }
        for p in other.protected_tag_prefixes {
            if !self.protected_tag_prefixes.contains(&p) {
                self.protected_tag_prefixes.push(p);
            }
        }
        self.human_only_tables.extend(other.human_only_tables);
        self.self_pk_tables.extend(other.self_pk_tables);
        self.caller_subject_edge_kinds.extend(other.caller_subject_edge_kinds);
        self.non_delegable_tags.extend(other.non_delegable_tags);
        for p in other.delegable_tag_prefixes {
            if !self.delegable_tag_prefixes.contains(&p) {
                self.delegable_tag_prefixes.push(p);
            }
        }
        for p in other.mutable_tag_prefixes {
            if !self.mutable_tag_prefixes.contains(&p) {
                self.mutable_tag_prefixes.push(p);
            }
        }
        for p in other.store_mutable_tag_prefixes {
            if !self.store_mutable_tag_prefixes.contains(&p) {
                self.store_mutable_tag_prefixes.push(p);
            }
        }
        for p in other.self_target_event_prefixes {
            if !self.self_target_event_prefixes.contains(&p) {
                self.self_target_event_prefixes.push(p);
            }
        }
    }
}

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
        human_only_tables: ["tool_grants", "plugins", "skill_paths", "oop_widgets", "oop_layouts"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        self_pk_tables: BTreeSet::new(),
        caller_subject_edge_kinds: BTreeSet::new(),
        non_delegable_tags: PRIVILEGED_ROLE_TAGS.iter().map(|s| (*s).to_string()).collect(),
        delegable_tag_prefixes: vec!["role:".to_string()],
        mutable_tag_prefixes: vec!["status:".to_string()],
        store_mutable_tag_prefixes: vec!["channel:".to_string()],
        self_target_event_prefixes: vec!["supervisor:".to_string()],
    }
}

pub const PROTECTED_WRITES_PLUGIN: &str = "protected_writes";
pub const PROTECTED_WRITES_PRIORITY: i32 = -100;
pub const PERMISSION_DENIED_PREFIX: &str = "permission denied: ";

/// Trusted host/UI-only 32-byte hex secret env var (never passed in `argv`, scrubbed from
/// untrusted child processes and `Shell` env passthrough).
pub const STORE_ADMIN_TOKEN_ENV: &str = "IMP_STORE_ADMIN_TOKEN";
/// Per-principal capability token env var (`"<principal>.<hex_hmac_sha256(secret, scope||0x00||principal)>"`).
pub const STORE_AUTH_TOKEN_ENV: &str = "IMP_STORE_AUTH_TOKEN";
/// Host-authorized agent-delegated tag token prefix (`"delegate-tag:<agent_principal>:<role>.<hex_hmac>"`).
pub const STORE_DELEGATED_TAG_SCOPE_PREFIX: &str = "delegate-tag:";
/// Default scope label used when no explicit store scope is configured.
pub const DEFAULT_AUTH_SCOPE: &str = "default";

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
}

fn schema_handle_is_inactive(handle: &GraphSchemaHandle) -> bool {
    handle.snapshot().is_inactive()
}

/// Returns `true` when `node` carries `visibility:<marker>` in `node.tags`,
/// `node.body["visibility"]`, or `node.body["tags"]`.
pub fn node_has_visibility_marker(node: &Node, marker: &str) -> bool {
    let tagged = format!("visibility:{marker}");
    if node.has_tag(&tagged) {
        return true;
    }
    if node
        .body
        .get("visibility")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|v| v.trim().eq_ignore_ascii_case(marker))
    {
        return true;
    }
    node.body
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .any(|t| t.trim().eq_ignore_ascii_case(&tagged))
        })
}

/// Denies mutations/probes targeting an existing active visibility-restricted node:
/// - `visibility:owner_only` requires `human:*` or `store`.
/// - `visibility:private` / `visibility:self` requires `store` or `node.owner == caller`.
pub fn check_node_visibility_write(caller: &str, node: &Node) -> Result<(), CommitError> {
    let caller = caller.trim();
    let is_store = is_store_principal(caller);
    let is_human = is_human_principal(caller);
    let is_privileged = is_store || is_human;
    if node_has_visibility_marker(node, "owner_only") && !is_privileged {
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

    pub(crate) fn schema_handle(&self) -> GraphSchemaHandle {
        self.schema_registry.share()
    }

    pub(crate) fn set_schema_handle(&mut self, handle: GraphSchemaHandle) {
        self.schema_registry = handle;
    }

    pub(crate) fn shared_clone(&self) -> Self {
        let mut out = self.clone();
        out.schema_registry = self.schema_registry.share();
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
            && (clean == STORE_META_NODE_ID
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
        !clean.is_empty() && self.human_only_tables.contains(&clean)
    }

    pub fn is_self_pk_table(&self, table: &str) -> bool {
        let clean = table.trim().to_ascii_lowercase();
        !clean.is_empty() && self.self_pk_tables.contains(&clean)
    }

    pub fn is_actor_subject_edge(&self, kind: &str) -> bool {
        let clean = kind.trim().to_ascii_lowercase();
        !clean.is_empty() && self.actor_subject_edge_kinds.contains(&clean)
    }

    /// Checks `state:*` namespace isolation:
    /// - `state:store:*`: only `"store"` may mutate/delete.
    /// - `state:human:<id>:<key>` and `state:agent:<id>:<key>`: only that exact `<actor>` or
    ///   `"store"` may mutate/delete.
    /// - Any other `state:*` key: only `"store"` may mutate/delete.
    pub fn check_state_namespace(&self, id: &str, caller: &str) -> Result<(), CommitError> {
        let clean = id.trim();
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
        let caller = caller.trim();
        if !is_store_principal(caller) && !is_actor_principal(caller) {
            return Err(deny(format!(
                "caller '{caller}' must be canonical 'human:<id>', 'agent:<id>', or 'store'"
            )));
        }
        let is_store = is_store_principal(caller);
        let is_human = is_human_principal(caller);
        let is_privileged = is_store || is_human;

        // Snapshot the immutable graph schema registry once per commit (O(1) Arc clone, zero
        // lock held across awaits, zero extra `store.commit.before` hooks).
        let schema_reg = self.schema_registry.snapshot();
        let schema_active = !schema_reg.is_inactive();

        // Track nodes created/updated earlier in the same atomic commit so intra-batch
        // AddTags/RemoveTags/DeleteNode/PutEdge see consistent ownership and final tags/body.
        let mut staged_nodes: BTreeMap<String, Option<Node>> = BTreeMap::new();
        let mut initial_node_tags: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
        let mut pending_put_edges: BTreeMap<(String, Handle, String), &EdgeSchema> =
            BTreeMap::new();
        let mut staged_owned_by: BTreeMap<String, String> = BTreeMap::new();

        // Check Precondition::NodeVersion probes before ops (including create-only expected: 0 CAS)
        // so unauthorized callers cannot probe existence or version on visibility-restricted nodes.
        for p in preconditions {
            if let Precondition::NodeVersion { id, .. } = p {
                let nid = id.trim();
                if !nid.is_empty() {
                    if let Some(cur) = lookup_active_node(nid, &staged_nodes, state).await? {
                        check_node_visibility_write(caller, &cur)?;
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
                        self.check_state_namespace(nid, caller)?;
                    }
                    // Symmetric actor identity isolation: non-privileged callers can only
                    // create/update their own `agent:<id>` actor node and never a `human:*` node.
                    if let Some(nid) = clean_id {
                        if (nid.starts_with("human:") || nid.starts_with("agent:"))
                            && !is_privileged
                            && nid != caller
                        {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify actor node '{nid}'"
                            )));
                        }
                    }
                    if !is_privileged && norm_tags.iter().any(|t| t == "human") {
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
                            check_node_visibility_write(caller, cur)?;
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
                    self.check_state_namespace(nid, caller)?;
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && nid != caller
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
                            check_node_visibility_write(caller, &cur)?;
                            if self.is_protected_node(Some(nid), &cur.tags) && !is_privileged {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot modify protected node '{nid}'"
                                )));
                            }
                            if schema_active {
                                initial_node_tags
                                    .entry(nid.to_string())
                                    .or_insert_with(|| Some(cur.tags.clone()));
                            }
                            crate::backend::apply_json_merge_patch(&mut cur.body, patch)
                                .map_err(CommitError::Validation)?;
                            cur.version += 1;
                            staged_nodes.insert(nid.to_string(), Some(cur));
                        }
                    }
                }
                CommitOp::DeleteNode { id, actor } => {
                    check_op_actor(caller, actor, is_store)?;
                    let nid = id.trim();
                    self.check_state_namespace(nid, caller)?;
                    if self.is_protected_node_id(nid) && !is_privileged {
                        return Err(deny(format!(
                            "caller '{caller}' cannot delete protected node '{nid}'"
                        )));
                    }
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && nid != caller
                    {
                        return Err(deny(format!(
                            "caller '{caller}' cannot delete actor node '{nid}'"
                        )));
                    }
                    if let Some(cur) = lookup_active_node(nid, &staged_nodes, state).await? {
                        check_node_visibility_write(caller, &cur)?;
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
                    self.check_state_namespace(nid, caller)?;
                    let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                    if !is_privileged && norm_tags.iter().any(|t| t == "human") {
                        return Err(deny(format!("caller '{caller}' cannot assign 'human' tag")));
                    }
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && nid != caller
                    {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify tags on actor node '{nid}'"
                        )));
                    }
                    let existing = lookup_active_node(nid, &staged_nodes, state).await?;
                    if let Some(ref cur) = existing {
                        check_node_visibility_write(caller, cur)?;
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
                        if schema_active {
                            initial_node_tags
                                .entry(nid.to_string())
                                .or_insert_with(|| Some(cur.tags.clone()));
                        }
                        let mut merged: BTreeSet<String> = cur.tags.into_iter().collect();
                        merged.extend(norm_tags);
                        cur.tags = merged.into_iter().collect();
                        cur.version += 1;
                        staged_nodes.insert(nid.to_string(), Some(cur));
                    }
                }
                CommitOp::RemoveTags { id, tags, actor } => {
                    check_op_actor(caller, actor, is_store)?;
                    let nid = id.trim();
                    self.check_state_namespace(nid, caller)?;
                    let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && nid != caller
                    {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify tags on actor node '{nid}'"
                        )));
                    }
                    let existing = lookup_active_node(nid, &staged_nodes, state).await?;
                    if let Some(ref cur) = existing {
                        check_node_visibility_write(caller, cur)?;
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
                        if schema_active {
                            initial_node_tags
                                .entry(nid.to_string())
                                .or_insert_with(|| Some(cur.tags.clone()));
                        }
                        cur.tags.retain(|t| !norm_tags.contains(t));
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
                CommitOp::EmitEvent { actor, target, .. } => {
                    check_op_actor(caller, actor, is_store)?;
                    let t = target.trim();
                    for pfx in &self.self_target_event_prefixes {
                        if let Some(suffix) = t.strip_prefix(pfx.as_str()) {
                            if !is_authorized_self_target_caller(caller, suffix) {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot emit restricted control event to '{t}'"
                                )));
                            }
                        }
                    }
                }
                CommitOp::TablePut {
                    table, pk, actor, ..
                }
                | CommitOp::TablePatch {
                    table, pk, actor, ..
                }
                | CommitOp::TableDelete {
                    table, pk, actor, ..
                } => {
                    check_op_actor(caller, actor, is_store)?;
                    if self.is_human_only_table(table) && !is_privileged {
                        return Err(deny(format!(
                            "table '{table}' requires human or store caller, got '{caller}'"
                        )));
                    }
                    if self.is_self_pk_table(table) && !is_privileged {
                        let pk_str = match pk {
                            SqlVal::Text(s) => s.trim(),
                            _ => "",
                        };
                        if pk_str.is_empty() || pk_str != caller {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify row '{pk_str}' in self-pk table '{table}'"
                            )));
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
            &["node:*", "tag_entries:*"],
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
/// rows (`tags == ["state"]`) from `enforce_registered_schemas` unless a plugin explicitly
/// registered a `"state"` [`NodeSchema`].
pub fn validate_node_with_builtin_state(
    schema_reg: &GraphSchemaRegistry,
    node_id: Option<&str>,
    prev_tags: Option<&[String]>,
    next_tags: &[String],
    body: &serde_json::Value,
) -> Result<(), CommitError> {
    let is_untyped_state_tags = |ts: &[String]| {
        ts.iter().any(|t| t == "state") && matches!(schema_reg.node_kind_of(ts), Ok(None))
    };
    if schema_reg.node_schema("state").is_none()
        && is_untyped_state_tags(next_tags)
        && prev_tags.is_none_or(is_untyped_state_tags)
        && node_id.is_some_and(|nid| {
            parse_actor_state_node_id(nid).is_some()
                || nid.strip_prefix("state:store:").is_some_and(|k| !k.is_empty())
        })
    {
        return Ok(());
    }
    schema_reg
        .validate_node(node_id, prev_tags, next_tags, body)
        .map_err(CommitError::Validation)
}

/// Parses `"state:human:<id>:<key>"` or `"state:agent:<id>:<key>"` into `("<actor>", "<key>")`.
pub fn parse_actor_state_node_id(node_id: &str) -> Option<(String, &str)> {
    let rest = node_id.trim().strip_prefix("state:")?;
    for kind in ["human", "agent"] {
        if let Some(after_kind) = rest.strip_prefix(kind).and_then(|s| s.strip_prefix(':')) {
            let (id, key) = after_kind.split_once(':')?;
            let actor = format!("{kind}:{id}");
            if is_actor_principal(&actor) && !key.is_empty() {
                return Some((actor, key));
            }
        }
    }
    None
}

/// Formats the canonical state-node ID for an actor (`"state:<actor>:<key>"`) or `"state:store:<key>"`.
pub fn format_state_node_id(actor: &str, key: &str) -> Result<String, String> {
    let a = actor.trim();
    let k = crate::backend::validate_id("state key", key)?;
    if k.starts_with("node:") || k.starts_with("state:") {
        return Err(format!("state key '{k}' uses reserved prefix"));
    }
    if a != STORE_PRINCIPAL && !is_actor_principal(a) {
        return Err(format!("invalid state namespace owner '{a}'"));
    }
    let full = format!("state:{a}:{k}");
    crate::backend::validate_id("state node id", &full)?;
    Ok(full)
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
// Per-principal HMAC-SHA256 OOP Store capability tokens
// ---------------------------------------------------------------------------

const HMAC_BLOCK_LEN: usize = 64;

/// Computes standard RFC 2104 HMAC-SHA256 over concatenated `parts` using `sha2::Sha256`.
/// Constant-time MAC verification uses `subtle::ConstantTimeEq` and hex encoding uses `hex`.
pub fn hmac_sha256(secret: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_BLOCK_LEN];
    if secret.len() > HMAC_BLOCK_LEN {
        let digest = Sha256::digest(secret);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }
    let mut ipad = [0x36u8; HMAC_BLOCK_LEN];
    let mut opad = [0x5cu8; HMAC_BLOCK_LEN];
    for i in 0..HMAC_BLOCK_LEN {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    for p in parts {
        inner.update(p);
    }
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut mac = [0u8; 32];
    mac.copy_from_slice(&out);
    mac
}

pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    use subtle::ConstantTimeEq;
    bool::from(a.ct_eq(b))
}

pub(crate) fn decode_hex_32(raw: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(raw.trim(), &mut out).ok()?;
    Some(out)
}

/// Reads 32 cryptographically random bytes from OS `/dev/urandom`.
pub fn generate_store_secret() -> Result<[u8; 32], String> {
    use std::io::Read;
    let mut buf = [0u8; 32];
    let mut f = std::fs::File::open("/dev/urandom")
        .map_err(|e| format!("failed to open /dev/urandom for store secret: {e}"))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("failed to read 32 random bytes for store secret: {e}"))?;
    Ok(buf)
}

pub fn normalize_auth_scope(scope: Option<&str>) -> &str {
    scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AUTH_SCOPE)
}

/// Mints a per-principal OOP Store capability token:
/// `"<principal>.<hex_hmac_sha256(secret, scope || 0x00 || principal)>"`.
///
/// Unconditionally refuses to mint tokens for `"store"` or non-canonical principals.
pub fn mint_store_auth_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    principal: &str,
) -> Result<String, String> {
    let p = principal.trim();
    if is_store_principal(p) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}principal 'store' is reserved for in-daemon commits"
        ));
    }
    if !is_actor_principal(p) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}cannot mint store token for non-canonical principal '{p}'"
        ));
    }
    let sc = normalize_auth_scope(scope);
    let mac = hmac_sha256(secret, &[sc.as_bytes(), &[0u8], p.as_bytes()]);
    Ok(format!("{p}.{}", hex::encode(mac)))
}

/// Verifies a capability token in constant time and returns its authenticated canonical principal.
/// Rejects `"store"`, bare `"human"`, tampered/wrong-scope MACs, and malformed tokens.
pub fn verify_store_auth_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    token: &str,
) -> Result<String, String> {
    let t = token.trim();
    let Some((principal, hex_mac)) = t.rsplit_once('.') else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed store auth token"
        ));
    };
    if is_store_principal(principal) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}principal 'store' is forbidden on external RPC sessions"
        ));
    }
    if !is_actor_principal(principal) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid principal '{principal}' in store auth token"
        ));
    }
    let Some(got_mac) = decode_hex_32(hex_mac) else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed store auth token MAC"
        ));
    };
    let sc = normalize_auth_scope(scope);
    let expected = hmac_sha256(secret, &[sc.as_bytes(), &[0u8], principal.as_bytes()]);
    if !ct_eq_32(&got_mac, &expected) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid store auth token signature"
        ));
    }
    Ok(principal.to_string())
}

/// Mints a host-authorized delegated tag token for `agent:<id>` validated against
/// [`host_protected_writes_rules`] (`delegable_tag_prefixes` minus `non_delegable_tags`).
/// Use [`mint_delegated_tag_token_with_rules`] when a store uses custom [`ProtectedWritesRules`].
pub fn mint_delegated_tag_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    tag: &str,
) -> Result<String, String> {
    mint_delegated_tag_token_with_rules(
        secret,
        scope,
        agent_principal,
        tag,
        &host_protected_writes_rules(),
    )
}

/// Mints a host-authorized delegated tag token for `agent:<id>` validated against `rules`
/// (`rules.delegable_tag_prefixes` minus `rules.non_delegable_tags`).
pub fn mint_delegated_tag_token_with_rules(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    tag: &str,
    rules: &ProtectedWritesRules,
) -> Result<String, String> {
    let ap = agent_principal.trim();
    if !is_agent_principal(ap) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated tag token requires canonical 'agent:<id>', got '{ap}'"
        ));
    }
    let rt = normalize_tag(tag)?;
    if !rules
        .delegable_tag_prefixes
        .iter()
        .any(|p| !p.is_empty() && rt.starts_with(&p.to_ascii_lowercase()))
    {
        return Err(format!(
            "delegated tag token requires delegable tag, got '{rt}'"
        ));
    }
    if rules
        .non_delegable_tags
        .iter()
        .any(|nd| nd.eq_ignore_ascii_case(&rt))
    {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated tag token cannot grant non-delegable tag '{rt}'"
        ));
    }
    let sc = normalize_auth_scope(scope);
    let mac = hmac_sha256(
        secret,
        &[
            STORE_DELEGATED_TAG_SCOPE_PREFIX.as_bytes(),
            sc.as_bytes(),
            &[0u8],
            ap.as_bytes(),
            &[0u8],
            rt.as_bytes(),
        ],
    );
    Ok(format!("{rt}.{}", hex::encode(mac)))
}

/// Verifies a host-authorized delegated tag token for `agent_principal` against
/// [`host_protected_writes_rules`], returning the canonical delegable tag.
/// Use [`verify_delegated_tag_token_with_rules`] when a store uses custom [`ProtectedWritesRules`].
pub fn verify_delegated_tag_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    token: &str,
) -> Result<String, String> {
    verify_delegated_tag_token_with_rules(
        secret,
        scope,
        agent_principal,
        token,
        &host_protected_writes_rules(),
    )
}

/// Verifies a host-authorized delegated tag token for `agent_principal` against `rules`
/// (`rules.delegable_tag_prefixes` minus `rules.non_delegable_tags`), returning the canonical tag.
pub fn verify_delegated_tag_token_with_rules(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    token: &str,
    rules: &ProtectedWritesRules,
) -> Result<String, String> {
    let ap = agent_principal.trim();
    if !is_agent_principal(ap) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid agent principal '{ap}'"
        ));
    }
    let Some((rt, hex_mac)) = token.trim().rsplit_once('.') else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed delegated tag token"
        ));
    };
    let rt = normalize_tag(rt).map_err(|e| format!("{PERMISSION_DENIED_PREFIX}{e}"))?;
    if !rules
        .delegable_tag_prefixes
        .iter()
        .any(|p| !p.is_empty() && rt.starts_with(&p.to_ascii_lowercase()))
        || rules
            .non_delegable_tags
            .iter()
            .any(|nd| nd.eq_ignore_ascii_case(&rt))
    {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}forbidden delegated tag '{rt}'"
        ));
    }
    let Some(got) = decode_hex_32(hex_mac) else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed delegated tag token MAC"
        ));
    };
    let sc = normalize_auth_scope(scope);
    let expected = hmac_sha256(
        secret,
        &[
            STORE_DELEGATED_TAG_SCOPE_PREFIX.as_bytes(),
            sc.as_bytes(),
            &[0u8],
            ap.as_bytes(),
            &[0u8],
            rt.as_bytes(),
        ],
    );
    if !ct_eq_32(&got, &expected) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid delegated tag token signature"
        ));
    }
    Ok(rt)
}

/// Derives the `0600` sidecar admin-secret file path adjacent to a Unix store socket.
pub fn socket_admin_token_path(socket_path: &Path) -> PathBuf {
    let mut os = socket_path.as_os_str().to_os_string();
    os.push(".token");
    PathBuf::from(os)
}

/// Writes the 32-byte admin secret hex string atomically with strict `0600` permissions via a
/// random-suffixed `O_CREAT | O_EXCL` (`create_new(true)`) sibling tempfile so pre-existing files
/// or symlinks are never followed and permissive modes cannot be preserved.
pub fn write_admin_token_file(path: &Path, secret: &[u8; 32]) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create token dir {}: {e}", parent.display()))?;
    }
    let hex_secret = hex::encode(secret);
    let nonce = generate_store_secret()?;
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        hex::encode(&nonce[..16])
    ));
    let tmp = PathBuf::from(tmp_os);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .map_err(|e| format!("create admin token file {}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(hex_secret.as_bytes()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write admin token file {}: {e}", tmp.display()));
    }
    f.sync_all().ok();
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename admin token file {}: {e}", path.display()));
    }
    Ok(())
}

/// Reads and decodes a 32-byte admin secret from `path` (returns `None` when absent/unreadable).
pub fn read_admin_token_file(path: &Path) -> Option<[u8; 32]> {
    let raw = std::fs::read_to_string(path).ok()?;
    decode_hex_32(&raw)
}

/// Reads `IMP_STORE_ADMIN_TOKEN` from environment if set and valid.
pub fn read_admin_token_env() -> Option<[u8; 32]> {
    let raw = std::env::var(STORE_ADMIN_TOKEN_ENV).ok()?;
    decode_hex_32(&raw)
}

/// Returns `true` if an env var name is a store auth secret that must never be inherited by
/// untrusted child processes or `Shell` commands unless explicitly minted for that child.
pub fn is_store_secret_env(key: &str) -> bool {
    matches!(key, STORE_ADMIN_TOKEN_ENV | STORE_AUTH_TOKEN_ENV)
}

// ---------------------------------------------------------------------------
// Canonical multi-user principal/handle grammar & O(1) `owned_by` ownership
// ---------------------------------------------------------------------------

/// Single authoritative, immutable agent-ownership edge kind (`agent:<owner>--<name> -> human:<owner>`).
pub const EDGE_KIND_OWNED_BY: &str = "owned_by";
/// Reserved delimiter separating `<owner>` from `<name>` on user-owned agent principals.
pub const OWNER_HANDLE_DELIM: &str = "--";
/// Maximum byte length of a multi-user human member ID `<owner>`.
pub const MAX_MEMBER_ID_LEN: usize = 24;
/// Maximum byte length of a user-owned agent's base local `<name>` (before `-f-<hex>` fork suffix).
pub const MAX_OWNED_AGENT_LOCAL_LEN: usize = 24;
/// Maximum byte length of an unprefixed shared team-agent `<name>` (before `-f-<hex>` fork suffix).
pub const MAX_TEAM_AGENT_ID_LEN: usize = 48;
/// Maximum byte length of a bare agent principal including `-f-<hex>` fork suffixes.
pub const MAX_AGENT_PRINCIPAL_LEN: usize = 64;
/// Store metadata node declaring `profile = "shared" | "personal"` (or `tenancy = "multi_user"`).
pub const STORE_META_NODE_ID: &str = "store:meta";

/// Bare tokens forbidden as multi-user human member IDs (`specs/multi-user.md` §3.2).
pub const RESERVED_MEMBER_IDS: &[&str] = &[
    "store", "system", "plugin", "agent", "role", "human", "owner", "local", "user", "you", "all",
    "personal", "team",
];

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

/// Returns `Some("human:<owner>")` when `principal` is an `agent:<owner>--<local>` handle.
pub fn owned_agent_namespace_owner(principal: &str) -> Option<String> {
    let bare = principal.trim().strip_prefix("agent:")?;
    let (owner, _) = bare.split_once(OWNER_HANDLE_DELIM)?;
    let owner = owner.trim();
    (!owner.is_empty() && !owner.contains(':')).then(|| format!("human:{}", owner.to_ascii_lowercase()))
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

/// Returns `true` when `node` (`store:meta`) marks a Store as shared / `MultiUser`.
pub fn is_multi_user_meta_body(body: &serde_json::Value) -> bool {
    body.get("profile").and_then(serde_json::Value::as_str) == Some("shared")
        || body.get("tenancy").and_then(serde_json::Value::as_str) == Some("multi_user")
        || body.pointer("/tenancy/mode").and_then(serde_json::Value::as_str) == Some("multi_user")
        || body.get("multi_user").and_then(serde_json::Value::as_bool) == Some(true)
}

/// `O(1)` lookup checking whether `store` declares a shared / `MultiUser` `store:meta` node.
pub fn is_multi_user_store(store: &Store) -> Result<bool, String> {
    Ok(store
        .node_get(STORE_META_NODE_ID)?
        .filter(|n| !n.deleted)
        .is_some_and(|n| is_multi_user_meta_body(&n.body)))
}

/// `O(1)` `StateFn` lookup checking whether `store:meta` declares a shared / `MultiUser` Store.
pub async fn is_multi_user_state(state: &Option<StateFn>) -> Result<bool, String> {
    let Some(node) = fetch_live_actor_json(state, STORE_META_NODE_ID).await? else {
        return Ok(false);
    };
    Ok(node.get("body").is_some_and(is_multi_user_meta_body))
}

fn direct_owned_by_from_edges(edges: &[Edge]) -> Option<String> {
    edges.iter().find_map(|e| {
        let d = e.dst.trim();
        (e.kind.trim() == EDGE_KIND_OWNED_BY && is_human_principal(d))
            .then(|| d.to_ascii_lowercase())
    })
}

/// Authoritative `O(1)` `controller_of(p)` using strictly the direct `owned_by -> human:<x>` edge
/// (zero `body.controller` read and zero transitive `spawned_by` ancestor walk).
pub fn controller_of_in_store(store: &Store, principal: &str) -> Result<Option<String>, String> {
    let p = principal.trim();
    if is_human_principal(p) {
        return Ok(Some(p.to_ascii_lowercase()));
    }
    if !is_agent_principal(p) {
        return Ok(None);
    }
    let edges = store.edge_list_kind(Some(p), None, Some(EDGE_KIND_OWNED_BY))?;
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

/// Fail-closed controller lookup for conflict-of-interest vetoes: reads the direct `owned_by` edge
/// first and falls back to the reserved `agent:<owner>--*` prefix only when an actor node has not
/// yet been registered on a Store without `Rbac` (never reads `body.controller`).
pub fn effective_controller_in_store(
    store: &Store,
    principal: &str,
) -> Result<Option<String>, String> {
    Ok(controller_of_in_store(store, principal)?
        .or_else(|| owned_agent_namespace_owner(principal)))
}

/// Async `StateFn` counterpart of [`effective_controller_in_store`].
pub async fn effective_controller_state(
    state: &Option<StateFn>,
    principal: &str,
    ops: &[CommitOp],
) -> Result<Option<String>, String> {
    Ok(controller_of_state(state, principal, ops)
        .await?
        .or_else(|| owned_agent_namespace_owner(principal)))
}

/// Shared canonical controller conflict-of-interest check used by both `ReviewGate` and
/// `plugins/tasks::review`: rejects when `reviewer_ctrl` is `Some(h)` and equals `candidate_ctrl`.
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

/// Counts distinct counting approvers, collapsing multiple actors sharing one `Some(controller)`
/// to a single vote while counting each unowned (`None`) actor independently.
pub fn count_distinct_approvers_in_store<'a>(
    store: &Store,
    approvers: impl IntoIterator<Item = &'a str>,
) -> Result<usize, String> {
    let mut keys = BTreeSet::new();
    for a in approvers {
        let clean = a.trim();
        if clean.is_empty() {
            continue;
        }
        let key = effective_controller_in_store(store, clean)?
            .unwrap_or_else(|| clean.to_ascii_lowercase());
        keys.insert(key);
    }
    Ok(keys.len())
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

/// Extracts immediate (1-hop, non-transitive) parent `agent:<id>` principals from actor tags/meta.
pub fn immediate_parent_agents(tags: &[String], meta: Option<&serde_json::Value>) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut push = |raw: &str| {
        let t = raw.trim();
        if t.is_empty() || t == STORE_PRINCIPAL || t.starts_with("human:") || t.starts_with("role:") || t.starts_with("node:") {
            return;
        }
        let cand = if t.starts_with("agent:") { t.to_string() } else { format!("agent:{t}") };
        if is_agent_principal(&cand) {
            out.insert(cand);
        }
    };
    for tag in tags {
        let clean = tag.trim().to_ascii_lowercase();
        if let Some(p) = clean.strip_prefix("spawned_by:").or_else(|| clean.strip_prefix("fork_of:")) {
            push(p);
        }
    }
    if let Some(m) = meta {
        for key in ["parent_agent_id", "parent_actor_id", "fork_of"] {
            if let Some(p) = m.get(key).and_then(serde_json::Value::as_str) {
                push(p);
            }
        }
    }
    out.into_iter().collect()
}

/// Returns `true` when actor `tags` or `meta` mark a fork (`fork_of:` tag or `meta.fork_of`).
pub fn actor_has_fork_marker(tags: &[String], meta: Option<&serde_json::Value>) -> bool {
    tags.iter().any(|t| {
        t.trim()
            .to_ascii_lowercase()
            .strip_prefix("fork_of:")
            .is_some_and(|v| !v.trim().is_empty())
    })
        || meta
            .and_then(|m| m.get("fork_of"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|v| !v.trim().is_empty())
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
    pub multi_user_cfg: bool,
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
                                    || matches!(
                                        lc.as_str(),
                                        "status:suspended" | "rbac:denied" | "offline"
                                    )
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
