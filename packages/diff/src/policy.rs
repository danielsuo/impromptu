//! Axiom-2 [`DiffGraphSchemas`] ([`GraphSchemaProvider`] registered on `ProtectedWrites` /
//! [`GraphSchemaRegistry`] with zero `store.commit.before` hooks) and fail-closed [`DiffPolicy`]
//! transition checks (`specs/diff-mode.md` §§3, 4.5, 7.2, 7.3, 7.6, 10.1):
//! - O(1) declarative schemas for `diff_snapshot`, `diff_review`, `diff_comment`, `diff_tour`,
//!   `diff_progress`, and reused canonical typed edges;
//! - chat/tag hygiene (forbids `message`, `post`, `cl`, `cl:*`, and `cl`/`pending_cl`/`submitted_cl`);
//! - non-empty canonical typed edge kinds on every `CommitOp::PutEdge` (rejects `None`, `""`, and
//!   retired/unregistered aliases);
//! - immutable `body.anchor` on existing `diff_comment` nodes;
//! - structural `local_only` publish exclusion (`local_only` can never transition to `published`,
//!   `remote_draft`, or `publish_failed`);
//! - non-human self-resolve (and `remote_resolved`-spoof) veto on human-authored `action` and
//!   `question` threads.

use crate::reanchor::validate_and_normalize_anchor;
use crate::types::{
    AuthorKind, CommentAnchor, CommentAuthor, CommentKind, CommentStatus, PublishState,
    EDGE_KIND_DEPENDS_ON, EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO, EDGE_KIND_REPLIES_TO,
    EDGE_KIND_SUBTASK_OF, EDGE_KIND_SUPERSEDED_BY, TAG_DIFF_COMMENT, TAG_DIFF_PROGRESS,
    TAG_DIFF_REPLY, TAG_DIFF_REVIEW, TAG_DIFF_SNAPSHOT, TAG_DIFF_TOUR, TAG_PREFIX_AUTHOR,
    TAG_PREFIX_CHANGE, TAG_PREFIX_DIFF, TAG_PREFIX_KIND, TAG_PREFIX_PUBLISH, TAG_PREFIX_ROLE,
    TAG_PREFIX_STATUS, TAG_TASK,
};
use impromptu_core::state::{
    apply_json_merge_patch, canonical_human_principal, effective_controller_backend,
    effective_controller_state, has_create_if_absent_node_pre, is_human_principal,
    is_store_principal, normalize_tag, owned_agent_namespace_owner, register_known_node_kinds,
    validate_non_empty_edge_kind, Caller, CommitError, CommitOp, CommitPrivilege, CommitProvenance,
    CommitResult, CommitValidateContext, CommitValidator, EdgeKind, EdgeSchema, FieldType,
    GraphSchemaProvider, GraphSchemaRegistry, GraphSchemaSink, Node, NodeKind, NodeSchema,
    NodeTagEntry, PipelineFut, Precondition, StoreBackend, StoreBackendExt,
    PERMISSION_DENIED_PREFIX,
};
use impromptu_core::{state_get_typed, StateFn};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

/// Stable [`CommitValidator`] registration name for [`DiffPolicy`].
pub const DIFF_POLICY_VALIDATOR_NAME: &str = "diff.policy";

/// All primary Store [`NodeKind`] tags owned by `packages/diff`.
pub const DIFF_NODE_KINDS: &[&str] = &[
    TAG_DIFF_SNAPSHOT,
    TAG_DIFF_REVIEW,
    TAG_DIFF_COMMENT,
    TAG_DIFF_TOUR,
    TAG_DIFF_PROGRESS,
];

const DIFF_COMMENT_STATUS_TAGS: &[&str] = &[
    "status:open",
    "status:in_progress",
    "status:addressed",
    "status:resolved",
];

const DIFF_REVIEW_STATUS_TAGS: &[&str] = &[
    "status:open",
    "status:approved",
    "status:changes_requested",
    "status:closed",
];

const FORBIDDEN_CHAT_AND_LEGACY_TAGS: &[&str] = &["message", "post", "cl"];
const FORBIDDEN_BODY_KEYS: &[&str] = &["cl", "pending_cl", "submitted_cl"];

/// Canonical non-empty typed edge kinds used by `packages/diff` (`specs/diff-mode.md` §§3, 7.2).
pub const DIFF_EDGE_KINDS: &[&str] = &[
    EDGE_KIND_DERIVED_FROM,
    EDGE_KIND_REPLIES_TO,
    EDGE_KIND_RELATES_TO,
    EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_SUBTASK_OF,
    EDGE_KIND_SUPERSEDED_BY,
];

fn node_kind(raw: &'static str) -> NodeKind {
    NodeKind::new(raw).expect("valid static diff NodeKind")
}

fn edge_kind(raw: &'static str) -> EdgeKind {
    EdgeKind::new(raw).expect("valid static diff EdgeKind")
}

