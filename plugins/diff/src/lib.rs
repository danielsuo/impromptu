//! Standalone, OSS-pure Diff Mode plugin (`pub struct Diff`, `pub struct DiffGraphSchemas`,
//! `pub struct DiffPolicy`, and `impromptu-diff` out-of-process JSON-RPC v1 server,
//! `specs/diff-mode.md`).
//!
//! Depends strictly on `impromptu_core`, `impromptu_store`, and `impromptu_turn`. Owns the
//! canonical `schema_version = 1` `DiffProvider` and `ReviewProvider` wire schemas, built-in
//! `patch:` and read-only `jj:` adapters, pure 100%-coverage `ChangeTour` verifier, multi-party
//! review ingestion, pure 7-kind comment re-anchoring, Axiom-2 `DiffGraphSchemas` + fail-closed
//! `DiffPolicy` transition checks (zero `store.commit.before` hooks), and `client_op_id`-idempotent
//! comment-to-task RPCs and tools.

pub mod engine;
pub mod jj;
pub mod patch;
pub mod plugin;
pub mod policy;
pub mod reanchor;
pub mod refs;
pub mod tour;
pub mod types;

pub use engine::{sanitize_await_targets, DiffEngine, DiffError};
pub use jj::{jj_provider_caps, jj_provider_describe, JjAdapter};
pub use patch::{
    annotate_intraline_spans, compute_intraline_pair, load_patch_bytes_from_store,
    parse_patch_change, parse_unified_diff_with_meta, patch_provider_caps, patch_provider_describe,
    read_verified_blob, slice_file_diff, split_format_patch_series, FormatPatchHeader, ParseLimits,
    ParsedChange, UnifiedDiffMeta,
};
pub use plugin::{
    build_diff_tools, build_plugin_from_slot, diff_plugin_methods, find_diff_bin, plugin_builder,
    resolve_group_flags, run_plugin_io, run_plugin_io_with_env, run_stdio_plugin, Diff,
    DiffGroupFlags, DiffStoreSlot, DIFF_CONSUMED_EVENTS,
};
pub use policy::{
    commit_diff_checked, diff_comment_node_schema, diff_progress_node_schema,
    diff_review_node_schema, diff_snapshot_node_schema, diff_tour_node_schema,
    register_diff_graph_schemas, register_diff_schemas_on_store, validate_diff_edge_kind,
    DiffGraphSchemas, DiffPolicy, DIFF_EDGE_KINDS, DIFF_NODE_KINDS,
};
pub use reanchor::{
    anchor_paths, degrade_anchor_for_publish, reanchor_comment, validate_and_normalize_anchor,
};
pub use refs::{
    build_provider_route_table, cap_diff_line, classify_file_category, compute_change_key,
    compute_hunk_id, compute_snapshot_hash, compute_snapshot_stats, external_comment_node_id,
    file_only_reviewed_hash, fresh_local_comment_id, has_generated_header, hunk_reviewed_hash,
    is_generated_frontend_output, is_safe_inline_image_path, language_for_path, mime_for_path,
    now_unix_ms, progress_node_id, review_node_id, sha256_hex, sha256_prefix_hex, snapshot_node_id,
    tour_node_id, truncate_line_utf8, validate_adapter_slug, validate_change_key,
    validate_jj_locator, validate_provider_id, validate_rel_path, validate_rev_spec,
    validate_sha256_hex, validate_workspace_id, ChangeRef, ChangeScheme,
};
pub use tour::{
    build_deterministic_tour, carry_over_tour, normalize_and_verify_tour,
    owning_slice_for_file_only, owning_slice_for_hunk, synthesize_tour_zero_tools,
    DEFAULT_SYNTHESIS_PROMPT_BUDGET_BYTES, GENERATOR_DETERMINISTIC, GENERATOR_HYBRID,
    GENERATOR_SYNTHESIZED, SLICE_ID_MECHANICAL, SLICE_ID_REMAINING, TITLE_MECHANICAL,
    TITLE_REMAINING,
};
pub use types::*;

/// Embedded Diff Mode manifest and compiled UI bundle (sorted by relative path).
pub const EMBEDDED_UI_ASSETS: &[(&str, &[u8])] = &[
    ("plugin.toml", include_bytes!("../plugin.toml")),
    ("ui/diff.css", include_bytes!("../ui/diff.css")),
    ("ui/dist/diff_api.js", include_bytes!("../ui/dist/diff_api.js")),
    ("ui/dist/diff_app.js", include_bytes!("../ui/dist/diff_app.js")),
    ("ui/dist/diff_dom.js", include_bytes!("../ui/dist/diff_dom.js")),
    ("ui/dist/diff_media_render.js", include_bytes!("../ui/dist/diff_media_render.js")),
    ("ui/dist/diff_model.js", include_bytes!("../ui/dist/diff_model.js")),
    ("ui/dist/diff_panes_render.js", include_bytes!("../ui/dist/diff_panes_render.js")),
    ("ui/dist/diff_render.js", include_bytes!("../ui/dist/diff_render.js")),
    ("ui/dist/diff_review_render.js", include_bytes!("../ui/dist/diff_review_render.js")),
    ("ui/dist/diff_types.js", include_bytes!("../ui/dist/diff_types.js")),
    ("ui/dist/index.js", include_bytes!("../ui/dist/index.js")),
];
