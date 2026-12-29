//! Axiom-2 [`ViewsSchemaProvider`] ([`GraphSchemaProvider`] registered on `ProtectedWrites` /
//! [`GraphSchemaRegistry`] with zero new `store.commit.before` hooks) and fail-closed
//! [`ViewsPolicy`] anti-self-escalation & commit validation (`specs/views.md` §§3.1, 5.3, 7.1).

use crate::model::{
    parse_widget_state_node_id, DeletionJournalPhase, ViewAnnotationBody, ViewClassBody,
    ViewClassLifecycle, ViewDeletionJournalBody, ViewInstanceBody, ViewRecordBody,
    ViewRevisionBody, ViewRollupBody, ViewSavedFilterBody, WidgetStateBody, EDGE_KIND_ANNOTATES,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_FOLLOWS_SELECTION, EDGE_KIND_INSTANCE_OF,
    EDGE_KIND_OWNED_BY_CLASS, EDGE_KIND_OWNS_TRIGGER, EDGE_KIND_PLACED_IN, EDGE_KIND_REVISION_OF,
    MAX_WIDGET_STATE_BYTES, NODE_ID_PREFIX_WIDGET_STATE, NODE_KIND_CRON_TRIGGER,
    NODE_KIND_VIEW_ANNOTATION, NODE_KIND_VIEW_CLASS, NODE_KIND_VIEW_DELETION_JOURNAL,
    NODE_KIND_VIEW_INSTANCE, NODE_KIND_VIEW_RECORD, NODE_KIND_VIEW_REVISION,
    NODE_KIND_VIEW_ROLLUP, NODE_KIND_VIEW_SAVED_FILTER, NODE_KIND_WIDGET_STATE, TAG_PREFIX_VIEW,
    TAG_PREFIX_VIEW_CLASS, TAG_PREFIX_VIEW_COLLECTION, TAG_PREFIX_VIEW_INSTANCE,
    TAG_PREFIX_VIEW_ORPHANED, TAG_PREFIX_VIEW_SLUG, TAG_PREFIX_VIEW_SURFACE,
    TAG_PREFIX_VIEW_TARGET, TAG_PREFIX_VIEW_WORKBENCH, WIDGET_STATE_SCHEMA_VERSION,
};
use crate::validate::{is_mutating_capability, PROTECTED_DOMAIN_KINDS};
use impromptu_core::state::{
    apply_json_merge_patch, has_create_if_absent_node_pre, is_human_principal, is_store_principal,
    normalize_tag, register_known_node_kinds, register_typed_node_into,
    validate_non_empty_edge_kind, Caller, CommitError, CommitOp, CommitProvenance, CommitResult,
    CommitValidateContext, CommitValidator, EdgeKind, EdgeSchema, FieldType, GraphSchemaProvider,
    GraphSchemaRegistry, GraphSchemaSink, Node, NodeKind, NodeSchema, PipelineFut, Precondition,
    ProtectedWritesRules, StoreBackend, StoreBackendExt, TypedNode, PERMISSION_DENIED_PREFIX,
};
use impromptu_core::{state_get_typed, StateFn};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

/// Stable [`CommitValidator`] registration name for [`ViewsPolicy`].
pub const VIEWS_POLICY_VALIDATOR_NAME: &str = "views.policy";

/// All Store [`NodeKind`] tags owned by `packages/views` (`specs/views.md` §5.3).
pub const VIEWS_NODE_KINDS: &[&str] = &[
    NODE_KIND_VIEW_CLASS,
    NODE_KIND_VIEW_REVISION,
    NODE_KIND_VIEW_INSTANCE,
    NODE_KIND_VIEW_RECORD,
    NODE_KIND_VIEW_ANNOTATION,
    NODE_KIND_VIEW_SAVED_FILTER,
    NODE_KIND_VIEW_ROLLUP,
    NODE_KIND_VIEW_DELETION_JOURNAL,
    NODE_KIND_WIDGET_STATE,
];

/// Store [`NodeKind`]s representing view-owned data artifacts governed by `DataDeletionPolicy`.
pub const VIEWS_OWNED_DATA_NODE_KINDS: &[&str] = &[
    NODE_KIND_VIEW_RECORD,
    NODE_KIND_VIEW_ANNOTATION,
    NODE_KIND_VIEW_SAVED_FILTER,
    NODE_KIND_VIEW_ROLLUP,
];

/// Canonical non-empty typed [`EdgeKind`]s registered by `packages/views` (`specs/views.md` §5.3).
pub const VIEWS_EDGE_KINDS: &[&str] = &[
    EDGE_KIND_INSTANCE_OF,
    EDGE_KIND_REVISION_OF,
    EDGE_KIND_OWNED_BY_CLASS,
    EDGE_KIND_PLACED_IN,
    EDGE_KIND_FOLLOWS_SELECTION,
    EDGE_KIND_OWNS_TRIGGER,
    EDGE_KIND_ANNOTATES,
    EDGE_KIND_DERIVED_FROM,
];

const VIEW_CLASS_STATUS_TAGS: &[&str] = &[
    "status:active",
    "status:deprecated",
    "status:trashed",
    "status:deleted",
];

const VIEW_INSTANCE_STATUS_TAGS: &[&str] = &[
    "status:constructing",
    "status:active",
    "status:soft_closed",
    "status:closed",
];

const VIEW_OWNED_STATUS_TAGS: &[&str] = &["status:active", "status:trashed"];

const VIEW_JOURNAL_STATUS_TAGS: &[&str] = &[
    "status:journal_written",
    "status:store_applied",
    "status:fs_applied",
    "status:completed",
];

const FORBIDDEN_CHAT_TAGS: &[&str] = &["message", "post"];

fn node_kind(raw: &'static str) -> NodeKind {
    NodeKind::new(raw).expect("valid static views NodeKind")
}

fn edge_kind(raw: &'static str) -> EdgeKind {
    EdgeKind::new(raw).expect("valid static views EdgeKind")
}