/// Declarative O(1) [`NodeSchema`] for `diff_comment` nodes.
pub fn diff_comment_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(TAG_DIFF_COMMENT))
        .with_required_fields(["change_key", "anchor", "body", "author"])
        .with_field_type("change_ref", FieldType::NonEmptyString)
        .with_field_type("change_key", FieldType::NonEmptyString)
        .with_field_type("kind", FieldType::NonEmptyString)
        .with_field_type("status", FieldType::NonEmptyString)
        .with_field_type("publish_state", FieldType::NonEmptyString)
        .with_field_type("anchor", FieldType::Object)
        .with_field_type("body", FieldType::NonEmptyString)
        .with_field_type("author", FieldType::Object)
        .with_field_type("finding", FieldType::Object)
        .with_field_type("suggested_fix", FieldType::Object)
        .with_field_type("external", FieldType::Object)
        .with_field_type("resolution_ref", FieldType::Object)
        .with_field_type("remote_resolved_badge", FieldType::Boolean)
        .with_field_type("propose_resolve", FieldType::Boolean)
        .with_field_type("parent_id", FieldType::NonEmptyString)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_allowed_status_tags(DIFF_COMMENT_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
        .with_json_schema(json!({
            "type": "object",
            "required": ["change_key", "anchor", "body", "author"],
            "properties": {
                "change_key": { "type": "string", "minLength": 1 },
                "kind": {
                    "type": "string",
                    "enum": ["action", "question", "note", "finding"],
                },
                "status": {
                    "type": "string",
                    "enum": ["open", "in_progress", "addressed", "resolved"],
                },
                "publish_state": {
                    "type": "string",
                    "enum": [
                        "local_draft",
                        "local_only",
                        "remote_draft",
                        "published",
                        "publish_failed",
                    ],
                },
                "anchor": {
                    "type": "object",
                    "required": ["kind", "rev_id", "snapshot_hash"],
                    "properties": {
                        "kind": {
                            "type": "string",
                            "enum": [
                                "line",
                                "range",
                                "hunk",
                                "multi_hunk",
                                "file",
                                "slice",
                                "change",
                            ],
                        },
                        "rev_id": { "type": "string", "minLength": 1 },
                        "snapshot_hash": { "type": "string", "minLength": 1 },
                    },
                    "additionalProperties": true,
                },
                "body": { "type": "string", "minLength": 1 },
                "author": {
                    "type": "object",
                    "required": ["id", "display_name", "kind"],
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "display_name": { "type": "string", "minLength": 1 },
                        "kind": {
                            "type": "string",
                            "enum": ["human", "agent", "analyzer", "ci"],
                        },
                    },
                    "additionalProperties": true,
                },
                "cl": false,
                "pending_cl": false,
                "submitted_cl": false,
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for `diff_review` nodes.
pub fn diff_review_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(TAG_DIFF_REVIEW))
        .with_required_fields(["change_key", "review", "synced_at_ms"])
        .with_field_type("change_key", FieldType::NonEmptyString)
        .with_field_type("review", FieldType::Object)
        .with_field_type("sync_cursor", FieldType::String)
        .with_field_type("etag", FieldType::String)
        .with_field_type("synced_at_ms", FieldType::Integer)
        .with_allowed_status_tags(DIFF_REVIEW_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
        .with_json_schema(json!({
            "type": "object",
            "required": ["change_key", "review", "synced_at_ms"],
            "properties": {
                "change_key": { "type": "string", "minLength": 1 },
                "review": {
                    "type": "object",
                    "required": ["change_ref", "provider", "latest_rev"],
                    "properties": {
                        "change_ref": { "type": "string", "minLength": 1 },
                        "provider": { "type": "string", "minLength": 1 },
                        "latest_rev": { "type": "string", "minLength": 1 },
                    },
                    "additionalProperties": true,
                },
                "cl": false,
                "pending_cl": false,
                "submitted_cl": false,
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for `diff_snapshot` nodes.
pub fn diff_snapshot_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(TAG_DIFF_SNAPSHOT))
        .with_required_fields([
            "change_ref",
            "change_key",
            "provider",
            "title",
            "state",
            "mutable",
            "rev",
            "stats",
            "updated_at_ms",
        ])
        .with_field_type("change_ref", FieldType::NonEmptyString)
        .with_field_type("change_key", FieldType::NonEmptyString)
        .with_field_type("provider", FieldType::NonEmptyString)
        .with_field_type("aliases", FieldType::Array)
        .with_field_type("title", FieldType::String)
        .with_field_type("state", FieldType::NonEmptyString)
        .with_field_type("mutable", FieldType::Boolean)
        .with_field_type("rev", FieldType::Object)
        .with_field_type("revisions", FieldType::Array)
        .with_field_type("stats", FieldType::Object)
        .with_field_type("external_url", FieldType::NonEmptyString)
        .with_field_type("snapshot", FieldType::Object)
        .with_field_type("snapshot_blob", FieldType::NonEmptyString)
        .with_field_type("file_diffs", FieldType::Object)
        .with_field_type("file_diffs_blob", FieldType::NonEmptyString)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_json_schema(json!({
            "type": "object",
            "required": [
                "change_ref",
                "change_key",
                "provider",
                "title",
                "state",
                "mutable",
                "rev",
                "stats",
                "updated_at_ms",
            ],
            "properties": {
                "state": {
                    "type": "string",
                    "enum": ["draft", "pending", "landed", "abandoned"],
                },
                "cl": false,
                "pending_cl": false,
                "submitted_cl": false,
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for revision-pinned `diff_tour` nodes.
pub fn diff_tour_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(TAG_DIFF_TOUR))
        .with_required_fields([
            "change_key",
            "snapshot_hash",
            "schema_version",
            "source",
            "updated_at_ms",
        ])
        .with_field_type("change_key", FieldType::NonEmptyString)
        .with_field_type("snapshot_hash", FieldType::NonEmptyString)
        .with_field_type("base_snapshot_hash", FieldType::NonEmptyString)
        .with_field_type("schema_version", FieldType::Integer)
        .with_field_type("source", FieldType::NonEmptyString)
        .with_field_type("tour", FieldType::Object)
        .with_field_type("blob_ref", FieldType::NonEmptyString)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_json_schema(json!({
            "type": "object",
            "required": [
                "change_key",
                "snapshot_hash",
                "schema_version",
                "source",
                "updated_at_ms",
            ],
            "properties": {
                "schema_version": { "type": "integer", "minimum": 1 },
                "source": {
                    "type": "string",
                    "enum": ["deterministic", "synthesized", "hybrid"],
                },
                "cl": false,
                "pending_cl": false,
                "submitted_cl": false,
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for caller-scoped `diff_progress` nodes.
pub fn diff_progress_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(TAG_DIFF_PROGRESS))
        .with_required_fields([
            "change_ref",
            "change_key",
            "principal",
            "reviewed_hashes",
            "updated_at_ms",
        ])
        .with_field_type("change_ref", FieldType::NonEmptyString)
        .with_field_type("change_key", FieldType::NonEmptyString)
        .with_field_type("principal", FieldType::NonEmptyString)
        .with_field_type("last_seen_rev", FieldType::NonEmptyString)
        .with_field_type("last_seen_snapshot_hash", FieldType::NonEmptyString)
        .with_field_type("reviewed_hashes", FieldType::Array)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_json_schema(json!({
            "type": "object",
            "required": [
                "change_ref",
                "change_key",
                "principal",
                "reviewed_hashes",
                "updated_at_ms",
            ],
            "properties": {
                "reviewed_hashes": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                },
                "cl": false,
                "pending_cl": false,
                "submitted_cl": false,
            },
            "additionalProperties": true,
        }))
}

/// [`GraphSchemaProvider`] registering all `packages/diff` node schemas and reused canonical typed
/// edge schemas in O(1) inside `ProtectedWrites` / [`GraphSchemaRegistry`] (like
/// `InboxGraphSchemas`, with zero `store.commit.before` hooks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffGraphSchemas;

impl GraphSchemaProvider for DiffGraphSchemas {
    fn register_graph_schemas(&self, sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
        register_diff_graph_schemas_into(sink)
    }
}

/// Idempotently registers all `packages/diff` [`NodeSchema`]s and reused canonical [`EdgeSchema`]s
/// into `registry`, and records [`DIFF_NODE_KINDS`] in the process-wide known-kind table.
pub fn register_diff_graph_schemas(registry: &mut GraphSchemaRegistry) -> Result<(), String> {
    register_diff_graph_schemas_into(registry)
}

/// Idempotently registers all `packages/diff` [`NodeSchema`]s and reused canonical [`EdgeSchema`]s
/// into any [`GraphSchemaSink`], and records [`DIFF_NODE_KINDS`] in the process-wide known-kind
/// table.
pub fn register_diff_graph_schemas_into(registry: &mut dyn GraphSchemaSink) -> Result<(), String> {
    register_known_node_kinds(DIFF_NODE_KINDS.iter().copied());
    for schema in [
        diff_snapshot_node_schema(),
        diff_review_node_schema(),
        diff_comment_node_schema(),
        diff_tour_node_schema(),
        diff_progress_node_schema(),
    ] {
        registry.register_node(schema)?;
    }
    // Co-register identical canonical edge schemas reused by `packages/diff` (conflict-free with
    // `packages/tasks` and `packages/swarm`).
    for kind in [
        EDGE_KIND_DERIVED_FROM,
        EDGE_KIND_REPLIES_TO,
        EDGE_KIND_RELATES_TO,
        EDGE_KIND_DEPENDS_ON,
        EDGE_KIND_SUPERSEDED_BY,
    ] {
        registry.register_edge(EdgeSchema::any(edge_kind(kind)))?;
    }
    registry.register_edge(EdgeSchema::new(
        edge_kind(EDGE_KIND_SUBTASK_OF),
        [node_kind(TAG_TASK)],
        [node_kind(TAG_TASK)],
    ))?;
    Ok(())
}

fn cached_diff_schema_registry() -> &'static GraphSchemaRegistry {
    static REG: OnceLock<GraphSchemaRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let mut reg = GraphSchemaRegistry::new().with_require_non_empty_edge_kinds(true);
        register_diff_graph_schemas(&mut reg).expect("register static DiffGraphSchemas");
        reg
    })
}

/// Validates that a `CommitOp::PutEdge` `kind` in `packages/diff` is a non-empty canonical typed
/// edge kind in [`DIFF_EDGE_KINDS`] (rejecting `None`, `""`, invalid syntax, and retired aliases).
pub fn validate_diff_edge_kind(kind: Option<&str>) -> Result<&str, String> {
    let raw =
        kind.ok_or_else(|| "diff_policy: PutEdge requires a non-empty typed edge kind".to_string())?;
    validate_non_empty_edge_kind(raw).map_err(|e| format!("diff_policy: {e}"))?;
    if !DIFF_EDGE_KINDS.contains(&raw) {
        return Err(format!(
            "diff_policy: unrecognized or retired edge kind '{raw}' (expected one of {DIFF_EDGE_KINDS:?})"
        ));
    }
    Ok(raw)
}

/// Fail-closed domain transition validator for `packages/diff` writes (invoked directly at the
/// mutation boundary and usable on arbitrary [`CommitOp`] batches without registering any
/// `store.commit.before` hook).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffPolicy {
    pub enabled: bool,
    pub require_author_or_reviewer_resolve: bool,
}

impl Default for DiffPolicy {
    fn default() -> Self {
        Self { enabled: true, require_author_or_reviewer_resolve: false }
    }
}

#[derive(Clone, Copy)]
struct DiffCallerCtx<'a> {
    caller: &'a str,
    caller_ctrl: Option<&'a str>,
    require_author_or_reviewer_resolve: bool,
    caller_is_owner_or_admin: bool,
    untrusted: bool,
    strict_all_edges: bool,
}

fn node_has_active_owner_or_admin_tag(n: &Node, is_request: bool) -> bool {
    let has_role = if is_request {
        !n.has_tag("role:owner") && n.has_tag("role:admin")
    } else {
        n.has_tag("role:owner") || n.has_tag("role:admin")
    };
    has_role
        && !["disabled", "status:suspended", "role:revoked", "rbac:denied"]
            .iter()
            .any(|rev| n.has_tag(rev))
}

fn is_diff_or_change_tag(tag: &str) -> bool {
    tag.starts_with(TAG_PREFIX_DIFF) || tag.starts_with(TAG_PREFIX_CHANGE)
}

fn is_valid_review_role_tag(tag: &str) -> bool {
    matches!(
        tag.strip_prefix(TAG_PREFIX_ROLE),
        Some("authored" | "incoming" | "cc" | "linked")
    )
}

/// Returns a shared, idempotently registerable default [`DiffPolicy`] [`CommitValidator`].
pub fn diff_commit_validator() -> Arc<dyn CommitValidator> {
    static VALIDATOR: OnceLock<Arc<DiffPolicy>> = OnceLock::new();
    VALIDATOR.get_or_init(|| Arc::new(DiffPolicy::default())).clone()
}

impl DiffPolicy {
    pub const fn new(enabled: bool) -> Self {
        Self { enabled, require_author_or_reviewer_resolve: false }
    }

    pub const fn with_require_author_or_reviewer_resolve(mut self, required: bool) -> Self {
        self.require_author_or_reviewer_resolve = required;
        self
    }

    /// Validates `ops` by `caller` against live `store` state using [`DiffGraphSchemas`], typed
    /// edge-kind checks, and stateful `diff_comment`/`diff_review` transition invariants.
    pub fn validate_ops_on_store(
        &self,
        store: &dyn StoreBackend,
        caller: &str,
        ops: &[CommitOp],
    ) -> Result<(), String> {
        self.validate_ops_on_store_with_role(store, caller, ops, false)
    }

    /// Like [`Self::validate_ops_on_store`], accepting an explicit Store `Owner`/`Admin` bit from
    /// caller tenancy for `require_author_or_reviewer_resolve` (in addition to `role:owner`/`role:admin`
    /// tags on the caller's actor node).
    pub fn validate_ops_on_store_with_role(
        &self,
        store: &dyn StoreBackend,
        caller: &str,
        ops: &[CommitOp],
        caller_is_owner_or_admin: bool,
    ) -> Result<(), String> {
        let trimmed = caller.trim();
        let caller_ctrl = if self.enabled
            && !is_human_principal(trimmed)
            && !is_store_principal(trimmed)
        {
            effective_controller_backend(store, trimmed)?
        } else {
            None
        };
        let is_priv = caller_is_owner_or_admin
            || (self.enabled
                && self.require_author_or_reviewer_resolve
                && is_human_principal(trimmed)
                && store
                    .node_get(trimmed)?
                    .filter(|n| !n.deleted)
                    .is_some_and(|n| node_has_active_owner_or_admin_tag(&n, false)));
        let ctx = DiffCallerCtx {
            caller: trimmed,
            caller_ctrl: caller_ctrl.as_deref(),
            require_author_or_reviewer_resolve: self.require_author_or_reviewer_resolve,
            caller_is_owner_or_admin: is_priv,
            untrusted: false,
            strict_all_edges: true,
        };
        self.validate_ops_inner(ctx, ops, |id| store.node_get(id)).map(|_| ())
    }

    /// Pure fail-closed validation of `ops` by `caller` against an arbitrary node-lookup closure.
    pub fn validate_ops_with<F>(
        &self,
        caller: &str,
        ops: &[CommitOp],
        load_node: F,
    ) -> Result<(), String>
    where
        F: FnMut(&str) -> Result<Option<Node>, String>,
    {
        let trimmed = caller.trim();
        let caller_ctrl = owned_agent_namespace_owner(trimmed);
        let ctx = DiffCallerCtx {
            caller: trimmed,
            caller_ctrl: caller_ctrl.as_deref(),
            require_author_or_reviewer_resolve: self.require_author_or_reviewer_resolve,
            caller_is_owner_or_admin: false,
            untrusted: false,
            strict_all_edges: true,
        };
        self.validate_ops_inner(ctx, ops, load_node).map(|_| ())
    }

    fn validate_ops_inner<F>(
        &self,
        caller_ctx: DiffCallerCtx<'_>,
        ops: &[CommitOp],
        load_node: F,
    ) -> Result<BTreeMap<String, ProjectedNode>, String>
    where
        F: FnMut(&str) -> Result<Option<Node>, String>,
    {
        if !self.enabled {
            return Ok(BTreeMap::new());
        }
        let schema_reg = cached_diff_schema_registry();
        let projected = project_diff_ops(schema_reg, caller_ctx.strict_all_edges, ops, load_node)?;
        validate_projected_diff_nodes(schema_reg, caller_ctx, &projected)?;
        Ok(projected)
    }

    async fn validate_commit_async(
        &self,
        ctx: &CommitValidateContext,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        if !self.enabled {
            return Ok(());
        }
        let mut needed_ids = BTreeSet::new();
        let mut has_node_or_edge_op = false;
        for op in ops {
            match op {
                CommitOp::PutNode { id, .. } => {
                    has_node_or_edge_op = true;
                    if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        if !has_create_if_absent_node_pre(preconditions, nid) {
                            needed_ids.insert(nid.to_string());
                        }
                    }
                }
                CommitOp::PatchNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. }
                | CommitOp::DeleteNode { id, .. } => {
                    has_node_or_edge_op = true;
                    let nid = id.trim();
                    if !nid.is_empty() && !has_create_if_absent_node_pre(preconditions, nid) {
                        needed_ids.insert(nid.to_string());
                    }
                }
                CommitOp::PutEdge { kind, .. }
                    if kind.as_deref().is_some_and(|k| DIFF_EDGE_KINDS.contains(&k.trim())) =>
                {
                    has_node_or_edge_op = true;
                }
                _ => {}
            }
        }
        if !has_node_or_edge_op {
            return Ok(());
        }
        let mut loaded: BTreeMap<String, Option<Node>> = BTreeMap::new();
        if !needed_ids.is_empty() {
            if state.is_none() {
                return Err(CommitError::Backend(
                    "diff_policy: missing state reader for commit validation".into(),
                ));
            }
            for nid in needed_ids {
                let node: Option<Node> = state_get_typed(state, &format!("node:{nid}"))
                    .await
                    .map_err(CommitError::Backend)?;
                loaded.insert(nid, node.filter(|n| !n.deleted));
            }
        }

        let schema_reg = cached_diff_schema_registry();
        let projected = project_diff_ops(schema_reg, false, ops, |id| {
            Ok(loaded.get(id).cloned().flatten())
        })
        .map_err(classify_policy_error)?;

        let caller = ctx.caller.principal.trim();
        let untrusted = ctx.auth.provenance == Some(CommitProvenance::UntrustedData)
            || ctx.meta.provenance == Some(CommitProvenance::UntrustedData);
        let is_request = ctx.auth.provenance == Some(CommitProvenance::Request)
            || ctx.meta.provenance == Some(CommitProvenance::Request);
        let is_human = is_human_principal(caller);
        let is_store = is_store_principal(caller);
        let touches_comment = projected.values().any(|n| {
            !n.deleted && (has_tag(&n.tags, TAG_DIFF_COMMENT) || has_tag(&n.prev_tags, TAG_DIFF_COMMENT))
        });

        let caller_ctrl = if touches_comment && !is_human && !is_store {
            effective_controller_state(state, caller, ops)
                .await
                .map_err(CommitError::Backend)?
        } else {
            None
        };

        let mut is_priv = is_human
            && !untrusted
            && ctx.auth.privilege >= CommitPrivilege::Admin;
        if !is_priv
            && touches_comment
            && self.require_author_or_reviewer_resolve
            && is_human
            && !untrusted
            && ctx.meta.caller_privilege.is_none_or(|p| p >= CommitPrivilege::Admin)
        {
            if let Some(sf) = state.as_ref() {
                let roster_populated = match sf("table:store_members?limit=1".to_string())
                    .await
                    .map_err(CommitError::Backend)?
                {
                    None | Some(Value::Null) => false,
                    Some(Value::Array(rows)) => !rows.is_empty(),
                    Some(_) => {
                        return Err(CommitError::Backend(
                            "diff_policy: invalid store_members state payload".into(),
                        ));
                    }
                };
                if !roster_populated {
                    let actor_node: Option<Node> =
                        state_get_typed(state, &format!("node:{caller}"))
                            .await
                            .map_err(CommitError::Backend)?;
                    is_priv = actor_node
                        .filter(|n| !n.deleted)
                        .is_some_and(|n| node_has_active_owner_or_admin_tag(&n, is_request));
                }
            }
        }

        let caller_ctx = DiffCallerCtx {
            caller,
            caller_ctrl: caller_ctrl.as_deref(),
            require_author_or_reviewer_resolve: self.require_author_or_reviewer_resolve,
            caller_is_owner_or_admin: is_priv,
            untrusted,
            strict_all_edges: false,
        };
        validate_projected_diff_nodes(schema_reg, caller_ctx, &projected)
            .map_err(classify_policy_error)?;

        if (!is_human || untrusted) && !is_store {
            check_privileged_diff_tag_removals(caller, untrusted, &projected, state).await?;
        }
        Ok(())
    }
}

impl CommitValidator for DiffPolicy {
    fn name(&self) -> &str {
        DIFF_POLICY_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.validate_commit_async(ctx, preconditions, ops, state))
    }
}

fn project_diff_ops<F>(
    schema_reg: &GraphSchemaRegistry,
    strict_all_edges: bool,
    ops: &[CommitOp],
    mut load_node: F,
) -> Result<BTreeMap<String, ProjectedNode>, String>
where
    F: FnMut(&str) -> Result<Option<Node>, String>,
{
    let mut projected: BTreeMap<String, ProjectedNode> = BTreeMap::new();
    let mut synthetic_seq = 0usize;

    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, body, .. } => {
                let norm_tags = canonicalize_tags(tags)?;
                let clean_id = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let key = match clean_id {
                    Some(raw) => raw.to_string(),
                    None => {
                        if !touches_diff_domain(&norm_tags) {
                            continue;
                        }
                        synthetic_seq += 1;
                        format!("__new_diff_node_{synthetic_seq}")
                    }
                };
                let entry = if clean_id.is_some() {
                    load_projected(&mut projected, &key, &mut load_node)?
                } else {
                    projected
                        .entry(key.clone())
                        .or_insert_with(|| ProjectedNode::absent(&key))
                };
                let live_before = !entry.deleted && (entry.existed || entry.body_touched);
                if norm_tags.is_empty() && live_before {
                    // Empty PutNode.tags preserves the existing live node's tags.
                } else {
                    if entry.existed {
                        for prev_tag in &entry.prev_tags {
                            if is_diff_or_change_tag(prev_tag)
                                && (entry.deleted || !norm_tags.contains(prev_tag))
                            {
                                entry.ever_removed_diff_tags.insert(prev_tag.clone());
                            }
                        }
                    }
                    entry.tags = norm_tags;
                }
                entry.deleted = false;
                entry.body = body.clone();
                entry.body_touched = true;
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let key = id.trim().to_string();
                let entry = load_projected(&mut projected, &key, &mut load_node)?;
                let mut next_body = if entry.deleted || (!entry.existed && entry.body.is_null()) {
                    if entry.deleted {
                        if entry.existed {
                            for prev_tag in &entry.prev_tags {
                                if is_diff_or_change_tag(prev_tag) {
                                    entry.ever_removed_diff_tags.insert(prev_tag.clone());
                                }
                            }
                        }
                        entry.tags.clear();
                    }
                    json!({})
                } else {
                    entry.body.clone()
                };
                apply_json_merge_patch(&mut next_body, patch)?;
                entry.deleted = false;
                entry.body = next_body;
                entry.body_touched = true;
            }
            CommitOp::AddTags { id, tags, .. } => {
                let key = id.trim().to_string();
                let add = canonicalize_tags(tags)?;
                let entry = load_projected(&mut projected, &key, &mut load_node)?;
                for t in add {
                    if !entry.tags.contains(&t) {
                        entry.tags.push(t);
                    }
                }
                entry.tags.sort();
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let key = id.trim().to_string();
                let rem = canonicalize_tags(tags)?;
                let entry = load_projected(&mut projected, &key, &mut load_node)?;
                if entry.existed {
                    for t in &rem {
                        if is_diff_or_change_tag(t) && entry.prev_tags.contains(t) {
                            entry.ever_removed_diff_tags.insert(t.clone());
                        }
                    }
                }
                entry.tags.retain(|t| !rem.contains(t));
            }
            CommitOp::DeleteNode { id, .. } => {
                let key = id.trim().to_string();
                let entry = load_projected(&mut projected, &key, &mut load_node)?;
                entry.deleted = true;
                entry.tags.clear();
                entry.body = json!({});
            }
            CommitOp::PutEdge { kind, .. } => {
                if strict_all_edges {
                    let canonical = validate_diff_edge_kind(kind.as_deref())?;
                    schema_reg
                        .validate_put_edge_schema(kind.as_deref(), canonical)
                        .map_err(|e| format!("diff_policy: {e}"))?;
                } else if let Some(raw) = kind.as_deref() {
                    if DIFF_EDGE_KINDS.contains(&raw.trim()) {
                        let canonical = validate_diff_edge_kind(Some(raw))?;
                        schema_reg
                            .validate_put_edge_schema(Some(raw), canonical)
                            .map_err(|e| format!("diff_policy: {e}"))?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(projected)
}

fn validate_projected_diff_nodes(
    schema_reg: &GraphSchemaRegistry,
    caller_ctx: DiffCallerCtx<'_>,
    projected: &BTreeMap<String, ProjectedNode>,
) -> Result<(), String> {
    let caller = caller_ctx.caller;
    let is_trusted_human = is_human_principal(caller) && !caller_ctx.untrusted;
    let is_store = is_store_principal(caller);
    for node in projected.values() {
        let was_diff = touches_diff_domain(&node.prev_tags);
        let is_diff = !node.deleted && touches_diff_domain(&node.tags);
        if !was_diff && !is_diff {
            continue;
        }

        if !node.deleted {
            let prev = node.existed.then_some(node.prev_tags.as_slice());
            schema_reg
                .validate_node(Some(node.id.as_str()), prev, &node.tags, &node.body)
                .map_err(|e| format!("diff_policy: {e}"))?;
        }

        if is_diff {
            check_hygiene(node)?;
        }

        if !node.deleted && node.existed && was_diff && !is_trusted_human && !is_store {
            let prev_changes: BTreeSet<&str> = node
                .prev_tags
                .iter()
                .map(String::as_str)
                .filter(|t| t.starts_with(TAG_PREFIX_CHANGE))
                .collect();
            let next_changes: BTreeSet<&str> = node
                .tags
                .iter()
                .map(String::as_str)
                .filter(|t| t.starts_with(TAG_PREFIX_CHANGE))
                .collect();
            if !prev_changes.is_empty() && prev_changes != next_changes {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}diff_policy: caller '{caller}' cannot alter change:* binding on diff node '{}'",
                    node.id
                ));
            }
        }

        if !node.deleted && has_tag(&node.tags, TAG_DIFF_COMMENT) {
            validate_comment_projection(caller_ctx, node)?;
        }
    }
    Ok(())
}

async fn check_privileged_diff_tag_removals(
    caller: &str,
    untrusted: bool,
    projected: &BTreeMap<String, ProjectedNode>,
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    for node in projected.values() {
        if node.deleted || !node.existed || node.ever_removed_diff_tags.is_empty() {
            continue;
        }
        if state.is_none() {
            return Err(CommitError::Backend(
                "diff_policy: missing state reader for tag provenance check".into(),
            ));
        }
        let entries: Vec<NodeTagEntry> =
            state_get_typed(state, &format!("tag_entries:{}", node.id))
                .await
                .map_err(CommitError::Backend)?
                .unwrap_or_default();
        let is_review = has_tag(&node.prev_tags, TAG_DIFF_REVIEW)
            && has_tag(&node.tags, TAG_DIFF_REVIEW);
        let has_single_valid_role = is_review
            && node.tags.iter().filter(|t| t.starts_with(TAG_PREFIX_ROLE)).count() == 1
            && node
                .tags
                .iter()
                .filter(|t| t.starts_with(TAG_PREFIX_ROLE))
                .all(|t| is_valid_review_role_tag(t));
        for tag in &node.ever_removed_diff_tags {
            let privileged_src = entries.iter().find(|e| {
                &e.tag == tag
                    && (is_human_principal(&e.source) || is_store_principal(&e.source))
            });
            let Some(entry) = privileged_src else {
                continue;
            };
            // Allow review-sync callers to rotate a diff_review's viewer-relation tag to
            // another single canonical diff:role:* value; all other human/store-sourced
            // diff:* and change:* tags stay protected against raw removal or laundering.
            if !untrusted
                && tag.starts_with(TAG_PREFIX_ROLE)
                && has_single_valid_role
                && !node.tags.contains(tag)
            {
                continue;
            }
            return Err(CommitError::PermissionDenied(format!(
                "{PERMISSION_DENIED_PREFIX}diff_policy: caller '{caller}' cannot remove privileged tag '{tag}' placed by '{}' on '{}'",
                entry.source, node.id
            )));
        }
    }
    Ok(())
}

/// Validates `ops` with [`DiffPolicy::default`] (enforcing [`DiffGraphSchemas`], non-empty typed
/// edge kinds, immutable `body.anchor`, `local_only` publish exclusion, and non-human self-resolve
/// veto) and then commits atomically to `store` without any extra `store.commit.before` hook.
pub fn commit_diff_checked(
    store: &dyn StoreBackend,
    caller: &Caller,
    preconditions: &[Precondition],
    ops: &[CommitOp],
) -> Result<CommitResult, CommitError> {
    commit_diff_checked_via(store, caller, caller, preconditions, ops)
}

/// [`commit_diff_checked`] for a Store session bound to `committer`: policy is evaluated for
/// `caller`, then the ops are stamped and committed as `committer`.
pub(crate) fn commit_diff_checked_via(
    store: &dyn StoreBackend,
    caller: &Caller,
    committer: &Caller,
    preconditions: &[Precondition],
    ops: &[CommitOp],
) -> Result<CommitResult, CommitError> {
    DiffPolicy::default()
        .validate_ops_on_store(store, &caller.principal, ops)
        .map_err(classify_policy_error)?;
    if committer.principal == caller.principal {
        return store.commit_as(caller, preconditions, ops);
    }
    let mut ops = ops.to_vec();
    for op in &mut ops {
        let who = match op {
            CommitOp::PutNode { owner, .. } => owner,
            CommitOp::PatchNode { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => actor,
        };
        if *who == caller.principal {
            who.clone_from(&committer.principal);
        }
    }
    store.commit_as(committer, preconditions, &ops)
}

fn classify_policy_error(reason: String) -> CommitError {
    if reason.starts_with("permission denied:") {
        CommitError::PermissionDenied(reason)
    } else {
        CommitError::Validation(reason)
    }
}

#[derive(Debug, Clone)]
struct ProjectedNode {
    id: String,
    existed: bool,
    deleted: bool,
    prev_owner: String,
    prev_tags: Vec<String>,
    tags: Vec<String>,
    prev_body: Value,
    body: Value,
    body_touched: bool,
    ever_removed_diff_tags: BTreeSet<String>,
}

impl ProjectedNode {
    fn absent(id: &str) -> Self {
        Self {
            id: id.to_string(),
            existed: false,
            deleted: false,
            prev_owner: String::new(),
            prev_tags: Vec::new(),
            tags: Vec::new(),
            prev_body: Value::Null,
            body: Value::Null,
            body_touched: false,
            ever_removed_diff_tags: BTreeSet::new(),
        }
    }
}

fn load_projected<'a, F>(
    map: &'a mut BTreeMap<String, ProjectedNode>,
    id: &str,
    load_node: &mut F,
) -> Result<&'a mut ProjectedNode, String>
where
    F: FnMut(&str) -> Result<Option<Node>, String>,
{
    if !map.contains_key(id) {
        let existing = load_node(id)?;
        let entry = match existing {
            Some(n) if !n.deleted => {
                let tags = canonicalize_tags(&n.tags)?;
                ProjectedNode {
                    id: id.to_string(),
                    existed: true,
                    deleted: false,
                    prev_owner: n.owner,
                    prev_tags: tags.clone(),
                    tags,
                    prev_body: n.body.clone(),
                    body: n.body,
                    body_touched: false,
                    ever_removed_diff_tags: BTreeSet::new(),
                }
            }
            _ => ProjectedNode::absent(id),
        };
        map.insert(id.to_string(), entry);
    }
    Ok(map.get_mut(id).expect("projected node just inserted"))
}

fn canonicalize_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(tags.len());
    for raw in tags {
        out.push(normalize_tag(raw)?);
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn has_tag(tags: &[String], needle: &str) -> bool {
    tags.iter().any(|t| t == needle)
}

fn touches_diff_domain(tags: &[String]) -> bool {
    DIFF_NODE_KINDS.iter().any(|k| has_tag(tags, k))
}

fn check_hygiene(node: &ProjectedNode) -> Result<(), String> {
    for tag in &node.tags {
        if FORBIDDEN_CHAT_AND_LEGACY_TAGS.contains(&tag.as_str()) || tag.starts_with("cl:") {
            return Err(format!(
                "diff_policy: forbidden tag '{tag}' on diff node '{}'",
                node.id
            ));
        }
    }
    if let Some(obj) = node.body.as_object() {
        for forbidden in FORBIDDEN_BODY_KEYS {
            if obj.contains_key(*forbidden) {
                return Err(format!(
                    "diff_policy: forbidden body field '{forbidden}' on diff node '{}'",
                    node.id
                ));
            }
        }
    } else {
        return Err(format!("diff_policy: diff node '{}' body must be a JSON object", node.id));
    }
    Ok(())
}

fn single_prefixed_tag<'a>(
    node_id: &str,
    tags: &'a [String],
    prefix: &str,
) -> Result<&'a str, String> {
    let mut found: Option<&'a str> = None;
    for t in tags {
        if let Some(rest) = t.strip_prefix(prefix) {
            if found.is_some() {
                return Err(format!(
                    "diff_policy: diff_comment '{node_id}' must carry at most one '{prefix}*' tag"
                ));
            }
            found = Some(rest);
        }
    }
    found.ok_or_else(|| {
        format!("diff_policy: diff_comment '{node_id}' missing required '{prefix}*' tag")
    })
}

fn opt_prefixed_tag<'a>(tags: &'a [String], prefix: &str) -> Option<&'a str> {
    tags.iter().find_map(|t| t.strip_prefix(prefix))
}

