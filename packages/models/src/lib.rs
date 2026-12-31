//! L1 models substrate: pure catalog/quota/usage wire contracts (`wire`), normalized Store
//! catalog ORM (`models`, `catalog`), branch-local cache-sticky virtual-model router (`router`,
//! `virtual_model`), in-turn tool-less `advisor` consultation tool (`advisor`), decoupled
//! `QuotaGuard` policy (`policy`), and OOP `impromptu-models` server (`oop_bin`).

#![forbid(unsafe_code)]

pub mod advisor;
pub mod auto_mode_judge;
pub mod catalog;
pub mod command_handlers;
mod local_io;
pub mod models;
pub mod oop_bin;
pub mod plugin_model;
pub mod policy;
mod quota_io;
pub mod quota_scope;
pub mod router;
pub mod virtual_model;
pub mod wire;

pub use wire::{CatalogDelta, CatalogHealthEvent, CatalogModelEntry, CATALOG_DELTA_EVENT};
pub use plugin_model::{
    exec_model_for, exec_models, OopModelRouter, PluginModel, PluginModelHandle,
};

pub use advisor::{
    advisor_parameters_schema, advisor_tool_decl, build_advisor_messages,
    build_advisor_messages_with_tools, estimate_messages_tokens, estimate_text_tokens,
    extract_executor_tool_names, run_advisor_consultation, run_advisor_consultation_metered,
    Advisor, AdvisorArgs, AdvisorBudgetSnapshot, AdvisorConfig, AdvisorConsultation,
    AdvisorInvocation, AdvisorLedger, AdvisorUsageEvent, ADVISOR_ROUTE, ADVISOR_TOOL_DESCRIPTION,
    ADVISOR_TOOL_NAME, DEFAULT_ADVISOR_MAX_CALLS_PER_TURN, DEFAULT_ADVISOR_MAX_CONTEXT_TOKENS,
    DEFAULT_ADVISOR_MAX_OUTPUT_TOKENS, DEFAULT_ADVISOR_MAX_TOTAL_TOKENS,
    DEFAULT_ADVISOR_SYSTEM_PROMPT, DEFAULT_ADVISOR_TIMEOUT_MS, EVENT_MODEL_ADVISOR_COMPLETED,
};
pub use auto_mode_judge::ToollessJudgeHandles;
pub use policy::{
    clear_shared_quota_mark, deterministic_quota_jitter_ms, is_content_safety_block_str,
    is_safety_finish_reason, model_swap_event, parse_model_slash_command,
    parse_store_state_node_key, persist_active_model_meta, quota_cleared_event,
    quota_cleared_key, quota_mark_key, read_normalized_store_profiles, read_shared_quota_marks,
    write_shared_quota_mark, ModelCandidates, Models, QuotaBudget, QuotaDecision, QuotaEvalCtx,
    QuotaGuard, QuotaMark, DEFAULT_MAX_QUOTA_COOLDOWN_MS, DEFAULT_MAX_RETRY_AFTER_MS,
    DEFAULT_QUOTA_COOLDOWN_MS, DEFAULT_QUOTA_WAKE_EVENTS, DEFAULT_QUOTA_WAKE_JITTER_MS,
    DEFAULT_WARN_AT_RATIO, EVENT_MODEL_SWAP, EVENT_QUOTA_CLEARED, EVENT_TRACE_QUOTA_COOLDOWN,
    EVENT_TRACE_QUOTA_WARNING, MODELS_NAME, QUOTA_GUARD_NAME, STATE_MODELS_ACTIVE,
    STATE_QUOTA_BUDGET, STATE_QUOTA_CLEARED_GLOB, STATE_QUOTA_CLEARED_PREFIX,
    STATE_QUOTA_MARK_GLOB, STATE_QUOTA_MARK_PREFIX, TAG_QUOTA_STATE,
};
pub use router::{
    last_cross_model_boundary_index, ActiveModelMeta, HedgeConfig, ModelRoute, ModelRouter,
    RouteContext, RouteSelector, RouteStrategy,
};
pub use virtual_model::{
    branch_scope_state_key, decode_scope_segment, encode_scope_segment, fork_branch_virtual_state,
    load_branch_virtual_state, load_declarative_virtual_models, model_fork_event,
    parse_fork_slash_command,
    parse_virtual_model_state_key, resolve_branch_lineage_from_state, save_branch_virtual_state,
    sticky_policy_pins_reason, virtual_model_state_key, ActiveBranchRecord, BranchScope,
    BranchVirtualState, DeclarativeVirtualModel, ResolvedBranchLineage, RouteReason, StickyPolicy,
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
pub use command_handlers::{
    commit_models_and_quota_summary_nodes, commit_models_and_quota_summary_nodes_with_dial,
    commit_models_and_quota_summary_nodes_with_marks,
    commit_models_and_quota_summary_nodes_with_marks_and_dial, extra_models_refresh_backends,
    register_extra_models_refresh_backend, register_models_command_handlers,
    resolve_quota_top_headline, CompositeModelsRefreshBackend, ModelsCommandContext,
    ModelsCommandError, ModelsListHandler, ModelsListParams, ModelsQuotaStatusHandler,
    ModelsQuotaStatusParams, ModelsRefreshBackend, ModelsRefreshBackendOutcome,
    ModelsRefreshHandler, ModelsRefreshParams, ModelsSummaryCommit, ProviderRefreshFailure,
    QuotaTopHeadline, MODELS_CATALOG_SUMMARY_STATE_KEY, MODELS_QUOTA_SUMMARY_STATE_KEY,
    MODELS_QUOTA_TOP_STATE_KEY, OP_MODELS_LIST, OP_MODELS_QUOTA_STATUS, OP_MODELS_REFRESH,
};
pub use models::{
    active_models_snapshot, effective_model_health, ensure_model_tables,
    extract_context_tiers, extract_effective_bucket_keys, has_active_models_for_provider,
    list_active_models, list_registered_model_options,
    model_from_json, model_option_from_json, model_row_matches_target,
    model_row_to_registered_option, model_to_ui_json, pick_default_model, record_model_status,
    status_means_unavailable, upsert_models_for_provider, validate_model_id_syntax,
    CatalogSourceLink, EffectiveModelHealth, Model, ModelContextTier, ModelEndpoint, ModelMeta,
    ModelProbe, RegisteredModelOption, MODEL_OBJECT_KIND,
};
pub use oop_bin::{
    build_models_plugin, build_models_plugin_with_host, run_models_plugin_io,
    run_models_plugin_io_with_host, run_models_plugin_stdio,
};
pub use quota_io::{query_quota_profiles_and_snapshots, telemetry_store};
pub use quota_scope::{
    evaluate_quota_scope, extract_quota_scope_context, payload_has_quota_scope_context,
    resolve_post_call_quota_scope, PersonalCapUsage, QuotaScopeContext, QuotaScopeOutcome,
    DEFAULT_PERSONAL_CAP_WINDOW_MS, STATE_QUOTA_SCOPE_USAGE,
};
pub use wire::{
    canonical_quota_bucket_key, snapshots_from_profile, BillingScope, CapabilityValue,
    DerivationKind, GuardrailAxis, GuardrailAxisKind, GuardrailCompleteness, OverflowPolicy,
    PoolHealthSignals, ProviderQuotaBucket, ProviderQuotaBucketKind, ProviderQuotaReport,
    ProviderQuotaStatus, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaScope, QuotaSnapshot,
    QuotaTabMeta, QuotaWindow, RateAxisLimit, RateLimitSource, SharingScope, UnavailableReason,
    UnmeteredReason, UsageAttribution, COARSE_QUOTA_STALE_AFTER_MS, DEFAULT_QUOTA_STALE_AFTER_MS,
    PROVIDER_QUOTA_META_KEY, PROVIDER_QUOTA_SCHEMA_VERSION, QUOTA_SNAPSHOT_RETENTION_MS,
    QUOTA_TAB_META_KEY, QUOTA_TAB_WIDGET_SLOT_PREFIX,
};

/// Canonical manifest name of the `models` plugin bundle.
pub const PLUGIN_NAME: &str = wire::MODELS_PLUGIN_NAME;
