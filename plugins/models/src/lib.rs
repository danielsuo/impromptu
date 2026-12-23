//! Consolidated OSS model providers (`models` + `gemini`), normalized Store catalog/quota ORM
//! (`models`, `quota`, `catalog`), branch-local cache-sticky virtual-model router (`router`,
//! `virtual_model`), in-turn tool-less `advisor` consultation tool (`advisor`), decoupled
//! `QuotaGuard` policy (`policy`), and OOP `impromptu-models` server (`oop_bin`).

pub mod advisor;
pub mod auto_mode_judge;
pub mod catalog;
pub mod catalog_rpc;
pub mod gemini;
pub mod models;
pub mod oop_bin;
pub mod plugin_model;
pub mod policy;
pub mod quota;
pub mod router;
pub mod virtual_model;

pub use catalog_rpc::{
    CatalogBucketEntry, CatalogDelta, CatalogHealthEvent, CatalogModelEntry,
};
pub use plugin_model::{
    exec_model_for, exec_models, reload_model_for, OopModelRouter, PluginModel,
};

pub use gemini::{
    discover_gemini_models, gemini_config_schema, gemini_discover_tool_decl, gemini_model_decl,
    load_gemini_config_from_path, load_gemini_config_from_root, validate_gemini_config,
    DiscoveredGeminiModel, Gemini, GeminiConfig, GeminiDiscoverArgs, GeminiDiscoveryReport,
    GeminiError, GeminiGroupConfig, GeminiModel, GeminiModelPricing, GeminiQuotaHint,
    GeminiRetryConfig, GeminiRuntime, GeminiUsage, GeminiUsageEvent, GEMINI_NAME,
};

pub use advisor::{
    advisor_parameters_schema, advisor_tool_decl, build_advisor_messages,
    build_advisor_messages_with_tools, estimate_messages_tokens, estimate_text_tokens,
    extract_executor_tool_names, run_advisor_consultation, Advisor, AdvisorArgs,
    AdvisorBudgetSnapshot, AdvisorConfig, AdvisorInvocation, AdvisorLedger,
    ADVISOR_TOOL_DESCRIPTION, ADVISOR_TOOL_NAME, DEFAULT_ADVISOR_MAX_CALLS_PER_TURN,
    DEFAULT_ADVISOR_MAX_CONTEXT_TOKENS, DEFAULT_ADVISOR_MAX_OUTPUT_TOKENS,
    DEFAULT_ADVISOR_MAX_TOTAL_TOKENS, DEFAULT_ADVISOR_SYSTEM_PROMPT, DEFAULT_ADVISOR_TIMEOUT_MS,
};
pub use auto_mode_judge::ToollessJudgeHandles;
pub use policy::{
    clear_shared_quota_mark, deterministic_quota_jitter_ms, is_content_safety_block_str,
    is_safety_finish_reason, model_swap_event, parse_model_slash_command,
    parse_store_state_node_key, persist_active_model_meta, quota_cleared_event,
    quota_cleared_key, quota_mark_key, read_normalized_store_buckets, read_shared_quota_marks,
    write_shared_quota_mark, ModelCandidates, Models, QuotaBudget, QuotaDecision, QuotaGuard,
    QuotaMark, DEFAULT_MAX_QUOTA_COOLDOWN_MS, DEFAULT_MAX_RETRY_AFTER_MS,
    DEFAULT_QUOTA_COOLDOWN_MS, DEFAULT_QUOTA_WAKE_EVENTS, DEFAULT_QUOTA_WAKE_JITTER_MS,
    DEFAULT_WARN_AT_RATIO, EVENT_MODEL_SWAP, EVENT_QUOTA_CLEARED, EVENT_TRACE_QUOTA_COOLDOWN,
    EVENT_TRACE_QUOTA_WARNING, MODELS_NAME, QUOTA_GUARD_NAME, STATE_MODELS_ACTIVE,
    STATE_QUOTA_BUDGET, STATE_QUOTA_CLEARED_GLOB, STATE_QUOTA_CLEARED_PREFIX,
    STATE_QUOTA_MARK_GLOB, STATE_QUOTA_MARK_PREFIX,
};
pub use router::{
    last_cross_model_boundary_index, ActiveModelMeta, HedgeConfig, ModelRoute, ModelRouter,
    RouteContext, RouteSelector, RouteStrategy,
};
pub use virtual_model::{
    decode_scope_segment, encode_scope_segment, fork_branch_virtual_state,
    load_branch_virtual_state, model_fork_event, parse_fork_slash_command,
    parse_virtual_model_state_key, resolve_branch_lineage_from_state, save_branch_virtual_state,
    virtual_model_state_key, ActiveBranchRecord, BranchScope, BranchVirtualState,
    DeclarativeVirtualModel, ResolvedBranchLineage, RouteReason, StickyPolicy,
    VirtualModelResolver, VirtualModelSpec, VirtualModelState, VirtualResolution,
    VirtualResolveInput, DEFAULT_BRANCH_ID, DEFAULT_SESSION_ID, EVENT_MODEL_FORK,
    STATE_MODELS_BRANCH, STATE_MODELS_VIRTUAL_GLOB, STATE_MODELS_VIRTUAL_NS,
    STATE_MODELS_VIRTUAL_PREFIX, STATE_TAPE_META,
};

