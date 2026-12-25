//! Axiom-2 [`ViewsSchemaProvider`] ([`GraphSchemaProvider`] registered on `ProtectedWrites` /
//! [`GraphSchemaRegistry`] with zero new `store.commit.before` hooks) and fail-closed
//! [`ViewsPolicy`] anti-self-escalation & commit validation (`specs/views.md` §§3.1, 5.3, 7.1).

use crate::model::{
    DeletionJournalPhase, ViewAnnotationBody, ViewClassBody, ViewClassLifecycle,
    ViewDeletionJournalBody, ViewInstanceBody, ViewRecordBody, ViewRevisionBody, ViewRollupBody,
    ViewSavedFilterBody, EDGE_KIND_ANNOTATES, EDGE_KIND_DERIVED_FROM, EDGE_KIND_FOLLOWS_SELECTION,
    EDGE_KIND_INSTANCE_OF, EDGE_KIND_OWNED_BY_CLASS, EDGE_KIND_OWNS_TRIGGER, EDGE_KIND_PLACED_IN,
    EDGE_KIND_REVISION_OF, NODE_KIND_CRON_TRIGGER, NODE_KIND_VIEW_ANNOTATION, NODE_KIND_VIEW_CLASS,
    NODE_KIND_VIEW_DELETION_JOURNAL, NODE_KIND_VIEW_INSTANCE, NODE_KIND_VIEW_RECORD,
    NODE_KIND_VIEW_REVISION, NODE_KIND_VIEW_ROLLUP, NODE_KIND_VIEW_SAVED_FILTER,
    TAG_PREFIX_VIEW_CLASS, TAG_PREFIX_VIEW_COLLECTION, TAG_PREFIX_VIEW_INSTANCE,
    TAG_PREFIX_VIEW_SLUG, TAG_PREFIX_VIEW_SURFACE, TAG_PREFIX_VIEW_TARGET,
    TAG_PREFIX_VIEW_WORKBENCH,
};
use crate::validate::{is_mutating_capability, PROTECTED_DOMAIN_KINDS};
use impromptu_store::{
    apply_json_merge_patch, is_human_principal, is_store_principal, normalize_tag,
    register_known_node_kinds, validate_non_empty_edge_kind, Caller, CommitError, CommitOp,
    CommitResult, EdgeKind, EdgeSchema, FieldType, GraphSchemaProvider, GraphSchemaRegistry, Node,
    NodeKind, NodeSchema, Precondition, Store, TypedNode,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// All Store [`NodeKind`] tags owned by `plugins/views` (`specs/views.md` §5.3).
pub const VIEWS_NODE_KINDS: &[&str] = &[
    NODE_KIND_VIEW_CLASS,
    NODE_KIND_VIEW_REVISION,
    NODE_KIND_VIEW_INSTANCE,
    NODE_KIND_VIEW_RECORD,
    NODE_KIND_VIEW_ANNOTATION,
    NODE_KIND_VIEW_SAVED_FILTER,
    NODE_KIND_VIEW_ROLLUP,
    NODE_KIND_VIEW_DELETION_JOURNAL,
];

/// Store [`NodeKind`]s representing view-owned data artifacts governed by `DataDeletionPolicy`.
pub const VIEWS_OWNED_DATA_NODE_KINDS: &[&str] = &[
    NODE_KIND_VIEW_RECORD,
    NODE_KIND_VIEW_ANNOTATION,
    NODE_KIND_VIEW_SAVED_FILTER,
    NODE_KIND_VIEW_ROLLUP,
];

/// Canonical non-empty typed [`EdgeKind`]s registered by `plugins/views` (`specs/views.md` §5.3).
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

/// Canonical typed [`EdgeSchema`]s registered by `plugins/views` (`specs/views.md` §5.3).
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
        // `plugins/tasks`, `plugins/swarm`, and `plugins/diff`).
        EdgeSchema::any(edge_kind(EDGE_KIND_DERIVED_FROM)),
    ]
}

/// [`GraphSchemaProvider`] registering all `plugins/views` [`NodeSchema`]s and typed
/// [`EdgeSchema`]s in O(1) inside `ProtectedWrites` / [`GraphSchemaRegistry`] with zero new
/// `store.commit.before` hooks (`specs/views.md` §§3.1, 5.3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewsSchemaProvider;

impl GraphSchemaProvider for ViewsSchemaProvider {
    fn register_graph_schemas(&self, registry: &mut GraphSchemaRegistry) -> Result<(), String> {
        register_views_graph_schemas(registry)
    }
}

/// Idempotently registers all `plugins/views` node and edge schemas into `registry` and records
/// [`VIEWS_NODE_KINDS`] in the process-wide known-kind exclusion table (excluding them from chat
/// posts).
pub fn register_views_graph_schemas(registry: &mut GraphSchemaRegistry) -> Result<(), String> {
    register_known_node_kinds(VIEWS_NODE_KINDS.iter().copied());
    registry.register_typed_node::<ViewClassBody>()?;
    registry.register_typed_node::<ViewRevisionBody>()?;
    registry.register_typed_node::<ViewInstanceBody>()?;
    registry.register_typed_node::<ViewRecordBody>()?;
    registry.register_typed_node::<ViewAnnotationBody>()?;
    registry.register_typed_node::<ViewSavedFilterBody>()?;
    registry.register_typed_node::<ViewRollupBody>()?;
    registry.register_typed_node::<ViewDeletionJournalBody>()?;
    for edge in views_edge_schemas() {
        registry.register_edge(edge)?;
    }
    Ok(())
}