/// Declarative O(1) [`NodeSchema`] for `view_class` nodes (`specs/views.md` §5.1).
pub fn view_class_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_VIEW_CLASS))
        .with_required_fields([
            "id",
            "slug",
            "title",
            "description",
            "icon",
            "origin",
            "paradigm",
            "class_version",
            "lkg_version",
            "spec",
            "spec_sha256",
            "params_schema",
            "capabilities",
            "granted_manifest",
            "data_ownership",
            "supported_surfaces",
            "default_size_slot",
            "ring",
            "trust",
            "tainted",
            "lifecycle",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("slug", FieldType::NonEmptyString)
        .with_field_type("title", FieldType::NonEmptyString)
        .with_field_type("description", FieldType::NonEmptyString)
        .with_field_type("icon", FieldType::NonEmptyString)
        .with_field_type("origin", FieldType::NonEmptyString)
        .with_field_type("plugin", FieldType::NonEmptyString)
        .with_field_type("paradigm", FieldType::NonEmptyString)
        .with_field_type("class_version", FieldType::Integer)
        .with_field_type("lkg_version", FieldType::Integer)
        .with_field_type("prev_version", FieldType::Integer)
        .with_field_type("staged_version", FieldType::Integer)
        .with_field_type("spec", FieldType::Object)
        .with_field_type("spec_sha256", FieldType::NonEmptyString)
        .with_field_type("disk_mirror_path", FieldType::NonEmptyString)
        .with_field_type("params_schema", FieldType::Object)
        .with_field_type("param_migrations", FieldType::Array)
        .with_field_type("capabilities", FieldType::Object)
        .with_field_type("granted_manifest", FieldType::Object)
        .with_field_type("data_ownership", FieldType::Object)
        .with_field_type("federated_store_badge", FieldType::Boolean)
        .with_field_type("page", FieldType::Object)
        .with_field_type("supported_surfaces", FieldType::Array)
        .with_field_type("default_size_slot", FieldType::NonEmptyString)
        .with_field_type("ring", FieldType::NonEmptyString)
        .with_field_type("trust", FieldType::NonEmptyString)
        .with_field_type("tainted", FieldType::Boolean)
        .with_field_type("lifecycle", FieldType::NonEmptyString)
        .with_field_type("trash_expires_ms", FieldType::Integer)
        .with_field_type("deletion_journal_id", FieldType::NonEmptyString)
        .with_field_type("promoted_from", FieldType::NonEmptyString)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags(VIEW_CLASS_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
        .with_json_schema(json!({
            "type": "object",
            "properties": {
                "origin": { "type": "string", "enum": ["builtin", "plugin", "user", "workspace_repo"] },
                "paradigm": { "type": "string", "enum": ["imp.view@1", "imp.doc@1", "imp.frame@1", "imp.markdown@1", "imp.module@1"] },
                "class_version": { "type": "integer", "minimum": 1 },
                "lkg_version": { "type": "integer", "minimum": 1 },
                "default_size_slot": { "type": "string", "enum": ["sm", "md", "lg"] },
                "ring": { "type": "string", "enum": ["ring1a", "ring1b", "ring2", "ring3a", "ring3b"] },
                "trust": { "type": "string", "enum": ["first-party", "sandboxed"] },
                "lifecycle": { "type": "string", "enum": ["active", "deprecated", "trashed", "deleted"] },
                "spec_sha256": { "type": "string", "minLength": 64, "maxLength": 64 },
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for immutable `view_revision` nodes (`specs/views.md` §5.1).
pub fn view_revision_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_VIEW_REVISION))
        .with_required_fields([
            "id",
            "class_id",
            "slug",
            "version",
            "paradigm",
            "spec",
            "spec_sha256",
            "params_schema",
            "capabilities",
            "data_ownership",
            "staged",
            "created_by",
            "created_at_ms",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("class_id", FieldType::NonEmptyString)
        .with_field_type("slug", FieldType::NonEmptyString)
        .with_field_type("version", FieldType::Integer)
        .with_field_type("paradigm", FieldType::NonEmptyString)
        .with_field_type("spec", FieldType::Object)
        .with_field_type("spec_sha256", FieldType::NonEmptyString)
        .with_field_type("params_schema", FieldType::Object)
        .with_field_type("param_migrations", FieldType::Array)
        .with_field_type("capabilities", FieldType::Object)
        .with_field_type("data_ownership", FieldType::Object)
        .with_field_type("staged", FieldType::Boolean)
        .with_field_type("summary", FieldType::NonEmptyString)
        .with_field_type("created_by", FieldType::NonEmptyString)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_deny_unknown_fields(true)
}

/// Declarative O(1) [`NodeSchema`] for `view_instance` nodes (`specs/views.md` §5.2).
pub fn view_instance_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_VIEW_INSTANCE))
        .with_required_fields([
            "id",
            "class_id",
            "upgrade_policy",
            "surface",
            "placement",
            "param_values",
            "filter_state",
            "lifecycle",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("class_id", FieldType::NonEmptyString)
        .with_field_type("block_id", FieldType::NonEmptyString)
        .with_field_type("title_override", FieldType::NonEmptyString)
        .with_field_type("upgrade_policy", FieldType::NonEmptyString)
        .with_field_type("pinned_class_version", FieldType::Integer)
        .with_field_type("migration_notice", FieldType::NonEmptyString)
        .with_field_type("surface", FieldType::NonEmptyString)
        .with_field_type("placement", FieldType::Object)
        .with_field_type("param_values", FieldType::Object)
        .with_field_type("filter_state", FieldType::Object)
        .with_field_type("link_bindings", FieldType::Array)
        .with_field_type("selection", FieldType::Object)
        .with_field_type("detached_snapshot", FieldType::Object)
        .with_field_type("lifecycle", FieldType::NonEmptyString)
        .with_field_type("soft_close_expires_ms", FieldType::Integer)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags(VIEW_INSTANCE_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
        .with_json_schema(json!({
            "type": "object",
            "properties": {
                "upgrade_policy": { "type": "string", "enum": ["follow_latest", "pin_version"] },
                "surface": { "type": "string", "enum": ["inline", "split", "pane", "grid", "page", "glance"] },
                "lifecycle": { "type": "string", "enum": ["constructing", "active", "soft_closed", "closed"] },
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for user-owned `view_record` nodes (`OD-5(A)`, `<= 5,000` rows).
pub fn view_record_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_VIEW_RECORD))
        .with_required_fields([
            "id",
            "class_id",
            "collection",
            "schema_version",
            "data",
            "lifecycle",
            "created_at_ms",
            "updated_at_ms",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("class_id", FieldType::NonEmptyString)
        .with_field_type("collection", FieldType::NonEmptyString)
        .with_field_type("schema_version", FieldType::Integer)
        .with_field_type("data", FieldType::Object)
        .with_field_type("lifecycle", FieldType::NonEmptyString)
        .with_field_type("trash_expires_ms", FieldType::Integer)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags(VIEW_OWNED_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
        .with_json_schema(json!({
            "type": "object",
            "properties": {
                "schema_version": { "type": "integer", "minimum": 1 },
                "lifecycle": { "type": "string", "enum": ["active", "trashed"] },
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for view-owned `view_annotation` overlay nodes.
pub fn view_annotation_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_VIEW_ANNOTATION))
        .with_required_fields([
            "id",
            "class_id",
            "target_id",
            "lifecycle",
            "created_at_ms",
            "updated_at_ms",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("class_id", FieldType::NonEmptyString)
        .with_field_type("instance_id", FieldType::NonEmptyString)
        .with_field_type("target_id", FieldType::NonEmptyString)
        .with_field_type("note", FieldType::String)
        .with_field_type("starred", FieldType::Boolean)
        .with_field_type("labels", FieldType::Array)
        .with_field_type("lifecycle", FieldType::NonEmptyString)
        .with_field_type("trash_expires_ms", FieldType::Integer)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags(VIEW_OWNED_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
        .with_json_schema(json!({
            "type": "object",
            "properties": {
                "lifecycle": { "type": "string", "enum": ["active", "trashed"] },
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for view-owned `view_saved_filter` overlay nodes.
pub fn view_saved_filter_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_VIEW_SAVED_FILTER))
        .with_required_fields([
            "id",
            "class_id",
            "name",
            "filters",
            "lifecycle",
            "created_at_ms",
            "updated_at_ms",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("class_id", FieldType::NonEmptyString)
        .with_field_type("instance_id", FieldType::NonEmptyString)
        .with_field_type("name", FieldType::NonEmptyString)
        .with_field_type("filters", FieldType::Object)
        .with_field_type("param_values", FieldType::Object)
        .with_field_type("pinned", FieldType::Boolean)
        .with_field_type("lifecycle", FieldType::NonEmptyString)
        .with_field_type("trash_expires_ms", FieldType::Integer)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags(VIEW_OWNED_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
        .with_json_schema(json!({
            "type": "object",
            "properties": {
                "lifecycle": { "type": "string", "enum": ["active", "trashed"] },
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for view-owned `view_rollup` materialized summary nodes.
pub fn view_rollup_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_VIEW_ROLLUP))
        .with_required_fields([
            "id",
            "class_id",
            "name",
            "source_query",
            "rows",
            "source_row_count",
            "as_of_seq",
            "as_of_ms",
            "lifecycle",
            "created_at_ms",
            "updated_at_ms",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("class_id", FieldType::NonEmptyString)
        .with_field_type("instance_id", FieldType::NonEmptyString)
        .with_field_type("name", FieldType::NonEmptyString)
        .with_field_type("source_query", FieldType::Object)
        .with_field_type("grain", FieldType::NonEmptyString)
        .with_field_type("rows", FieldType::Array)
        .with_field_type("source_row_count", FieldType::Integer)
        .with_field_type("as_of_seq", FieldType::Integer)
        .with_field_type("as_of_ms", FieldType::Integer)
        .with_field_type("source_uri", FieldType::NonEmptyString)
        .with_field_type("etag", FieldType::NonEmptyString)
        .with_field_type("lifecycle", FieldType::NonEmptyString)
        .with_field_type("trash_expires_ms", FieldType::Integer)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags(VIEW_OWNED_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
        .with_json_schema(json!({
            "type": "object",
            "properties": {
                "lifecycle": { "type": "string", "enum": ["active", "trashed"] },
            },
            "additionalProperties": true,
        }))
}

/// Declarative O(1) [`NodeSchema`] for crash-recovery `view_deletion_journal` nodes (§6.4.2).
pub fn view_deletion_journal_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_VIEW_DELETION_JOURNAL))
        .with_required_fields([
            "id",
            "class_id",
            "slug",
            "class_version",
            "plan_hash",
            "instance_policy",
            "data_policy",
            "phase",
            "include_other_principals",
            "target_instance_ids",
            "target_owned_node_ids",
            "target_revision_ids",
            "target_trigger_ids",
            "requested_by",
            "created_at_ms",
        ])
        .with_field_type("id", FieldType::NonEmptyString)
        .with_field_type("class_id", FieldType::NonEmptyString)
        .with_field_type("slug", FieldType::NonEmptyString)
        .with_field_type("class_version", FieldType::Integer)
        .with_field_type("plan_hash", FieldType::NonEmptyString)
        .with_field_type("instance_policy", FieldType::NonEmptyString)
        .with_field_type("data_policy", FieldType::NonEmptyString)
        .with_field_type("phase", FieldType::NonEmptyString)
        .with_field_type("include_other_principals", FieldType::Boolean)
        .with_field_type("target_instance_ids", FieldType::Array)
        .with_field_type("target_page_slugs", FieldType::Array)
        .with_field_type("target_owned_node_ids", FieldType::Array)
        .with_field_type("target_revision_ids", FieldType::Array)
        .with_field_type("target_trigger_ids", FieldType::Array)
        .with_field_type("stashed_tag_refs", FieldType::Array)
        .with_field_type("stashed_link_bindings", FieldType::Array)
        .with_field_type("stashed_follow_edges", FieldType::Array)
        .with_field_type("stashed_overlay_ids", FieldType::Array)
        .with_field_type("disk_mirror_path", FieldType::NonEmptyString)
        .with_field_type("owned_markdown_paths", FieldType::Array)
        .with_field_type("trashed_files", FieldType::Array)
        .with_field_type("trash_rel_path", FieldType::NonEmptyString)
        .with_field_type("trash_expires_ms", FieldType::Integer)
        .with_field_type("export_rel_path", FieldType::NonEmptyString)
        .with_field_type("requested_by", FieldType::NonEmptyString)
        .with_field_type("created_at_ms", FieldType::Integer)
        .with_field_type("completed_at_ms", FieldType::Integer)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags(VIEW_JOURNAL_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
}

/// Declarative O(1) [`NodeSchema`] for shared live `widget_state:<scope_id>:<widget_id>` nodes
/// (`specs/multiplayer-and-durable-turns.md` §6.1).
pub fn widget_state_node_schema() -> NodeSchema {
    NodeSchema::new(node_kind(NODE_KIND_WIDGET_STATE))
        .with_required_fields([
            "scope_id",
            "widget_id",
            "schema_version",
            "state",
            "updated_by",
            "updated_at_ms",
        ])
        .with_field_type("scope_id", FieldType::NonEmptyString)
        .with_field_type("widget_id", FieldType::NonEmptyString)
        .with_field_type("schema_version", FieldType::Integer)
        .with_field_type("state", FieldType::Object)
        .with_field_type("updated_by", FieldType::NonEmptyString)
        .with_field_type("updated_at_ms", FieldType::Integer)
        .with_deny_unknown_fields(true)
        .with_json_schema(json!({
            "type": "object",
            "properties": {
                "schema_version": { "type": "integer", "minimum": 1, "maximum": 1 }
            },
            "additionalProperties": true
        }))
}

impl TypedNode for WidgetStateBody {
    const KIND: &'static str = NODE_KIND_WIDGET_STATE;

    fn schema() -> NodeSchema {
        widget_state_node_schema()
    }
}

/// Returns `true` when `val` contains any prototype-pollution key (`__proto__`, `constructor`, `prototype`).
pub fn has_proto_key_in_value(val: &Value) -> bool {
    match val {
        Value::Object(map) => map.iter().any(|(k, v)| {
            matches!(k.as_str(), "__proto__" | "constructor" | "prototype")
                || has_proto_key_in_value(v)
        }),
        Value::Array(items) => items.iter().any(has_proto_key_in_value),
        _ => false,
    }
}

/// Validates `widget_state:<scope_id>:<widget_id>` ID coherence, zero proto keys, byte cap (`<= 256 KiB`),
/// and [`WidgetStateBody`] schema (`specs/multiplayer-and-durable-turns.md` §6.1).
pub fn validate_widget_state_node(
    id: &str,
    body: &Value,
    max_bytes: usize,
) -> Result<WidgetStateBody, String> {
    let (id_scope, id_widget) =
        parse_widget_state_node_id(id).map_err(|e| format!("views_policy: {e}"))?;
    if has_proto_key_in_value(body) {
        return Err(format!(
            "views_policy: widget_state '{id}' body contains forbidden prototype key"
        ));
    }
    let body_bytes = serde_json::to_vec(body)
        .map_err(|e| format!("views_policy: widget_state '{id}': {e}"))?
        .len();
    if body_bytes > max_bytes {
        return Err(format!(
            "views_policy: widget_state '{id}' body ({body_bytes} bytes) exceeds limit of {max_bytes} bytes"
        ));
    }
    let parsed: WidgetStateBody = serde_json::from_value(body.clone())
        .map_err(|e| format!("views_policy: widget_state '{id}': {e}"))?;
    if parsed.schema_version != WIDGET_STATE_SCHEMA_VERSION {
        return Err(format!(
            "views_policy: widget_state '{id}' schema_version {} must equal {WIDGET_STATE_SCHEMA_VERSION}",
            parsed.schema_version
        ));
    }
    if parsed.scope_id != id_scope || parsed.widget_id != id_widget {
        return Err(format!(
            "views_policy: widget_state '{id}' body (scope_id='{}', widget_id='{}') mismatches node ID",
            parsed.scope_id, parsed.widget_id
        ));
    }
    Ok(parsed)
}

impl TypedNode for ViewClassBody {
    const KIND: &'static str = NODE_KIND_VIEW_CLASS;

    fn schema() -> NodeSchema {
        view_class_node_schema()
    }

    fn extra_tags(&self) -> Vec<String> {
        if matches!(
            self.lifecycle,
            crate::model::ViewClassLifecycle::Trashed | crate::model::ViewClassLifecycle::Deleted
        ) {
            vec![self.lifecycle.status_tag()]
        } else {
            vec![
                self.lifecycle.status_tag(),
                format!("{TAG_PREFIX_VIEW_SLUG}{}", self.slug),
            ]
        }
    }
}

impl TypedNode for ViewRevisionBody {
    const KIND: &'static str = NODE_KIND_VIEW_REVISION;

    fn schema() -> NodeSchema {
        view_revision_node_schema()
    }

    fn extra_tags(&self) -> Vec<String> {
        vec![format!("{TAG_PREFIX_VIEW_CLASS}{}", self.class_id)]
    }
}

pub(crate) const LEGACY_PLACEMENT_WORKSPACE_ID: &str = "workspace_id";
pub(crate) const LEGACY_PLACEMENT_WORKSPACE_SCOPE: &str = "workspace_scope";

/// Returns `true` when a persisted `view_instance` body still carries pre-rename
/// `placement.workspace_id` or `placement.workspace_scope` keys.
pub(crate) fn has_legacy_instance_placement(body: &Value) -> bool {
    body.get("placement")
        .and_then(Value::as_object)
        .is_some_and(|pl| {
            pl.contains_key(LEGACY_PLACEMENT_WORKSPACE_ID)
                || pl.contains_key(LEGACY_PLACEMENT_WORKSPACE_SCOPE)
        })
}

/// Rewrites pre-rename `placement.{workspace_id,workspace_scope}` into canonical
/// `workbench_id`/`workbench_scope` at the persisted-Store read boundary. Canonical keys
/// always win when present (including `null` or malformed values, failing closed).
fn normalize_legacy_instance_placement(body: &mut Value) {
    let Some(pl) = body.get_mut("placement").and_then(Value::as_object_mut) else {
        return;
    };
    for (legacy, canonical) in [
        (LEGACY_PLACEMENT_WORKSPACE_ID, "workbench_id"),
        (LEGACY_PLACEMENT_WORKSPACE_SCOPE, "workbench_scope"),
    ] {
        if let Some(old) = pl.remove(legacy) {
            pl.entry(canonical).or_insert(old);
        }
    }
}

impl TypedNode for ViewInstanceBody {
    const KIND: &'static str = NODE_KIND_VIEW_INSTANCE;

    fn schema() -> NodeSchema {
        view_instance_node_schema()
    }

    fn extra_tags(&self) -> Vec<String> {
        if self.lifecycle == crate::model::ViewInstanceLifecycle::Closed {
            return vec![self.lifecycle.status_tag()];
        }
        let mut tags = vec![
            self.lifecycle.status_tag(),
            format!("{TAG_PREFIX_VIEW_SURFACE}{}", self.surface.as_str()),
            format!("{TAG_PREFIX_VIEW_WORKBENCH}{}", self.placement.workbench_id),
        ];
        if self.detached_snapshot.is_none() {
            tags.insert(1, format!("{TAG_PREFIX_VIEW_CLASS}{}", self.class_id));
        }
        tags
    }

    fn from_node(node: &Node) -> Result<Self, String> {
        let kind = Self::kind()?;
        if !node.has_tag(kind.as_str()) {
            return Err(format!(
                "node '{}' does not carry required kind tag '{kind}'",
                node.id
            ));
        }
        let mut body = node.body.clone();
        normalize_legacy_instance_placement(&mut body);
        serde_json::from_value(body)
            .map_err(|e| format!("deserialize typed node '{kind}' ('{}'): {e}", node.id))
    }
}

impl TypedNode for ViewRecordBody {
    const KIND: &'static str = NODE_KIND_VIEW_RECORD;

    fn schema() -> NodeSchema {
        view_record_node_schema()
    }

    fn extra_tags(&self) -> Vec<String> {
        vec![
            self.lifecycle.status_tag(),
            format!("{TAG_PREFIX_VIEW_CLASS}{}", self.class_id),
            format!("{TAG_PREFIX_VIEW_COLLECTION}{}", self.collection),
        ]
    }
}

impl TypedNode for ViewAnnotationBody {
    const KIND: &'static str = NODE_KIND_VIEW_ANNOTATION;

    fn schema() -> NodeSchema {
        view_annotation_node_schema()
    }

    fn extra_tags(&self) -> Vec<String> {
        let mut tags = vec![
            self.lifecycle.status_tag(),
            format!("{TAG_PREFIX_VIEW_CLASS}{}", self.class_id),
        ];
        if let Some(ref iid) = self.instance_id {
            tags.push(format!("{TAG_PREFIX_VIEW_INSTANCE}{iid}"));
        }
        if let Ok(t) = normalize_tag(&format!("{TAG_PREFIX_VIEW_TARGET}{}", self.target_id)) {
            tags.push(t);
        }
        tags
    }
}

impl TypedNode for ViewSavedFilterBody {
    const KIND: &'static str = NODE_KIND_VIEW_SAVED_FILTER;

    fn schema() -> NodeSchema {
        view_saved_filter_node_schema()
    }

    fn extra_tags(&self) -> Vec<String> {
        let mut tags = vec![
            self.lifecycle.status_tag(),
            format!("{TAG_PREFIX_VIEW_CLASS}{}", self.class_id),
        ];
        if let Some(ref iid) = self.instance_id {
            tags.push(format!("{TAG_PREFIX_VIEW_INSTANCE}{iid}"));
        }
        tags
    }
}

impl TypedNode for ViewRollupBody {
    const KIND: &'static str = NODE_KIND_VIEW_ROLLUP;

    fn schema() -> NodeSchema {
        view_rollup_node_schema()
    }

    fn extra_tags(&self) -> Vec<String> {
        let mut tags = vec![
            self.lifecycle.status_tag(),
            format!("{TAG_PREFIX_VIEW_CLASS}{}", self.class_id),
        ];
        if let Some(ref iid) = self.instance_id {
            tags.push(format!("{TAG_PREFIX_VIEW_INSTANCE}{iid}"));
        }
        tags
    }
}

impl TypedNode for ViewDeletionJournalBody {
    const KIND: &'static str = NODE_KIND_VIEW_DELETION_JOURNAL;

    fn schema() -> NodeSchema {
        view_deletion_journal_node_schema()
    }

    fn extra_tags(&self) -> Vec<String> {
        if self.phase == crate::model::DeletionJournalPhase::Completed {
            vec![self.phase.status_tag()]
        } else {
            vec![
                self.phase.status_tag(),
                format!("{TAG_PREFIX_VIEW_CLASS}{}", self.class_id),
            ]
        }
    }
}

/// Canonical typed [`EdgeSchema`]s registered by `packages/views` (`specs/views.md` §5.3).
pub fn views_edge_schemas() -> Vec<EdgeSchema> {
    vec![
        EdgeSchema::new(
            edge_kind(EDGE_KIND_INSTANCE_OF),
            [node_kind(NODE_KIND_VIEW_INSTANCE)],
            [node_kind(NODE_KIND_VIEW_CLASS)],
        ),
        EdgeSchema::new(
            edge_kind(EDGE_KIND_REVISION_OF),
            [node_kind(NODE_KIND_VIEW_REVISION)],
            [node_kind(NODE_KIND_VIEW_CLASS)],
        ),
        EdgeSchema::new(
            edge_kind(EDGE_KIND_OWNED_BY_CLASS),
            [
                node_kind(NODE_KIND_VIEW_RECORD),
                node_kind(NODE_KIND_VIEW_ANNOTATION),
                node_kind(NODE_KIND_VIEW_SAVED_FILTER),
                node_kind(NODE_KIND_VIEW_ROLLUP),
            ],
            [node_kind(NODE_KIND_VIEW_CLASS)],
        ),
        EdgeSchema::new(
            edge_kind(EDGE_KIND_PLACED_IN),
            [node_kind(NODE_KIND_VIEW_INSTANCE)],
            std::iter::empty(),
        ),
        EdgeSchema::new(
            edge_kind(EDGE_KIND_FOLLOWS_SELECTION),
            [node_kind(NODE_KIND_VIEW_INSTANCE)],
            [node_kind(NODE_KIND_VIEW_INSTANCE)],
        ),
        EdgeSchema::new(
            edge_kind(EDGE_KIND_OWNS_TRIGGER),
            [
                node_kind(NODE_KIND_VIEW_CLASS),
                node_kind(NODE_KIND_VIEW_INSTANCE),
            ],
            [node_kind(NODE_KIND_CRON_TRIGGER)],
        ),
        EdgeSchema::new(
            edge_kind(EDGE_KIND_ANNOTATES),
            [node_kind(NODE_KIND_VIEW_ANNOTATION)],
            std::iter::empty(),
        ),
        // Co-register identical canonical `derived_from` schema (conflict-free with
        // `packages/tasks`, `packages/swarm`, and `packages/diff`).
        EdgeSchema::any(edge_kind(EDGE_KIND_DERIVED_FROM)),
    ]
}

/// [`GraphSchemaProvider`] registering all `packages/views` [`NodeSchema`]s and typed
/// [`EdgeSchema`]s in O(1) inside `ProtectedWrites` / [`GraphSchemaRegistry`] with zero new
/// `store.commit.before` hooks (`specs/views.md` §§3.1, 5.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewsSchemaProvider;

impl GraphSchemaProvider for ViewsSchemaProvider {
    fn register_graph_schemas(&self, sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
        register_views_graph_schemas_into(sink)
    }
}

fn register_views_graph_schemas_into(sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
    register_known_node_kinds(VIEWS_NODE_KINDS.iter().copied());
    register_typed_node_into::<ViewClassBody>(sink)?;
    register_typed_node_into::<ViewRevisionBody>(sink)?;
    register_typed_node_into::<ViewInstanceBody>(sink)?;
    register_typed_node_into::<ViewRecordBody>(sink)?;
    register_typed_node_into::<ViewAnnotationBody>(sink)?;
    register_typed_node_into::<ViewSavedFilterBody>(sink)?;
    register_typed_node_into::<ViewRollupBody>(sink)?;
    register_typed_node_into::<ViewDeletionJournalBody>(sink)?;
    register_typed_node_into::<WidgetStateBody>(sink)?;
    for edge in views_edge_schemas() {
        sink.register_edge(edge)?;
    }
    Ok(())
}

/// Idempotently registers all `packages/views` node and edge schemas into `registry` and records
/// [`VIEWS_NODE_KINDS`] in the process-wide known-kind exclusion table (excluding them from chat
/// posts).
pub fn register_views_graph_schemas(registry: &mut GraphSchemaRegistry) -> Result<(), String> {
    register_views_graph_schemas_into(registry)
}

/// Pure, DDL-free [`ProtectedWritesRules`] extension for `packages/views`.
///
/// Marks `view:` and `view_data_orphaned:` in `store_mutable_tag_prefixes` only (never
/// `mutable_tag_prefixes`) so `store` recovery/cleanup can strip human-sourced view tags while
/// non-human peers remain blocked from removing them.
pub fn views_protected_writes_rules() -> ProtectedWritesRules {
    ProtectedWritesRules {
        store_mutable_tag_prefixes: vec![
            TAG_PREFIX_VIEW.to_string(),
            TAG_PREFIX_VIEW_ORPHANED.to_string(),
        ],
        ..Default::default()
    }
}

/// Returns a shared, idempotently registerable default [`ViewsPolicy`] [`CommitValidator`].
pub fn views_commit_validator() -> Arc<dyn CommitValidator> {
    static VALIDATOR: OnceLock<Arc<ViewsPolicy>> = OnceLock::new();
    VALIDATOR.get_or_init(|| Arc::new(ViewsPolicy::default())).clone()
}

fn cached_views_schema_registry() -> &'static GraphSchemaRegistry {
    static REG: OnceLock<GraphSchemaRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let mut reg = GraphSchemaRegistry::new().with_require_non_empty_edge_kinds(true);
        register_views_graph_schemas(&mut reg).expect("register static ViewsSchemaProvider");
        reg
    })
}

/// Validates that a `CommitOp::PutEdge` `kind` emitted by `packages/views` is a non-empty canonical
/// typed edge kind in [`VIEWS_EDGE_KINDS`].
pub fn validate_views_edge_kind(kind: Option<&str>) -> Result<&str, String> {
    let raw = kind
        .ok_or_else(|| "views_policy: PutEdge requires a non-empty typed edge kind".to_string())?;
    validate_non_empty_edge_kind(raw).map_err(|e| format!("views_policy: {e}"))?;
    if !VIEWS_EDGE_KINDS.contains(&raw) {
        return Err(format!(
            "views_policy: unrecognized edge kind '{raw}' (expected one of {VIEWS_EDGE_KINDS:?})"
        ));
    }
    Ok(raw)
}

/// Returns `true` when `node` carries one of [`VIEWS_OWNED_DATA_NODE_KINDS`], belongs to
/// `class_id`, and does not carry any protected non-owned domain or chat tag.
pub fn is_view_owned_data_node(node: &Node, class_id: &str) -> bool {
    let has_owned_kind = node
        .tags
        .iter()
        .any(|t| VIEWS_OWNED_DATA_NODE_KINDS.contains(&t.as_str()));
    if !has_owned_kind {
        return false;
    }
    let has_protected_kind = node.tags.iter().any(|t| {
        let s = t.as_str();
        PROTECTED_DOMAIN_KINDS.contains(&s)
            || FORBIDDEN_CHAT_TAGS.contains(&s)
            || s == NODE_KIND_CRON_TRIGGER
    });
    if has_protected_kind {
        return false;
    }
    node.body.get("class_id").and_then(Value::as_str) == Some(class_id)
}

#[derive(Clone)]
struct ProjectedNode {
    tags: Vec<String>,
    body: Value,
    prior: Option<Node>,
    deleted: bool,
}

/// Fail-closed boundary validator for `packages/views` commits (zero `store.commit.before` hooks):
/// - enforces [`ViewsSchemaProvider`] schemas and chat-tag exclusion on all `view_*` nodes;
/// - enforces non-empty canonical [`VIEWS_EDGE_KINDS`] on every `PutEdge`;
/// - enforces anti-self-escalation on `view_class` nodes (`specs/views.md` §5.3): non-human
///   callers cannot mutate `ring`, `trust`, or `granted_manifest`, nor clear `tainted: true -> false`;
/// - enforces `status:*` <-> `lifecycle`/`phase` coherence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewsPolicy {
    pub enabled: bool,
}

impl Default for ViewsPolicy {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl ViewsPolicy {
    pub const fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    pub fn validate_ops_on_store(
        &self,
        store: &dyn StoreBackend,
        caller: &str,
        ops: &[CommitOp],
    ) -> Result<(), String> {
        self.validate_ops_with(caller, ops, |id| store.node_get(id))
    }

    pub fn validate_ops_with<F>(
        &self,
        caller: &str,
        ops: &[CommitOp],
        load_node: F,
    ) -> Result<(), String>
    where
        F: FnMut(&str) -> Result<Option<Node>, String>,
    {
        let caller = caller.trim();
        let privileged = is_human_principal(caller) || is_store_principal(caller);
        self.validate_ops_inner(privileged, true, ops, load_node)
    }

    fn validate_ops_inner<F>(
        &self,
        privileged: bool,
        strict_mode: bool,
        ops: &[CommitOp],
        mut load_node: F,
    ) -> Result<(), String>
    where
        F: FnMut(&str) -> Result<Option<Node>, String>,
    {
        if !self.enabled {
            return Ok(());
        }
        let reg = cached_views_schema_registry();
        let mut projected: BTreeMap<String, ProjectedNode> = BTreeMap::new();
        let mut anon_seq = 0usize;

        for op in ops {
            match op {
                CommitOp::PutNode { id, tags, body, .. } => {
                    let norm = normalize_all_tags(tags)?;
                    let clean_id = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    let key = match clean_id {
                        Some(nid) => nid.to_string(),
                        None => {
                            if !norm.iter().any(|t| VIEWS_NODE_KINDS.contains(&t.as_str())) {
                                continue;
                            }
                            anon_seq += 1;
                            format!("__anon_{anon_seq}")
                        }
                    };
                    let (prior, live_tags) = if let Some(prev) = projected.get(&key) {
                        (prev.prior.clone(), (!prev.deleted).then(|| prev.tags.clone()))
                    } else if clean_id.is_some() {
                        let loaded = load_node(&key)?.filter(|n| !n.deleted);
                        let lt = loaded.as_ref().map(|n| n.tags.clone());
                        (loaded, lt)
                    } else {
                        (None, None)
                    };
                    // Empty PutNode.tags preserves the existing live node's tags.
                    let final_tags = match (norm.is_empty(), live_tags) {
                        (true, Some(cur_tags)) => cur_tags,
                        _ => norm,
                    };
                    projected.insert(
                        key,
                        ProjectedNode {
                            tags: final_tags,
                            body: body.clone(),
                            prior,
                            deleted: false,
                        },
                    );
                }
                CommitOp::PatchNode { id, patch, .. } => {
                    let key = id.trim().to_string();
                    let entry =
                        ensure_projected(&mut projected, &key, strict_mode, &mut load_node)?;
                    let is_ws = key.starts_with(NODE_ID_PREFIX_WIDGET_STATE)
                        || entry.tags.iter().any(|t| t == NODE_KIND_WIDGET_STATE);
                    if is_ws && has_proto_key_in_value(patch) {
                        return Err(format!(
                            "views_policy: widget_state '{id}' patch contains forbidden prototype key"
                        ));
                    }
                    let mut next = if entry.deleted {
                        entry.tags.clear();
                        json!({})
                    } else {
                        entry.body.clone()
                    };
                    apply_json_merge_patch(&mut next, patch)
                        .map_err(|e| format!("views_policy: PatchNode '{id}': {e}"))?;
                    entry.body = next;
                    entry.deleted = false;
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let key = id.trim().to_string();
                    let add = normalize_all_tags(tags)?;
                    let entry =
                        ensure_projected(&mut projected, &key, strict_mode, &mut load_node)?;
                    for t in add {
                        if !entry.tags.contains(&t) {
                            entry.tags.push(t);
                        }
                    }
                    entry.tags.sort();
                }
                CommitOp::RemoveTags { id, tags, .. } => {
                    let key = id.trim().to_string();
                    let rem = normalize_all_tags(tags)?;
                    let entry =
                        ensure_projected(&mut projected, &key, strict_mode, &mut load_node)?;
                    entry.tags.retain(|t| !rem.contains(t));
                }
                CommitOp::DeleteNode { id, .. } => {
                    let key = id.trim().to_string();
                    if key.is_empty() {
                        continue;
                    }
                    let entry = ensure_projected(&mut projected, &key, false, &mut load_node)?;
                    let is_view_class = entry.tags.iter().any(|t| t == NODE_KIND_VIEW_CLASS)
                        || entry
                            .prior
                            .as_ref()
                            .is_some_and(|p| p.tags.iter().any(|t| t == NODE_KIND_VIEW_CLASS));
                    if !privileged && is_view_class {
                        return Err(format!(
                            "views_policy: permission denied: non-human caller cannot delete view_class '{key}'"
                        ));
                    }
                    entry.deleted = true;
                    entry.tags.clear();
                    entry.body = json!({});
                }
                CommitOp::PutEdge { kind, .. } => {
                    if strict_mode {
                        validate_views_edge_kind(kind.as_deref())?;
                    } else if let Some(raw) = kind.as_deref() {
                        if VIEWS_EDGE_KINDS.contains(&raw.trim()) {
                            validate_views_edge_kind(Some(raw))?;
                        }
                    }
                }
                _ => {}
            }
        }

        for (id, node) in &projected {
            if node.deleted {
                continue;
            }
            let is_views_node = node.tags.iter().any(|t| VIEWS_NODE_KINDS.contains(&t.as_str()))
                || node
                    .prior
                    .as_ref()
                    .is_some_and(|p| p.tags.iter().any(|t| VIEWS_NODE_KINDS.contains(&t.as_str())));
            if !is_views_node {
                continue;
            }
            for bad in FORBIDDEN_CHAT_TAGS {
                if node.tags.iter().any(|t| t == bad) {
                    return Err(format!(
                        "views_policy: node '{id}' must not carry chat tag '{bad}'"
                    ));
                }
            }
            let prior_tags = node.prior.as_ref().map(|p| p.tags.as_slice());
            reg.validate_node(Some(id.as_str()), prior_tags, &node.tags, &node.body)
                .map_err(|e| format!("views_policy: {e}"))?;

            if node.tags.iter().any(|t| t == NODE_KIND_VIEW_CLASS) {
                check_view_class_transition(id, &node.tags, &node.body, node.prior.as_ref(), privileged)?;
            } else if node.tags.iter().any(|t| t == NODE_KIND_VIEW_INSTANCE) {
                let inst: ViewInstanceBody = serde_json::from_value(node.body.clone())
                    .map_err(|e| format!("views_policy: view_instance '{id}': {e}"))?;
                require_status_match(id, &node.tags, &inst.lifecycle.status_tag())?;
            } else if node.tags.iter().any(|t| t == NODE_KIND_VIEW_RECORD) {
                let rec: ViewRecordBody = serde_json::from_value(node.body.clone())
                    .map_err(|e| format!("views_policy: view_record '{id}': {e}"))?;
                require_status_match(id, &node.tags, &rec.lifecycle.status_tag())?;
            } else if node.tags.iter().any(|t| t == NODE_KIND_VIEW_ANNOTATION) {
                let ann: ViewAnnotationBody = serde_json::from_value(node.body.clone())
                    .map_err(|e| format!("views_policy: view_annotation '{id}': {e}"))?;
                require_status_match(id, &node.tags, &ann.lifecycle.status_tag())?;
            } else if node.tags.iter().any(|t| t == NODE_KIND_VIEW_SAVED_FILTER) {
                let sf: ViewSavedFilterBody = serde_json::from_value(node.body.clone())
                    .map_err(|e| format!("views_policy: view_saved_filter '{id}': {e}"))?;
                require_status_match(id, &node.tags, &sf.lifecycle.status_tag())?;
            } else if node.tags.iter().any(|t| t == NODE_KIND_VIEW_ROLLUP) {
                let ru: ViewRollupBody = serde_json::from_value(node.body.clone())
                    .map_err(|e| format!("views_policy: view_rollup '{id}': {e}"))?;
                require_status_match(id, &node.tags, &ru.lifecycle.status_tag())?;
            } else if node.tags.iter().any(|t| t == NODE_KIND_VIEW_DELETION_JOURNAL) {
                let jrn: ViewDeletionJournalBody = serde_json::from_value(node.body.clone())
                    .map_err(|e| format!("views_policy: view_deletion_journal '{id}': {e}"))?;
                require_status_match(id, &node.tags, &jrn.phase.status_tag())?;
                if let Some(ref prev) = node.prior {
                    if let Ok(prev_j) = serde_json::from_value::<ViewDeletionJournalBody>(prev.body.clone()) {
                        if journal_rank(jrn.phase) < journal_rank(prev_j.phase) {
                            return Err(format!(
                                "views_policy: view_deletion_journal '{id}' phase cannot regress from '{}' to '{}'",
                                prev_j.phase.as_str(),
                                jrn.phase.as_str()
                            ));
                        }
                    }
                }
            } else if node.tags.iter().any(|t| t == NODE_KIND_WIDGET_STATE) {
                validate_widget_state_node(id, &node.body, MAX_WIDGET_STATE_BYTES)?;
            }
        }
        Ok(())
    }
}

fn classify_views_policy_error(reason: String) -> CommitError {
    if reason.starts_with(PERMISSION_DENIED_PREFIX) {
        CommitError::PermissionDenied(reason)
    } else if let Some(rest) = reason.strip_prefix("views_policy: permission denied: ") {
        CommitError::PermissionDenied(format!("{PERMISSION_DENIED_PREFIX}views_policy: {rest}"))
    } else {
        CommitError::Validation(reason)
    }
}

impl ViewsPolicy {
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
        let mut has_relevant_op = false;
        for op in ops {
            match op {
                CommitOp::PutNode { id, .. } => {
                    has_relevant_op = true;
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
                    has_relevant_op = true;
                    let nid = id.trim();
                    if !nid.is_empty() && !has_create_if_absent_node_pre(preconditions, nid) {
                        needed_ids.insert(nid.to_string());
                    }
                }
                CommitOp::PutEdge { kind, .. }
                    if kind.as_deref().is_some_and(|k| VIEWS_EDGE_KINDS.contains(&k.trim())) =>
                {
                    has_relevant_op = true;
                }
                _ => {}
            }
        }
        if !has_relevant_op {
            return Ok(());
        }
        let mut loaded: BTreeMap<String, Option<Node>> = BTreeMap::new();
        if !needed_ids.is_empty() {
            if state.is_none() {
                return Err(CommitError::Backend(
                    "views_policy: missing state reader for commit validation".into(),
                ));
            }
            for nid in needed_ids {
                let node: Option<Node> = state_get_typed(state, &format!("node:{nid}"))
                    .await
                    .map_err(CommitError::Backend)?;
                loaded.insert(nid, node.filter(|n| !n.deleted));
            }
        }
        let caller = ctx.caller.principal.trim();
        let untrusted = ctx.auth.provenance == Some(CommitProvenance::UntrustedData)
            || ctx.meta.provenance == Some(CommitProvenance::UntrustedData);
        let privileged = is_store_principal(caller) || (is_human_principal(caller) && !untrusted);
        self.validate_ops_inner(privileged, false, ops, |id| {
            Ok(loaded.get(id).cloned().flatten())
        })
        .map_err(classify_views_policy_error)
    }
}

impl CommitValidator for ViewsPolicy {
    fn name(&self) -> &str {
        VIEWS_POLICY_VALIDATOR_NAME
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

fn journal_rank(phase: DeletionJournalPhase) -> u8 {
    match phase {
        DeletionJournalPhase::JournalWritten => 0,
        DeletionJournalPhase::StoreApplied => 1,
        DeletionJournalPhase::FsApplied => 2,
        DeletionJournalPhase::Completed => 3,
    }
}

fn require_status_match(id: &str, tags: &[String], expected: &str) -> Result<(), String> {
    if !tags.iter().any(|t| t == expected) {
        return Err(format!(
            "views_policy: node '{id}' status tag must match '{expected}'"
        ));
    }
    Ok(())
}

fn check_view_class_transition(
    id: &str,
    tags: &[String],
    body: &Value,
    prior: Option<&Node>,
    privileged: bool,
) -> Result<(), String> {
    let next: ViewClassBody = serde_json::from_value(body.clone())
        .map_err(|e| format!("views_policy: view_class '{id}': {e}"))?;
    require_status_match(id, tags, &next.lifecycle.status_tag())?;
    let check_fresh_non_human = || -> Result<(), String> {
        if next.ring.is_first_party() {
            return Err(format!(
                "views_policy: permission denied: non-human caller cannot create first-party ring '{}' view_class '{id}'",
                next.ring.as_str()
            ));
        }
        if next.trust == crate::model::ViewBrowserTrust::FirstParty {
            return Err(format!(
                "views_policy: permission denied: non-human caller cannot create first-party trust view_class '{id}'"
            ));
        }
        let has_privileged_grant = next
            .granted_manifest
            .capabilities
            .iter()
            .any(|c| is_mutating_capability(c))
            || next
                .granted_manifest
                .writes
                .as_ref()
                .is_some_and(|w| !w.is_empty());
        if has_privileged_grant {
            return Err(format!(
                "views_policy: permission denied: non-human caller cannot self-grant write/action capabilities on view_class '{id}'"
            ));
        }
        Ok(())
    };
    let prior_class = prior.filter(|p| p.tags.iter().any(|t| t == NODE_KIND_VIEW_CLASS));
    if let Some(prev_node) = prior_class {
        let prev: ViewClassBody = serde_json::from_value(prev_node.body.clone())
            .map_err(|e| format!("views_policy: prior view_class '{id}': {e}"))?;
        let is_deleted_recreate = prev.lifecycle == ViewClassLifecycle::Deleted
            && next.lifecycle != ViewClassLifecycle::Deleted;
        if is_deleted_recreate {
            if next.lifecycle != ViewClassLifecycle::Active
                || next.class_version != 1
                || next.lkg_version != 1
                || next.prev_version.is_some()
                || next.staged_version.is_some()
                || next.deletion_journal_id.is_some()
                || next.trash_expires_ms.is_some()
            {
                return Err(format!(
                    "views_policy: deleted view_class '{id}' cannot transition back to '{}' without a clean v1 re-creation",
                    next.lifecycle.as_str()
                ));
            }
            if !privileged {
                check_fresh_non_human()?;
            }
        } else {
            if next.promoted_from != prev.promoted_from {
                return Err(format!(
                    "views_policy: permission denied: view_class '{id}' promoted_from is immutable"
                ));
            }
            if !privileged {
                if next.ring != prev.ring {
                    return Err(format!(
                        "views_policy: permission denied: non-human caller cannot mutate view_class '{id}' ring ('{}' -> '{}')",
                        prev.ring.as_str(),
                        next.ring.as_str()
                    ));
                }
                if next.trust != prev.trust {
                    return Err(format!(
                        "views_policy: permission denied: non-human caller cannot mutate view_class '{id}' trust"
                    ));
                }
                if next.granted_manifest != prev.granted_manifest {
                    return Err(format!(
                        "views_policy: permission denied: non-human caller cannot mutate view_class '{id}' granted_manifest"
                    ));
                }
                if prev.tainted && !next.tainted {
                    return Err(format!(
                        "views_policy: permission denied: non-human caller cannot clear tainted on view_class '{id}'"
                    ));
                }
                if matches!(next.lifecycle, ViewClassLifecycle::Trashed | ViewClassLifecycle::Deleted)
                    && next.lifecycle != prev.lifecycle
                {
                    return Err(format!(
                        "views_policy: permission denied: non-human caller cannot transition view_class '{id}' to '{}'",
                        next.lifecycle.as_str()
                    ));
                }
            }
        }
    } else if !privileged {
        check_fresh_non_human()?;
    }
    if next.trust != next.ring.required_browser_trust() {
        return Err(format!(
            "views_policy: view_class '{id}' trust '{}' mismatches ring '{}'",
            next.trust.as_str(),
            next.ring.as_str()
        ));
    }
    if next.paradigm == crate::model::ViewParadigm::ImpModuleV1
        && (!next.ring.is_first_party()
            || next.trust != crate::model::ViewBrowserTrust::FirstParty
            || next.tainted
            || !next.origin.is_compiled_builtin())
    {
        return Err(format!(
            "views_policy: {}: view_class '{id}' cannot use Ring-1-only paradigm 'imp.module@1' (origin='{}', ring='{}', tainted={})",
            crate::model::ERR_CAPABILITY_DENIED,
            next.origin.as_str(),
            next.ring.as_str(),
            next.tainted
        ));
    }
    if next.origin.is_compiled_builtin() {
        return Err(format!(
            "views_policy: {}: view_class '{id}' cannot persist compiled origin '{}' via Store commits",
            crate::model::ERR_VIEW_CLASS_BUILTIN,
            next.origin.as_str()
        ));
    }
    Ok(())
}

fn normalize_all_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(tags.len());
    for raw in tags {
        let t = normalize_tag(raw).map_err(|e| format!("views_policy: {e}"))?;
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out.sort();
    Ok(out)
}

fn ensure_projected<'a, F>(
    projected: &'a mut BTreeMap<String, ProjectedNode>,
    key: &str,
    require_existing: bool,
    load_node: &mut F,
) -> Result<&'a mut ProjectedNode, String>
where
    F: FnMut(&str) -> Result<Option<Node>, String>,
{
    if !projected.contains_key(key) {
        let entry = match load_node(key)?.filter(|n| !n.deleted) {
            Some(cur) => ProjectedNode {
                tags: cur.tags.clone(),
                body: cur.body.clone(),
                prior: Some(cur),
                deleted: false,
            },
            None if require_existing => {
                return Err(format!("views_policy: target node '{key}' does not exist"));
            }
            None => ProjectedNode {
                tags: Vec::new(),
                body: json!({}),
                prior: None,
                deleted: false,
            },
        };
        projected.insert(key.to_string(), entry);
    }
    projected
        .get_mut(key)
        .ok_or_else(|| format!("views_policy: missing projected node '{key}'"))
}

/// Validates `ops` against [`ViewsPolicy`] and commits atomically with `preconditions`.
pub fn commit_views_checked(
    store: &dyn StoreBackend,
    caller: &Caller,
    preconditions: &[Precondition],
    ops: Vec<CommitOp>,
) -> Result<CommitResult, CommitError> {
    register_known_node_kinds(VIEWS_NODE_KINDS.iter().copied());
    ViewsPolicy::default()
        .validate_ops_on_store(store, &caller.principal, &ops)
        .map_err(CommitError::Validation)?;
    store.commit_as(caller, preconditions, &ops)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        is_read_only_widget_capability, is_valid_widget_state_id, is_widget_capability,
        widget_presence_cap, widget_state_node_id, widget_state_read_cap, widget_state_write_cap,
        CAP_WIDGET_DOWNLOAD, CAP_WIDGET_SEND,
    };
    use impromptu_core::state::{CommitMeta, OMITTED_ACTOR};
    use impromptu_store::policy::CompiledPolicyBundle;
    use impromptu_store::{CoreSchemaProvider, MemoryBackend, ProtectedWrites, Store, StoreHooks};

    fn hooked_views_store() -> Arc<Store> {
        let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let pw = ProtectedWrites::default().with_rules(views_protected_writes_rules());
        let hooks =
            StoreHooks::with_default_policy("views-unit", Arc::clone(&backend), pw).unwrap();
        let store = Arc::new(Store::from_backend_unhooked(backend).with_hooks(hooks));
        store
            .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
            .unwrap();
        store
            .register_commit_validator(views_commit_validator())
            .unwrap();
        store
    }

    #[test]
    fn widget_capability_helpers_and_node_ids() {
        assert_eq!(widget_state_read_cap("kanban_1"), "widget.state.read:kanban_1");
        assert_eq!(widget_state_write_cap("kanban_1"), "widget.state.write:kanban_1");
        assert_eq!(widget_presence_cap("kanban_1"), "widget.presence:kanban_1");
        assert!(is_widget_capability(CAP_WIDGET_SEND));
        assert!(is_widget_capability(CAP_WIDGET_DOWNLOAD));
        assert!(is_widget_capability("widget.state.read:kanban_1"));
        assert!(is_widget_capability("widget.state.write:*"));
        assert!(is_widget_capability("widget.presence:kanban_1"));
        assert!(!is_widget_capability("widget.state.read:__proto__"));
        assert!(!is_widget_capability("widget.exec:shell"));
        assert!(is_read_only_widget_capability("widget.state.read:kanban_1"));
        assert!(!is_read_only_widget_capability("widget.state.read:*"));
        assert!(!is_read_only_widget_capability("widget.state.write:kanban_1"));
        assert!(!is_read_only_widget_capability(CAP_WIDGET_SEND));

        let id = widget_state_node_id("channel:eng", "poll_1").unwrap();
        assert_eq!(id, "widget_state:channel:eng:poll_1");
        assert!(is_valid_widget_state_id(&id));
        assert!(!is_valid_widget_state_id("widget_state:bad"));
        assert!(!is_valid_widget_state_id("widget_state:__proto__:poll_1"));
        assert!(!is_valid_widget_state_id("widget_state:scope:constructor"));
    }

    #[test]
    fn widget_state_cas_rollback_and_size_cap() {
        let store = hooked_views_store();
        let alice = Caller::new("human:alice");
        let bob = Caller::new("human:bob");
        let id = widget_state_node_id("channel:design", "whiteboard_1").unwrap();

        // 1. Initial PutNode succeeds (version 1).
        store
            .commit_as(
                &alice,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected: 0,
                }],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: vec![NODE_KIND_WIDGET_STATE.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "scope_id": "channel:design",
                        "widget_id": "whiteboard_1",
                        "schema_version": 1,
                        "state": { "zoom": 1, "selected": "a" },
                        "updated_by": "human:alice",
                        "updated_at_ms": 1_700_000_000_000i64
                    }),
                }],
            )
            .expect("create widget_state node");

        // 2. Concurrent CAS: Alice updates v1 -> v2 (200 OK), Bob's stale v1 fails closed (PreconditionFailed).
        store
            .commit_as(
                &alice,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected: 1,
                }],
                &[CommitOp::PatchNode {
                    id: id.clone(),
                    patch: json!({ "state": { "zoom": 2 }, "updated_by": "human:alice", "updated_at_ms": 1_700_000_000_100i64 }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .expect("alice CAS patch v1 -> v2");

        let stale_err = store
            .commit_as(
                &bob,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected: 1,
                }],
                &[CommitOp::PatchNode {
                    id: id.clone(),
                    patch: json!({ "state": { "zoom": 99 }, "updated_by": "human:bob", "updated_at_ms": 1_700_000_000_200i64 }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(stale_err, CommitError::PreconditionFailed(_)),
            "stale version must fail with PreconditionFailed, got {stale_err:?}"
        );
        let cur = store.node_get(&id).unwrap().unwrap();
        assert_eq!(cur.version, 2);
        assert_eq!(cur.body["state"]["zoom"], 2);

        // 3. > 256 KiB body fails closed on both PatchNode and PutNode.
        let huge = "a".repeat(MAX_WIDGET_STATE_BYTES + 64);
        let oversize_err = store
            .commit_as(
                &alice,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected: 2,
                }],
                &[CommitOp::PatchNode {
                    id: id.clone(),
                    patch: json!({ "state": { "blob": huge } }),
                    actor: OMITTED_ACTOR.into(),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(oversize_err, CommitError::Validation(_)),
            "oversize widget_state must fail validation: {oversize_err:?}"
        );

        // 4. Prototype-pollution keys (__proto__, constructor, prototype) fail closed.
        for bad_key in ["__proto__", "constructor", "prototype"] {
            let bad_patch: Value = serde_json::from_str(&format!(
                r#"{{"state":{{"{bad_key}":{{"polluted":true}}}}}}"#
            ))
            .unwrap();
            let err = store
                .commit_as(
                    &alice,
                    &[Precondition::NodeVersion {
                        id: id.clone(),
                        expected: 2,
                    }],
                    &[CommitOp::PatchNode {
                        id: id.clone(),
                        patch: bad_patch,
                        actor: OMITTED_ACTOR.into(),
                    }],
                )
                .unwrap_err();
            assert!(
                matches!(err, CommitError::Validation(_)),
                "proto key {bad_key} must fail validation: {err:?}"
            );
        }
    }

    #[test]
    fn policy_overlay_widget_state_compiles_with_head_policy_model() {
        let raw = r#"{
  "policy:graph_schema": {
    "nodes": [
      {
        "kind": "widget_state",
        "id_regex": "^widget_state:[a-zA-Z0-9._:-]+:[a-zA-Z0-9._-]+$",
        "required_fields": [
          "scope_id",
          "widget_id",
          "schema_version",
          "state",
          "updated_by",
          "updated_at_ms"
        ],
        "field_types": {
          "scope_id": "non_empty_string",
          "widget_id": "non_empty_string",
          "schema_version": "integer",
          "state": "object",
          "updated_by": "non_empty_string",
          "updated_at_ms": "integer"
        },
        "deny_unknown_fields": true,
        "json_schema": {
          "type": "object",
          "properties": {
            "schema_version": {
              "type": "integer",
              "minimum": 1,
              "maximum": 1
            }
          },
          "additionalProperties": true
        }
      }
    ]
  },
  "policy:node_rules": {
    "rules": [
      {
        "selector": {
          "kinds": ["widget_state"],
          "id_prefixes": ["widget_state:"]
        },
        "reject_provenance": ["untrusted_data"],
        "forbid_tags": ["message", "comment", "thread", "chat", "post"]
      }
    ]
  }
}"#;
        let docs: BTreeMap<String, Value> = serde_json::from_str(raw).expect("valid overlay json");
        let bundle = CompiledPolicyBundle::from_raw_docs(&docs)
            .expect("widget_state policy fixture must compile cleanly on HEAD model.rs");
        assert!(bundle.has_any);
        assert!(bundle.graph_schema_doc.is_some());
        assert_eq!(bundle.node_rules.len(), 1);

        let store = hooked_views_store();
        let alice = Caller::new("human:alice");
        for (id, body) in &docs {
            store
                .commit_with_meta(
                    &alice,
                    &[Precondition::NodeVersion {
                        id: id.clone(),
                        expected: 0,
                    }],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: body.clone(),
                    }],
                    CommitMeta::default(),
                )
                .expect("seed widget_state policy overlay");
        }

        // Valid widget_state node passes active overlay.
        let ok_id = "widget_state:scope1:w1";
        store
            .commit_as(
                &alice,
                &[Precondition::NodeVersion {
                    id: ok_id.into(),
                    expected: 0,
                }],
                &[CommitOp::PutNode {
                    id: Some(ok_id.into()),
                    tags: vec![NODE_KIND_WIDGET_STATE.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "scope_id": "scope1",
                        "widget_id": "w1",
                        "schema_version": 1,
                        "state": {},
                        "updated_by": "human:alice",
                        "updated_at_ms": 123
                    }),
                }],
            )
            .expect("valid widget_state node passes overlay");

        // Chat tag `message` is forbidden by overlay.
        let bad_tag = store
            .commit_as(
                &alice,
                &[Precondition::NodeVersion {
                    id: "widget_state:scope1:w2".into(),
                    expected: 0,
                }],
                &[CommitOp::PutNode {
                    id: Some("widget_state:scope1:w2".into()),
                    tags: vec![NODE_KIND_WIDGET_STATE.into(), "message".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "scope_id": "scope1",
                        "widget_id": "w2",
                        "schema_version": 1,
                        "state": {},
                        "updated_by": "human:alice",
                        "updated_at_ms": 123
                    }),
                }],
            )
            .unwrap_err();
        assert!(matches!(bad_tag, CommitError::Validation(_)));
    }
}
