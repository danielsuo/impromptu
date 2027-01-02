//! Standalone, OSS-pure Diff Mode plugin (`pub struct Diff`, `pub struct DiffGraphSchemas`,
//! `pub struct DiffPolicy`, and `impromptu-diff` out-of-process JSON-RPC v1 server,
//! `specs/diff-mode.md`).
//!
//! Depends strictly on `impromptu_core` (using `impromptu_core::state` for Store access). Owns the
//! canonical `schema_version = 1` `DiffProvider` and `ReviewProvider` wire schemas, built-in
//! `patch:` and read-only `jj:` adapters, pure 100%-coverage `ChangeTour` verifier, multi-party
//! review ingestion, pure 7-kind comment re-anchoring, Axiom-2 `DiffGraphSchemas` + fail-closed
//! `DiffPolicy` transition checks (zero `store.commit.before` hooks), and `client_op_id`-idempotent
//! comment-to-task RPCs and tools.

mod browse;
mod command_handlers;
pub mod engine;
pub mod jj;
mod local_io;
pub mod patch;
pub mod plugin;
pub mod policy;
pub mod reanchor;
pub mod refs;
pub mod tour;
pub mod types;

pub use command_handlers::{
    register_diff_command_handlers, DiffCommandRuntime, OP_DIFF_CAPTURE_SNAPSHOT,
    OP_DIFF_COMMENT, OP_DIFF_REVIEW_SUBMIT, OP_DIFF_REVERT, OP_DIFF_SHOW, OP_DIFF_STAGE,
    OP_DIFF_STATUS,
};
pub use browse::{
    OP_DIFF_CHANGES, OP_DIFF_COMMENT_REPLY, OP_DIFF_COMMENT_RESOLVE, OP_DIFF_FILE, OP_DIFF_PROGRESS,
    OP_DIFF_RESULT_PART, OP_DIFF_REVIEW, OP_DIFF_REVIEWS, OP_DIFF_SNAPSHOT, OP_DIFF_SNAPSHOT_CAPTURE, OP_DIFF_SYNC,
    OP_DIFF_TOUR, RESULT_PARTS_KEY,
};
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
    resolve_group_flags, run_plugin_io, run_plugin_io_with_env, run_plugin_io_with_env_and_host,
    run_stdio_plugin, run_stdio_plugin_with_host, Diff, DiffGroupFlags, DiffStoreSlot,
    DIFF_CONSUMED_EVENTS,
};
pub use policy::{
    commit_diff_checked, diff_comment_node_schema, diff_commit_validator, diff_progress_node_schema,
    diff_review_node_schema, diff_snapshot_node_schema, diff_tour_node_schema,
    register_diff_graph_schemas, register_diff_graph_schemas_into, validate_diff_edge_kind,
    DiffGraphSchemas, DiffPolicy, DIFF_EDGE_KINDS, DIFF_NODE_KINDS, DIFF_POLICY_VALIDATOR_NAME,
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