fn human_author_principal(body: &Value, fallback_owner: &str) -> Option<String> {
    if let Some(p) = body.pointer("/author/principal").and_then(Value::as_str).map(str::trim) {
        if is_human_principal(p) {
            return Some(p.to_ascii_lowercase());
        }
    }
    if let Some(id) = body.pointer("/author/id").and_then(Value::as_str).map(str::trim) {
        if let Ok(canon) = canonical_human_principal(id) {
            return Some(canon.to_ascii_lowercase());
        }
    }
    let owner = fallback_owner.trim();
    is_human_principal(owner).then(|| owner.to_ascii_lowercase())
}

fn validate_comment_projection(ctx: DiffCallerCtx<'_>, node: &ProjectedNode) -> Result<(), String> {
    let caller = ctx.caller;
    let change_suffix = single_prefixed_tag(&node.id, &node.tags, TAG_PREFIX_CHANGE)?;
    if change_suffix.is_empty() {
        return Err(format!("diff_policy: empty change tag on '{}'", node.id));
    }
    let kind_raw = single_prefixed_tag(&node.id, &node.tags, TAG_PREFIX_KIND)?;
    let kind = CommentKind::from_tag_suffix(kind_raw).ok_or_else(|| {
        format!("diff_policy: invalid diff:kind '{kind_raw}' on '{}'", node.id)
    })?;
    let author_tag = single_prefixed_tag(&node.id, &node.tags, TAG_PREFIX_AUTHOR)?;
    if !matches!(author_tag, "human" | "agent" | "analyzer" | "ci") {
        return Err(format!("diff_policy: invalid diff:author '{author_tag}' on '{}'", node.id));
    }
    let pub_raw = single_prefixed_tag(&node.id, &node.tags, TAG_PREFIX_PUBLISH)?;
    let pub_state = PublishState::from_tag_suffix(pub_raw).ok_or_else(|| {
        format!("diff_policy: invalid diff:publish '{pub_raw}' on '{}'", node.id)
    })?;
    let status_raw = single_prefixed_tag(&node.id, &node.tags, TAG_PREFIX_STATUS)?;
    let status = CommentStatus::from_tag_suffix(status_raw).ok_or_else(|| {
        format!("diff_policy: invalid diff_comment status '{status_raw}' on '{}'", node.id)
    })?;

    // Required schema fields on `diff_comment.body`.
    let anchor_val = node.body.get("anchor").ok_or_else(|| {
        format!("diff_policy: diff_comment '{}' missing required body.anchor", node.id)
    })?;
    if !node.existed {
        let parsed_anchor: CommentAnchor = serde_json::from_value(anchor_val.clone())
            .map_err(|e| format!("diff_policy: invalid body.anchor on '{}': {e}", node.id))?;
        validate_and_normalize_anchor(parsed_anchor)
            .map_err(|e| format!("diff_policy: invalid body.anchor on '{}': {e}", node.id))?;
    }
    let text = node.body.get("body").and_then(Value::as_str).ok_or_else(|| {
        format!("diff_policy: diff_comment '{}' missing required string body.body", node.id)
    })?;
    if text.trim().is_empty() {
        return Err(format!("diff_policy: diff_comment '{}' body.body must not be empty", node.id));
    }
    let author_val = node.body.get("author").ok_or_else(|| {
        format!("diff_policy: diff_comment '{}' missing required body.author", node.id)
    })?;
    let author: CommentAuthor = serde_json::from_value(author_val.clone())
        .map_err(|e| format!("diff_policy: invalid body.author on '{}': {e}", node.id))?;
    if author.kind.as_str() != author_tag {
        return Err(format!(
            "diff_policy: diff:author:{author_tag} mismatches body.author.kind '{}' on '{}'",
            author.kind.as_str(),
            node.id
        ));
    }
    if let Some(body_pub) = node.body.get("publish_state").and_then(Value::as_str) {
        if body_pub != pub_state.as_str() {
            return Err(format!(
                "diff_policy: body.publish_state '{body_pub}' mismatches diff:publish:{} on '{}'",
                pub_state.as_str(),
                node.id
            ));
        }
    }
    if let Some(body_status) = node.body.get("status").and_then(Value::as_str) {
        if body_status != status.as_str() {
            return Err(format!(
                "diff_policy: body.status '{body_status}' mismatches status:{} on '{}'",
                status.as_str(),
                node.id
            ));
        }
    }

    let is_human = is_human_principal(caller) && !ctx.untrusted;
    let is_store = is_store_principal(caller);

    if node.existed {
        // 1. Immutable `body.anchor`: no update may alter or remove `body.anchor`.
        let prev_anchor = node.prev_body.get("anchor");
        if node.body_touched && prev_anchor != Some(anchor_val) {
            return Err(format!(
                "permission denied: diff_policy: body.anchor on diff_comment '{}' is immutable",
                node.id
            ));
        }

        // 2. Structural `local_only` publish block: a `local_only` comment can never move to
        //    `published` or `remote_draft`.
        let prev_pub = opt_prefixed_tag(&node.prev_tags, TAG_PREFIX_PUBLISH)
            .and_then(PublishState::from_tag_suffix)
            .or_else(|| {
                node.prev_body
                    .get("publish_state")
                    .and_then(Value::as_str)
                    .and_then(PublishState::from_tag_suffix)
            });
        if prev_pub == Some(PublishState::LocalOnly)
            && matches!(
                pub_state,
                PublishState::Published | PublishState::RemoteDraft | PublishState::PublishFailed
            )
        {
            return Err(format!(
                "permission denied: diff_policy: local_only diff_comment '{}' cannot transition to '{}'",
                node.id,
                pub_state.as_str()
            ));
        }

        // 3. Preserve human provenance and forbid non-human self-resolution (or `remote_resolved`
        //    spoofing) of human-authored `action` or `question` threads (`specs/diff-mode.md`).
        let prev_author_is_human = opt_prefixed_tag(&node.prev_tags, TAG_PREFIX_AUTHOR)
            == Some("human")
            || node
                .prev_body
                .pointer("/author/kind")
                .and_then(Value::as_str)
                == Some(AuthorKind::Human.as_str());
        let prev_kind = opt_prefixed_tag(&node.prev_tags, TAG_PREFIX_KIND)
            .and_then(CommentKind::from_tag_suffix)
            .unwrap_or(kind);
        let prev_status = opt_prefixed_tag(&node.prev_tags, TAG_PREFIX_STATUS)
            .and_then(CommentStatus::from_tag_suffix);

        if !is_human && !is_store {
            if has_tag(&node.prev_tags, TAG_DIFF_REPLY) != has_tag(&node.tags, TAG_DIFF_REPLY) {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}diff_policy: caller '{caller}' cannot alter '{TAG_DIFF_REPLY}' on '{}'",
                    node.id
                ));
            }
            if let Some(prev_author_tag) = opt_prefixed_tag(&node.prev_tags, TAG_PREFIX_AUTHOR) {
                if !prev_author_is_human && prev_author_tag != author_tag {
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}diff_policy: caller '{caller}' cannot alter diff:author provenance on '{}'",
                        node.id
                    ));
                }
            }
        }
        if prev_author_is_human && !is_human && !is_store {
            if author.kind != AuthorKind::Human {
                return Err(format!(
                    "permission denied: diff_policy: non-human caller '{caller}' cannot alter human author provenance on '{}'",
                    node.id
                ));
            }
            if node.body_touched
                && (node.prev_body.pointer("/author/principal")
                    != node.body.pointer("/author/principal")
                    || node.prev_body.pointer("/author/id") != node.body.pointer("/author/id"))
            {
                return Err(format!(
                    "permission denied: diff_policy: non-human caller '{caller}' cannot alter human author identity on '{}'",
                    node.id
                ));
            }
            if matches!(prev_kind, CommentKind::Action | CommentKind::Question) && kind != prev_kind
            {
                return Err(format!(
                    "permission denied: diff_policy: non-human caller '{caller}' cannot reclassify human '{}' comment '{}'",
                    prev_kind.as_str(),
                    node.id
                ));
            }
        }

        let resolving =
            status == CommentStatus::Resolved && prev_status != Some(CommentStatus::Resolved);
        if prev_author_is_human && resolving {
            let trusted_remote_sync = is_store
                && node.body.pointer("/external/remote_resolved").and_then(Value::as_bool)
                    == Some(true);
            let requires_human_resolve =
                matches!(prev_kind, CommentKind::Action | CommentKind::Question);
            if requires_human_resolve && !is_human && !trusted_remote_sync {
                return Err(format!(
                    "permission denied: diff_policy: non-human caller '{caller}' cannot resolve human-authored '{}' comment '{}'",
                    prev_kind.as_str(),
                    node.id
                ));
            }
            let prev_author = human_author_principal(&node.prev_body, &node.prev_owner);
            if !is_human && !is_store {
                if let Some(ctrl) = ctx.caller_ctrl {
                    if prev_author.as_deref() != Some(ctrl) {
                        return Err(format!(
                            "permission denied: diff_policy: user-owned agent '{caller}' (controller '{ctrl}') cannot resolve diff_comment '{}' authored by '{}'",
                            node.id,
                            prev_author.as_deref().unwrap_or("another human")
                        ));
                    }
                }
            }
            if ctx.require_author_or_reviewer_resolve && !trusted_remote_sync {
                let is_author = is_human
                    && prev_author
                        .as_deref()
                        .is_some_and(|a| a.eq_ignore_ascii_case(caller));
                let is_priv = is_human && ctx.caller_is_owner_or_admin;
                if !is_author && !is_priv {
                    return Err(format!(
                        "permission denied: diff_policy: caller '{caller}' cannot resolve diff_comment '{}' (requires comment author or Store Owner/Admin)",
                        node.id
                    ));
                }
            }
        }
    } else if !is_human && !is_store {
        // On creation, forbid a non-human caller from pre-resolving a human-authored
        // action/question comment (or another human's comment via a user-owned agent).
        if author.kind == AuthorKind::Human && status == CommentStatus::Resolved {
            if matches!(kind, CommentKind::Action | CommentKind::Question) {
                return Err(format!(
                    "permission denied: diff_policy: non-human caller '{caller}' cannot create pre-resolved human '{}' comment '{}'",
                    kind.as_str(),
                    node.id
                ));
            }
            if let Some(ctrl) = ctx.caller_ctrl {
                let created_author = human_author_principal(&node.body, "");
                if created_author.as_deref() != Some(ctrl) {
                    return Err(format!(
                        "permission denied: diff_policy: user-owned agent '{caller}' (controller '{ctrl}') cannot create pre-resolved diff_comment '{}' authored by '{}'",
                        node.id,
                        created_author.as_deref().unwrap_or("another human")
                    ));
                }
            }
        }
    }

    Ok(())
}
