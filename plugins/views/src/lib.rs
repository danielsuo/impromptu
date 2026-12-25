//! Standalone, OSS-pure Views registry & lifecycle plugin (`pub struct Views`,
//! `pub struct ViewsSchemaProvider`, `pub struct ViewsPolicy`, and `impromptu-views`
//! out-of-process JSON-RPC v1 server, `specs/views.md` M1 & `OD-1(A)`..`OD-7(A)`).
//!
//! Depends strictly on `impromptu_core`, `impromptu_store`, and `impromptu_turn` (zero sibling L2
//! plugin dependencies, zero `ui/` coupling, and zero new `store.commit.before` hooks).

pub mod catalog;
pub mod disk_mirror;
pub mod lifecycle;
pub mod model;
pub mod schema;
pub mod tools;
pub mod validate;

pub use disk_mirror::{
    check_spec_mirror, confined_file_len, export_rel_dir_for_slug, mirror_rel_path_for_slug,
    move_files_to_trash, purge_confined_files, purge_trash_dir, restore_files_from_trash,
    trash_entry_name, trash_rel_dir_for_slug, write_export_archive, write_spec_mirror,
};
pub use lifecycle::{
    class_id_for, now_unix_ms, revision_id_for, ViewsEngine, ViewsError,
};
pub use model::*;
pub use schema::{
    commit_views_checked, is_view_owned_data_node, register_views_graph_schemas,
    register_views_schemas_on_store, validate_views_edge_kind, view_annotation_node_schema,
    view_class_node_schema, view_deletion_journal_node_schema, view_instance_node_schema,
    view_record_node_schema, view_revision_node_schema, view_rollup_node_schema,
    view_saved_filter_node_schema, views_edge_schemas, ViewsPolicy, ViewsSchemaProvider,
    VIEWS_EDGE_KINDS, VIEWS_NODE_KINDS, VIEWS_OWNED_DATA_NODE_KINDS,
};
pub use tools::{
    build_plugin_from_slot, build_views_tools, find_views_bin, plugin_builder,
    resolve_group_flags, run_plugin_io, run_plugin_io_with_env, run_stdio_plugin,
    views_plugin_methods, Views, ViewsGroupFlags, ViewsStoreSlot, VIEWS_CONSUMED_EVENTS,
};
pub use validate::{
    apply_param_migrations, canonical_json_bytes, canonical_spec_sha256, check_param_link_cycles,
    check_view_link_cycles, clamp_tainted_manifest, freeze_read_only_snapshot,
    is_confined_rel_path, is_mutating_capability, is_proto_segment, is_read_only_view_capability,
    is_taint_safe_ui_capability, is_valid_ident, is_valid_page_slug, is_valid_plugin_ident,
    is_valid_slug, is_valid_ui_capability, param_value_matches, parse_param_type,
    validate_and_resolve_param_values, validate_capability_manifest, validate_data_ownership,
    validate_grid, validate_param_migrations, validate_params_schema, validate_placement,
    validate_record_data, validate_rollup_source_query, validate_safe_json_map, validate_slug,
    validate_spec_for_paradigm, validate_split_ratio, validate_standalone_payload,
    validate_tier_deltas, validate_trigger_budget, validate_ui_document, validate_view_spec,
    Collector, SpecValidationMeta,
};

/// Embedded Views manifest and compiled UI bundle (sorted by relative path).
pub const EMBEDDED_UI_ASSETS: &[(&str, &[u8])] = &[
    ("plugin.toml", include_bytes!("../plugin.toml")),
    ("ui/dist/index.js", include_bytes!("../ui/dist/index.js")),
    ("ui/dist/views_api.js", include_bytes!("../ui/dist/views_api.js")),
    ("ui/dist/views_catalog.js", include_bytes!("../ui/dist/views_catalog.js")),
    ("ui/dist/views_dashboard.js", include_bytes!("../ui/dist/views_dashboard.js")),
    ("ui/dist/views_dialogs.js", include_bytes!("../ui/dist/views_dialogs.js")),
    ("ui/dist/views_dom.js", include_bytes!("../ui/dist/views_dom.js")),
    ("ui/dist/views_host.js", include_bytes!("../ui/dist/views_host.js")),
    ("ui/dist/views_inspector.js", include_bytes!("../ui/dist/views_inspector.js")),
    ("ui/dist/views_model.js", include_bytes!("../ui/dist/views_model.js")),
    ("ui/dist/views_types.js", include_bytes!("../ui/dist/views_types.js")),
    ("ui/summary.view.json", include_bytes!("../ui/summary.view.json")),
    ("ui/views.css", include_bytes!("../ui/views.css")),
];