pub use catalog::{
    apply_catalog_delta, apply_catalog_delta_value, apply_discovery_payload, emit_quota_updated,
    record_completion_err, record_completion_ok, CatalogApplyStats, MODELS_REFRESH_EVENT,
    QUOTA_EVENT_TARGET, QUOTA_REFRESH_FAILED_EVENT, QUOTA_REFRESH_STARTED_EVENT,
    QUOTA_UPDATED_EVENT, USAGE_META_KEY,
};
pub use models::{
    active_models_snapshot, effective_model_health, ensure_model_tables,
    extract_context_tiers, extract_effective_bucket_keys, has_active_models_for_provider,
    list_active_models, list_registered_model_options,
    model_from_json, model_option_from_json, model_row_matches_target,
    model_row_to_registered_option, model_to_ui_json, pick_default_model, record_model_status,
    status_means_unavailable, upsert_models_for_provider, validate_model_id_syntax,
    CatalogSourceLink, EffectiveModelHealth, Model, ModelContextTier, RegisteredModelOption,
    MODEL_OBJECT_KIND,
};
pub use oop_bin::{
    build_models_plugin, build_models_plugin_with_gemini, run_models_plugin_io,
    run_models_plugin_io_with_gemini, run_models_plugin_stdio,
};
pub use quota::{
    append_quota_sample, compute_burn_pct_per_hr_1h, ensure_quota_tables, list_quota_buckets,
    migrate_legacy_quota_from_primary, prune_quota_samples, query_quota_history, telemetry_store,
    upsert_quota_bucket, BucketBurnState, GuardrailDim, GuardrailHealth, GuardrailSeriesPoint,
    ModelEndpoint, ModelMeta, ModelProbe, QuotaBucket, QuotaBucketMeta, QuotaDialSignal,
    QuotaGuardrail, QuotaGuardrailDims, QuotaMetric5m, QuotaPoolKind, QuotaRegime, QuotaSample,
    QuotaSharingScope, QuotaSourceLink, QuotaWindow, SlotWindowSummary,
    COARSE_QUOTA_STALE_AFTER_MS, DEFAULT_QUOTA_STALE_AFTER_MS, MAX_QUOTA_QUERY_LIMIT,
    MAX_QUOTA_SAMPLES_PER_BUCKET, QUOTA_BUCKET_META_KEYS, QUOTA_BURN_WINDOW_LABEL,
    QUOTA_BURN_WINDOW_MS, QUOTA_DIAL_DEFAULT_MODE, QUOTA_SAMPLE_RETENTION_MS,
    TRAILING_5M_WINDOW_MS,
};
pub mod store {
    pub use crate::models::*;
    pub use crate::quota::*;
    pub use impromptu_store::*;
}

/// Canonical manifest name of the `models` plugin bundle.
pub const PLUGIN_NAME: &str = "models";

/// Compile-time embedded v2 UI assets (`rel_path`, `bytes`) served from
/// `/plugin-assets/models/<sha16>/*` when running a standalone `imp` binary without an
/// on-disk `plugins/models/` tree.
pub const EMBEDDED_UI_ASSETS: &[(&str, &[u8])] = &[
    ("plugin.toml", include_bytes!("../plugin.toml")),
    ("ui/dist/index.js", include_bytes!("../ui/dist/index.js")),
    ("ui/dist/quota.js", include_bytes!("../ui/dist/quota.js")),
    ("ui/dist/quota_drawer.js", include_bytes!("../ui/dist/quota_drawer.js")),
    ("ui/dist/quota_endpoints.js", include_bytes!("../ui/dist/quota_endpoints.js")),
    ("ui/dist/quota_guardrails.js", include_bytes!("../ui/dist/quota_guardrails.js")),
    ("ui/dist/quota_model.js", include_bytes!("../ui/dist/quota_model.js")),
    ("ui/dist/quota_pill.js", include_bytes!("../ui/dist/quota_pill.js")),
    ("ui/dist/quota_query.js", include_bytes!("../ui/dist/quota_query.js")),
    ("ui/dist/quota_schema.js", include_bytes!("../ui/dist/quota_schema.js")),
    ("ui/dist/quota_slots.js", include_bytes!("../ui/dist/quota_slots.js")),
    ("ui/quota.css", include_bytes!("../ui/quota.css")),
];

/// Returns compile-time embedded v2 UI assets for `plugins/models`.
pub const fn embedded_ui_assets() -> &'static [(&'static str, &'static [u8])] {
    EMBEDDED_UI_ASSETS
}