/// Registers [`ViewsSchemaProvider`] onto `store` when `ProtectedWrites` is active on
/// `store.hooks()` (no-op on unhooked/remote stores; adds zero `store.commit.before` hooks).
pub fn register_views_schemas_on_store(store: &Store) -> Result<(), String> {
    register_known_node_kinds(VIEWS_NODE_KINDS.iter().copied());
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(());
    }
    store.update_protected_writes(|pw| {
        for prefix in [crate::model::TAG_PREFIX_VIEW, crate::model::TAG_PREFIX_VIEW_ORPHANED] {
            if !pw.store_mutable_tag_prefixes.iter().any(|p| p == prefix) {
                pw.store_mutable_tag_prefixes.push(prefix.to_string());
            }
        }
    })?;
    store.register_schema_provider(&ViewsSchemaProvider)
}

fn cached_views_schema_registry() -> &'static GraphSchemaRegistry {
    static REG: OnceLock<GraphSchemaRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let mut reg = GraphSchemaRegistry::new().with_require_non_empty_edge_kinds(true);
        register_views_graph_schemas(&mut reg).expect("register static ViewsSchemaProvider");
        reg
    })
}

/// Validates that a `CommitOp::PutEdge` `kind` emitted by `plugins/views` is a non-empty canonical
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
}

/// Fail-closed boundary validator for `plugins/views` commits (zero `store.commit.before` hooks):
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
        store: &Store,
        caller: &str,
        ops: &[CommitOp],
    ) -> Result<(), String> {
        self.validate_ops_with(caller, ops, |id| store.node_get(id))
    }

    pub fn validate_ops_with<F>(
        &self,
        caller: &str,
        ops: &[CommitOp],
        mut load_node: F,
    ) -> Result<(), String>
    where
        F: FnMut(&str) -> Result<Option<Node>, String>,
    {
        if !self.enabled {
            return Ok(());
        }
        let caller = caller.trim();
        let privileged = is_human_principal(caller) || is_store_principal(caller);
        let reg = cached_views_schema_registry();
        let mut projected: BTreeMap<String, ProjectedNode> = BTreeMap::new();
        let mut anon_seq = 0usize;

        for op in ops {
            match op {
                CommitOp::PutNode { id, tags, body, .. } => {
                    let norm = normalize_all_tags(tags)?;
                    let key = match id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(nid) => nid.to_string(),
                        None => {
                            anon_seq += 1;
                            format!("__anon_{anon_seq}")
                        }
                    };
                    let prior = if let Some(prev) = projected.get(&key) {
                        prev.prior.clone()
                    } else if id.is_some() {
                        load_node(&key)?
                    } else {
                        None
                    };
                    projected.insert(
                        key,
                        ProjectedNode {
                            tags: norm,
                            body: body.clone(),
                            prior,
                        },
                    );
                }
                CommitOp::PatchNode { id, patch, .. } => {
                    let key = id.trim().to_string();
                    let entry = ensure_projected(&mut projected, &key, &mut load_node)?;
                    let mut next = entry.body.clone();
                    apply_json_merge_patch(&mut next, patch)
                        .map_err(|e| format!("views_policy: PatchNode '{id}': {e}"))?;
                    entry.body = next;
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let key = id.trim().to_string();
                    let add = normalize_all_tags(tags)?;
                    let entry = ensure_projected(&mut projected, &key, &mut load_node)?;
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
                    let entry = ensure_projected(&mut projected, &key, &mut load_node)?;
                    entry.tags.retain(|t| !rem.contains(t));
                }
                CommitOp::DeleteNode { id, .. } => {
                    projected.remove(id.trim());
                }
                CommitOp::PutEdge { kind, .. } => {
                    validate_views_edge_kind(kind.as_deref())?;
                }
                _ => {}
            }
        }

        for (id, node) in &projected {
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
            }
        }
        Ok(())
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
    let check_fresh_non_human = || -> Result<(), String> {
        if next.ring.is_first_party() {
            return Err(format!(
                "views_policy: permission denied: non-human caller cannot create first-party ring '{}' view_class '{id}'",
                next.ring.as_str()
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
    if let Some(prev_node) = prior {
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
        } else if !privileged {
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
        }
    } else if !privileged {
        check_fresh_non_human()?;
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
    load_node: &mut F,
) -> Result<&'a mut ProjectedNode, String>
where
    F: FnMut(&str) -> Result<Option<Node>, String>,
{
    if !projected.contains_key(key) {
        let cur = load_node(key)?
            .ok_or_else(|| format!("views_policy: target node '{key}' does not exist"))?;
        projected.insert(
            key.to_string(),
            ProjectedNode {
                tags: cur.tags.clone(),
                body: cur.body.clone(),
                prior: Some(cur),
            },
        );
    }
    projected
        .get_mut(key)
        .ok_or_else(|| format!("views_policy: missing projected node '{key}'"))
}

/// Validates `ops` against [`ViewsPolicy`] and commits atomically with `preconditions`.
pub fn commit_views_checked(
    store: &Store,
    caller: &Caller,
    preconditions: &[Precondition],
    ops: Vec<CommitOp>,
) -> Result<CommitResult, CommitError> {
    register_views_schemas_on_store(store).map_err(CommitError::Validation)?;
    ViewsPolicy::default()
        .validate_ops_on_store(store, &caller.principal, &ops)
        .map_err(CommitError::Validation)?;
    store.commit_as(caller, preconditions, &ops)
}
