//! OSS-pure `flywheel` plugin (`impromptu-flywheel`, in-process + OOP) owning Impromptu's
//! declarative `[flywheel]` config schema, fail-closed `LandingGate` (`store.commit.before`),
//! automatic & on-demand `WorkspaceCleaner` (`store.commit.after` + `flywheel_cleanup` tool +
//! `flywheel/cleanup` RPC), and bundled Impromptu development skills.

pub mod capture;
pub mod channel;
mod child;
pub mod cleanup;
pub mod cli;
mod command_handlers;
pub mod config;
pub mod control;
pub mod coordination_health;
pub mod cycle_time_health;
pub mod diff_stat;
pub mod ecosystem_audit;
pub mod efficiency;
pub mod executor;
pub mod feature_map;
mod fs_io;
pub mod health;
pub mod health_findings;
pub mod landing_gate;
mod leak_guard;
pub mod lkg;
pub mod media_rpc;
pub mod merge_train;
pub mod oss;
pub mod pipeline;
pub mod pre_promote;
pub mod prewarm;
pub mod promote_train;
pub mod proof_receipt;
pub mod pure_store;
pub mod shift_left;
pub mod source;
pub mod stage;
pub mod tree_digest;
pub mod triage;
mod triage_context;
pub mod triage_hot;
pub mod ui_assets;
pub mod ui_fast;
pub mod ui_lane;
pub mod ui_latency_health;
pub mod ui_overlay;
pub mod unpark_guard;

pub use channel::{
    build_cleanup_reply_commit, cleanup_reply_message_id, flywheel_channel_node_body,
    flywheel_channel_node_tags, sync_store_channel, task_root_message_id, ChannelPopulator,
    ChannelSyncReport, ChannelSyncReq, CHANNEL_GROUP_NAME, FLYWHEEL_CHANNEL,
    FLYWHEEL_CHANNEL_DESCRIPTION, FLYWHEEL_CHANNEL_LABEL, FLYWHEEL_CHANNEL_NODE_ID,
    FLYWHEEL_CHANNEL_ORDER, FLYWHEEL_CHANNEL_TAG, METHOD_FLYWHEEL_CHANNEL_SYNC,
    TAG_FLYWHEEL_TASK_ROOT, TAG_PLUGIN_CHANNEL,
};

pub use cleanup::{
    run_store_cleanup, CleanupReport, CleanupReq, PreservedEntry, WorkspaceCleaner,
    CLEANUP_GROUP_NAME, EVENT_TRACE_CLEANUP,
};
pub use command_handlers::{
    actuate_flywheel_decision, register_flywheel_after_commit,
    register_flywheel_after_commit_with_runtime, register_flywheel_command_handlers,
    FlywheelCommandRuntime, FlywheelControlHandler, FlywheelDecisionActuation,
    FlywheelDecisionAfterCommitHandler, FlywheelHealthRunHandler, FlywheelStatusHandler,
    FlywheelTriageHandler, HANDLER_FLYWHEEL_DECISION_ACTUATOR, OP_FLYWHEEL_CONTROL,
    OP_FLYWHEEL_HEALTH_RUN, OP_FLYWHEEL_STATUS, OP_FLYWHEEL_TRIAGE,
};
pub use config::{
    extract_flywheel_layers_from_root, normalize_instance_owner_principal, paths_alias_or_nest,
    resolve_stack_layer_config_paths, sanitize_slug, CleanupConfig, FlywheelConfig,
    FlywheelExecutorConfig, FlywheelSourceConfig, HealthConfig, HealthGateMode, HealthSuiteConfig,
    HealthSuiteKind, LandingConfig, PromotionConfig, ResolvedExecutorSummary,
    ResolvedSourceSummary, ShiftLeftConfig, TriageMode, TriageModeKind, UiFastLaneMode,
    VerifyConfig, WorkspaceFlywheelConfig, WorkspaceMode, DEFAULT_FEEDBACK_SOURCE_ID,
    DEFAULT_HEALTH_HISTORY_LIMIT, DEFAULT_HEALTH_RATCHET_WARN_PCT, DEFAULT_IMPROMPTU_EXECUTOR_ID,
    DEFAULT_REQUIRED_APPROVALS, DEFAULT_SHIFT_LEFT_COOLDOWN_MS, DEFAULT_SHIFT_LEFT_MIN_OCCURRENCES,
    DEFAULT_SHIFT_LEFT_WINDOW_MS, DEFAULT_STALE_TTL_SECS, DEFAULT_TMP_GRACE_SECS,
    DEFAULT_TMP_PREFIXES, ROOT_STACK_LAYER_LABEL, SOURCE_KIND_FEATURE_MAP, SOURCE_KIND_SELF,
    SOURCE_KIND_STORE_CHANNEL, SUPPORTED_SOURCE_KINDS,
};
pub(crate) use executor::scrub_flywheel_child_env;
pub use executor::{build_executor, CommandExecutor, FlywheelExecutor, ImpromptuExecutor};
pub use coordination_health::{
    coordination_axioms_suite_config, evaluate_coordination_axioms,
    is_builtin_coordination_axioms_cmd, CoordinationAuditOptions, BUILTIN_COORDINATION_AXIOMS_CMD,
    COORDINATION_AXIOMS_KIND, COORDINATION_AXIOMS_SUITE_ID, DEFAULT_MAX_BEFORE_COMMIT_HOOKS,
    DEFAULT_MAX_EDGE_SCAN, DEFAULT_MAX_ROLE_PROMPT_TOKENS, DEFAULT_MAX_TASK_SCAN,
    RULE_BEFORE_COMMIT_CAP, RULE_DAG_PROSE_ONLY_BLOCKER, RULE_DUPLICATE_TOML_NAMESPACE,
    RULE_GRAPH_LEGACY_EDGE, RULE_GRAPH_UNTYPED_EDGE, RULE_ROLE_PROMPT_BUDGET,
    RULE_SKILL_STALE_RULE,
};
pub use cycle_time_health::{
    cycle_time_health_suite_config, evaluate_cycle_time_health, evaluate_cycle_time_sample,
    evaluate_cycle_time_sqlite_path, is_builtin_cycle_time_health_cmd, CycleTimeAuditOptions,
    CycleTimeSample, HungTurnRecord, BUILTIN_CYCLE_TIME_HEALTH_CMD, CYCLE_TIME_HEALTH_KIND,
    CYCLE_TIME_HEALTH_SUITE_ID,
};
pub use ui_latency_health::{
    evaluate_ui_latency_health, evaluate_ui_latency_probe, is_builtin_ui_latency_health_cmd,
    is_readonly_api_request, run_ui_latency_probe, ui_latency_health_suite_config,
    UiLatencyAuditOptions, UiLatencyProbeResult, UiLoadSample, UiViewTransitionSample,
    BUILTIN_UI_LATENCY_HEALTH_CMD, UI_LATENCY_HEALTH_KIND, UI_LATENCY_HEALTH_SUITE_ID,
};

/// Idempotently registers all `packages/flywheel` node and edge schemas (`flywheel_binding`,
/// `shift_left_state`, `flywheel_health_snapshot`, media pipeline kinds, and `flywheel_binding` /
/// `member_of` / `addresses` edges) onto `reg` (zero extra commit hooks).
pub fn register_flywheel_graph_schemas(
    reg: &mut impromptu_core::state::GraphSchemaRegistry,
) -> Result<(), String> {
    use impromptu_core::state::{EdgeKind, EdgeSchema, NodeKind, NodeSchema};
    for kind in [
        triage::FLYWHEEL_BINDING_TAG,
        shift_left::SHIFT_LEFT_STATE_TAG,
        health::FLYWHEEL_HEALTH_SNAPSHOT_TAG,
        ecosystem_audit::FLYWHEEL_ECOSYSTEM_WATERMARK_TAG,
        ecosystem_audit::FLYWHEEL_ECOSYSTEM_FINDING_TAG,
        media_rpc::KIND_MEDIA_CURSOR,
        media_rpc::KIND_MEDIA_ITEM,
        media_rpc::KIND_MEDIA_CLUSTER,
        media_rpc::KIND_MEDIA_PROPOSAL,
        media_rpc::KIND_MEDIA_BUDGET,
        media_rpc::KIND_MEDIA_CALIBRATION,
    ] {
        let schema = NodeSchema::new(NodeKind::new(kind)?);
        if reg.node_schema(kind).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    let receipt_schema = pure_store::landing_receipt_node_schema()?;
    if reg
        .node_schema(pure_store::FLYWHEEL_LANDING_RECEIPT_TAG)
        .is_none_or(|cur| cur != &receipt_schema)
    {
        reg.register_node(receipt_schema)?;
    }
    let edges = [
        EdgeSchema::new(
            EdgeKind::new(triage::FLYWHEEL_BINDING_TAG)?,
            [NodeKind::new(triage::FLYWHEEL_BINDING_TAG)?],
            [NodeKind::new("task")?],
        ),
        EdgeSchema::new(
            EdgeKind::new(media_rpc::EDGE_MEMBER_OF)?,
            [NodeKind::new(media_rpc::KIND_MEDIA_ITEM)?],
            [NodeKind::new(media_rpc::KIND_MEDIA_CLUSTER)?],
        ),
        EdgeSchema::any(EdgeKind::new("addresses")?),
        // Co-register identical canonical lifecycle edge schemas (conflict-free with
        // `packages/{services,tasks,swarm,diff}`).
        EdgeSchema::any(EdgeKind::new(triage::EDGE_KIND_SUPERSEDED_BY)?),
        EdgeSchema::new(
            EdgeKind::new(triage::EDGE_KIND_RESOLVES)?,
            [
                NodeKind::new("inbox")?,
                NodeKind::new("task")?,
                NodeKind::new("message")?,
                NodeKind::new("cos.draft")?,
            ],
            [
                NodeKind::new("inbox")?,
                NodeKind::new("message")?,
                NodeKind::new("task")?,
                NodeKind::new(triage::FLYWHEEL_BINDING_TAG)?,
                NodeKind::new("cos.draft")?,
                NodeKind::new("cos.commitment")?,
            ],
        ),
    ];
    for schema in edges {
        if reg.edge_schema(schema.kind.as_str()).is_none_or(|cur| cur != &schema) {
            reg.register_edge(schema)?;
        }
    }
    Ok(())
}

/// Registers `packages/flywheel` graph schemas into any [`impromptu_core::state::GraphSchemaSink`].
pub fn register_flywheel_schemas_into(
    sink: &mut dyn impromptu_core::state::GraphSchemaSink,
) -> Result<(), String> {
    let mut reg = impromptu_core::state::GraphSchemaRegistry::default();
    register_flywheel_graph_schemas(&mut reg)?;
    for schema in reg.node_schemas() {
        sink.register_node(schema.clone())?;
    }
    for schema in reg.edge_schemas() {
        sink.register_edge(schema.clone())?;
    }
    Ok(())
}

pub use ecosystem_audit::{
    default_ecosystem_sources, ecosystem_audit_suite_config, ecosystem_finding_node_id,
    ecosystem_watermark_node_id, is_builtin_ecosystem_audit_cmd, is_ecosystem_interval_due,
    load_ecosystem_findings, load_ecosystem_watermark, run_ecosystem_audit,
    run_ecosystem_audit_with_fetcher, EcosystemAuditConfig, EcosystemAuditOptions, EcosystemError,
    EcosystemFeedFetcher, EcosystemFeedFormat, EcosystemFetchPolicy, EcosystemFetchRequest,
    EcosystemFetchResponse, EcosystemFinding, EcosystemFindingStatus, EcosystemSourceConfig,
    EcosystemSourceDiagnostic, EcosystemSweepMode, EcosystemSweepReport, EcosystemWatermark,
    SafeEcosystemHttp, BUILTIN_ECOSYSTEM_AUDIT_CMD, ECOSYSTEM_AUDIT_KIND, ECOSYSTEM_AUDIT_SUITE_ID,
    FLYWHEEL_ECOSYSTEM_FINDING_PREFIX, FLYWHEEL_ECOSYSTEM_FINDING_TAG,
    FLYWHEEL_ECOSYSTEM_WATERMARK_PREFIX, FLYWHEEL_ECOSYSTEM_WATERMARK_TAG,
    RULE_ECOSYSTEM_NEW_PROJECT, RULE_ECOSYSTEM_NEW_RELEASE, RULE_ECOSYSTEM_SOURCE_ERROR,
};
pub use feature_map::{
    audit_loaded_feature_map, feature_map_dedup_key, feature_map_item_id,
    is_builtin_feature_map_audit_cmd, is_feature_map_binding, load_and_audit_feature_map,
    load_feature_map, parse_feature_map_str, reconcile_feature_map_bindings, run_feature_map_sweep,
    validate_feature_map, FeatureCategory, FeatureEntry, FeatureGapKind, FeatureMapAuditOptions,
    FeatureMapAuditReport, FeatureMapCounts, FeatureMapFinding, FeatureMapManifest,
    FeatureMapReconcileOutcome, FeatureMapSource, FeatureMapSweepOptions, FeatureMapSweepReport,
    FeatureStatus, FeatureSurface, FeatureTestLayers, FeatureTier, LoadedFeatureEntry,
    TestLayerSpec, BUILTIN_FEATURE_MAP_AUDIT_CMD, DEFAULT_FEATURE_MAP_MANIFEST,
    DEFAULT_FEATURE_MAP_SOURCE_ID, FEATURE_MAP_AUDIT_KIND, FEATURE_MAP_AUDIT_SUITE_ID,
    FEATURE_MAP_AUTHOR, FEATURE_MAP_ITEM_KIND, FEATURE_MAP_SCHEMA_VERSION, MAX_FEATURE_MAP_BYTES,
    META_FEATURE_MAP_RESOLVED,
};
pub use efficiency::{
    evaluate_runtime_efficiency, is_builtin_runtime_efficiency_cmd, render_efficiency_text,
    EfficiencyAuditOptions, BUILTIN_RUNTIME_EFFICIENCY_CMD, DEFAULT_EFFICIENCY_WINDOW_HOURS,
    DEFAULT_MIN_CALL_SAMPLES, DEFAULT_MIN_TASK_SAMPLES, RUNTIME_EFFICIENCY_KIND,
    RUNTIME_EFFICIENCY_SUITE_ID,
};
pub use health::{
    classify_metric, cron_cadence_interval_ms, cron_matches_utc_minute, evaluate_ratchet,
    evaluate_suite_freshness, infer_baseline_capped, load_health_snapshots, metric_has_goal_gap,
    next_cron_fire_after_ms, parse_health_report_json, query_health_status,
    record_promotion_health_relevance, resolve_promoted_fix_health_suites,
    run_blocking_health_gates, run_health_suites, suite_has_ratchet, suite_matches_paths,
    validate_cron_expr, ActiveViolationState, FlywheelHealthSnapshot, HealthDisplayStatus,
    HealthFreshnessState, HealthHistoryPoint, HealthMetric, HealthMetricCheckState, HealthReport,
    HealthRunReport, HealthRunReq, HealthRunTrigger, HealthSeverity, HealthStatus,
    HealthStatusReport, HealthSuiteCounts, HealthSuiteFreshness, HealthSuiteRunResult,
    HealthSuiteStatus, HealthViolation, MetricDirection, PendingPostFixRecheck,
    PostFixRecheckScheduler, SuiteExecOutcome, SuiteFreshnessInput,
    BLOCKING_HEALTH_GATE_TIMEOUT_SECS, DEFAULT_HEALTH_CHECK_TIMEOUT_SECS,
    EVENT_TRACE_FLYWHEEL_HEALTH, FLYWHEEL_HEALTH_SNAPSHOT_PREFIX, FLYWHEEL_HEALTH_SNAPSHOT_TAG,
    MAX_CONCURRENT_POST_FIX_RECHECKS, METHOD_FLYWHEEL_HEALTH_RUN, METHOD_FLYWHEEL_HEALTH_STATUS,
    MIN_CRON_FRESHNESS_BUDGET_MS, PATH_FRESHNESS_GRACE_MS, POST_FIX_RECHECK_DEBOUNCE_MS,
    TOOL_FLYWHEEL_HEALTH_RUN, TOOL_FLYWHEEL_HEALTH_STATUS,
};
pub use landing_gate::{LandingGate, EVENT_TRACE_LANDING_BLOCKED, LANDING_GATE_NAME};
pub use media_rpc::{
    AudioPolicy, AudioProvider, IssueGranularity, MediaAudioConfig, MediaBriefConfig,
    MediaBudgetConfig, MediaConfig, MediaFeedConfig, MediaFeedbackReq, MediaIngestReq,
    MediaPollReq, MediaPromoteReq, MediaSinkMode, MediaSourceKind, RejectionReason,
    MEDIA_BIN_NAME, MEDIA_GROUP_NAME, MEDIA_PLUGIN_NAME, METHOD_FLYWHEEL_MEDIA_FEEDBACK,
    METHOD_FLYWHEEL_MEDIA_INGEST, METHOD_FLYWHEEL_MEDIA_POLL, METHOD_FLYWHEEL_MEDIA_PROMOTE,
    METHOD_FLYWHEEL_MEDIA_STATUS, TOOL_FLYWHEEL_MEDIA_FEEDBACK, TOOL_FLYWHEEL_MEDIA_INGEST,
    TOOL_FLYWHEEL_MEDIA_POLL, TOOL_FLYWHEEL_MEDIA_STATUS,
};
pub use merge_train::{
    resolve_protected_root_overrides, ActivePrepState, ActivePromoteBatch, BaselineRedDiagnostic,
    CandidatePrepOutcome, HeadRebaseOutcome, IntegrationPrepReceipt, IntegrationWorkspaceOps,
    MergeTrainCoordinator, ProtectedRootOverrides, ShellIntegrationWorkspaceOps,
    StackCandidateOutcome, VerifyStackOutcome, ACTION_MERGE_TRAIN_BASELINE_RED,
    ACTION_MERGE_TRAIN_DEFERRED, ACTION_MERGE_TRAIN_FAILED, ACTION_MERGE_TRAIN_SHRUNK,
    ACTION_STALE_PREP_RECOVERED, ENV_OWNER_APPROVED_CORE, ENV_OWNER_APPROVED_IMP,
    EVENT_BATCH_ASSEMBLED, EVENT_BATCH_PEELED, EVENT_BATCH_PROMOTED, EVENT_BATCH_SUBMITTED,
    EVENT_BATCH_VERIFIED, PROTECTED_ROOT_APPROVALS_NODE_ID, REASON_BASELINE_RED,
    REASON_PREP_LEASE_EXPIRED, REASON_PREP_OWNER_DEAD, REASON_TEMPFAIL, REASON_VERIFY_TIMEOUT,
};
pub use pipeline::{
    build_configured_executors, FlywheelPipeline, FlywheelSyncReport, SyncSourcesReq,
    METHOD_FLYWHEEL_SYNC_SOURCES,
};
pub use pre_promote::{
    collect_live_active_agents, drain_pre_promote, is_live_active_agent, PrePromoteAckEvent,
    PrePromoteAckStatus, PrePromoteDrainOutcome, PrePromoteDrainReport, PrePromoteDrainRequest,
    PrePromoteEvent, ACTION_PRE_PROMOTE_DRAIN_COMPLETE, DEFAULT_PRE_PROMOTE_POLL_INTERVAL,
    EVENT_PRE_PROMOTE, EVENT_PRE_PROMOTE_ACK, PRE_PROMOTE_ACK_NODE, PRE_PROMOTE_DRAIN_NODE,
    PRE_PROMOTE_SCHEMA_VERSION, TARGET_PRE_PROMOTE_ACK, TARGET_PRE_PROMOTE_DRAIN,
};
pub use promote_train::{
    check_touched_doc_hygiene, classify_batch_tier, classify_presubmit_scope,
    compute_max_binary_cl, effective_min_binary_rev, extract_task_scopes, scopes_overlap,
    BatchTier, CmdPromoteRunner, CmdSubmitRunner, DiffRangeResult, MergeTrainState,
    PreSubmitCheckScope, PromoteCmdError, PromoteRunner, PromoteStepOutcome, PromoteTier,
    PromoteTrain, PromoteTrainState, PromoterStagingLayout, SubmitOutcome, SubmitRunReport,
    SubmitRunner, DEFAULT_PRESUBMIT_CHECK_TIMEOUT_SECS, EVENT_TASK_PROMOTED,
    EVENT_TRACE_PROMOTE_TRAIN, MAX_MERGE_TRAIN_BACKOFF_MS, PROMOTER_BIN_DIR_NAME,
    PROMOTER_DEPLOY_LOCK_FILENAME, PROMOTER_STAGE_DIR_NAME, PROMOTER_UI_ASSETS_DIR_NAME,
    PROMOTER_VERIFIED_STAMP_FILENAME, STATE_MERGE_TRAIN_KEY, STATE_PROMOTE_TRAIN_KEY,
};
pub use pure_store::{
    apply_pure_store_env, build_landing_receipt_put_op, check_landing_receipt_state,
    landing_receipt_node_id, landing_receipt_node_schema, parse_pure_store_env,
    validate_receipt_writers, LandingReceiptValidator, LandingVerificationReceipt,
    ENV_FLYWHEEL_PURE_STORE, FLYWHEEL_LANDING_RECEIPT_PREFIX, FLYWHEEL_LANDING_RECEIPT_TAG,
    LANDING_RECEIPT_SCHEMA_VERSION, LANDING_RECEIPT_VALIDATOR_NAME,
};
pub use unpark_guard::{
    validate_task_unpark_ops, TaskUnparkValidator, GUARDED_TASK_UNPARK_FIELDS,
    TASK_UNPARK_VALIDATOR_NAME,
};
pub use proof_receipt::{
    CheckRunRecord, CheckSpec, CheckSuiteSpec, PendingProofRun, ProofBeginOutcome,
    ProofCachePolicy, ProofLookup, ProofPruneReport, ProofReceipt as VerifyProofReceipt,
    ProofReceiptStore, ProofRejectReason, ProofRequirement, ProofRunOutcome, SkippedCheck,
    TapeSeqRange, ToolEnvDigest, ToolEnvSpec, WorkspaceProofTarget,
    DEFAULT_PROOF_RECEIPT_MAX_AGE_SECS, ENV_PROOF_CACHE_DIR, ENV_PROOF_MAX_AGE_SECS,
    MAX_PROOF_RECEIPT_BYTES, MAX_PROOF_RECEIPT_CLOCK_SKEW_SECS, MAX_PROOF_RECEIPT_MAX_AGE_SECS,
    PROOF_RECEIPTS_DIR_NAME, PROOF_RECEIPT_SCHEMA_VERSION,
};
pub use shift_left::{
    query_shift_left_status, shift_left_now_ms, ShiftLeftEntry, ShiftLeftLedger,
    ShiftLeftOccurrence, ShiftLeftProposal, ShiftLeftSignal, ShiftLeftSourceKind,
    ShiftLeftStatusReport, ShiftLeftSubscriber, AUDIT_KEY_TAG_PREFIX, EVENT_REVIEW_DEFECT_RECORDED,
    EVENT_REVIEW_FAST_TRACK_INVALIDATED, EVENT_REVIEW_SHIFT_LEFT,
    EVENT_TRACE_FLYWHEEL_LANDING_BLOCKED, EVENT_TRACE_FLYWHEEL_PROMOTE_TRAIN,
    EVENT_TRACE_FLYWHEEL_SHIFT_LEFT_PROPOSED, METHOD_FLYWHEEL_SHIFT_LEFT_STATUS,
    SHIFT_LEFT_GROUP_NAME, SHIFT_LEFT_SOURCE_NAME, SHIFT_LEFT_STATE_NODE_ID, SHIFT_LEFT_STATE_TAG,
};
pub use source::{
    build_source, build_source_with_owner, prune_stale_store_channel_bindings, CommandSource,
    FlywheelSource, GithubSource, StoreChannelSource, TAG_FLYWHEEL_SOURCE_REPLY,
};
pub use control::{
    apply_train_follow_up, handle_control_rpc, ControlAction, ControlError, ControlFollowUp,
    ControlReq, ControlResp, DagEdgePreview, DagUnresolvedRef, DoorClass, ProofReceipt, TrainLane,
    UndoHint, UnparkItemOutcome, EVENT_TRACE_FLYWHEEL_CONTROL, MAX_BATCH_TASK_IDS,
    MAX_CONTROL_REASON_CHARS, METHOD_FLYWHEEL_CONTROL, UNPARK_ALL_ONE_WAY_THRESHOLD,
};
pub use health_findings::{
    build_health_findings_conflict_payload, handle_health_findings_triage,
    HealthFindingsTriageOutcome, HealthFindingsTriageReq, METHOD_FLYWHEEL_HEALTH_FINDINGS,
};
pub use triage::{
    author_matches_trusted, binding_node_id, build_triage_conflict_payload, build_triage_receipt,
    cl_revision_fingerprint, commit_binding_cas, handle_triage_rpc, handle_triage_rpc_ext,
    is_human_principal, issue_revision_fingerprint, load_all_bindings, load_binding_node,
    normalize_author, pr_revision_fingerprint, reconcile_after_health_run,
    reconcile_clean_health_bindings, reconcile_health_run_report, serialize_triage_binding,
    verify_human_triage_caller, ExecutionHandle, ExecutionPhase, ExecutionUpdate, FlywheelBinding,
    FlywheelTriage, HealthBindingAutoResolution, LandedArtifact, SourceItem, SourceItemKind,
    TriageAction, TriageAuditEntry, TriageCounts, TriageMutationOpts, TriageExtOutcome, TriageReq,
    TriageResp, TriageRpcError, TriageRpcInput, TriageRpcOutput, TriageState,
    DEFAULT_DECISION_SNOOZE_MS, EVENT_TRACE_FLYWHEEL_TRIAGE, FLYWHEEL_BINDING_PREFIX,
    FLYWHEEL_BINDING_TAG, HEALTH_CLEAN_RUNS_TO_AUTO_RESOLVE, INBOX_SUBJECT_NODE_KINDS,
    MAX_FLYWHEEL_SNOOZE_HORIZON_MS, METHOD_FLYWHEEL_TRIAGE,
};
pub use triage_hot::build_triage_list_payload;
pub use ui_overlay::{
    ApplyOutcome, ConflictKind, ExpireReport, OverlayConflict, OverlayConflictItem, OverlayError,
    OverlayPatch, OverlayPatchSummary, OverlayStatus, PatchSourceFile, ReconcileReport,
    RecoveryReport, RevertOutcome, RollbackTarget, UiOverlayConfig, UiOverlayStack, YieldedPatch,
    DEFAULT_OVERLAY_TTL, MAX_OVERLAY_SOURCE_LINES, MAX_OVERLAY_TTL,
};

use crate::fs_io::{load_config_json, try_load_config_value, STACK_ENV_VAR};
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, Capability, ConfigReloadParams, ConfigReloadResult, EmitMsg,
    EventHandleResult, EventParams, HelloParams, HostContext, PluginBuilder, PluginPeerSlot,
    StateView, ToolCallEnvelope, ToolCallResult, ToolDecl, CORE_PLUGIN_RPC_VERSION,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    epoch_now_ms, human_caller, is_effective_multi_user_backend, is_noop_target, opt_trimmed,
    parse_store_uri_scheme, redact_store_uri,
    redact_uri_passwords_in_text, resolve_shared_store_socket_path_with, socket_backend_matches,
    validate_multi_user_principal, BridgeStoreBackend, Caller, PluginStoreHost, StoreBackend,
    StoreBackendExt, StoreBackendKind, StoreEventKind, StoreTarget, EVENT_STORE_COMMIT_AFTER,
    EVENT_STORE_COMMIT_BEFORE, OMITTED_ACTOR, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
    STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use impromptu_core::tool::{tool_decl_from_func, ContextToolExt, FuncToolExt, OutputTurnExt};
use impromptu_core::{lock_or_recover, BoxFut, Context, Func, Input, Output, Plugin, StateFn};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

pub const PLUGIN_NAME: &str = "flywheel";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const FLYWHEEL_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const FLYWHEEL_BIN_NAME: &str = "impromptu-flywheel";
pub const METHOD_FLYWHEEL_CLEANUP: &str = "flywheel/cleanup";

const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const BRIDGE_CALLER_PRINCIPAL: &str = "agent:plugin.flywheel";

fn resolve_shared_store_socket_path(db_path: &Path) -> PathBuf {
    resolve_shared_store_socket_path_with(
        db_path,
        |dir| std::fs::canonicalize(dir).ok(),
        std::env::temp_dir,
    )
}

fn read_identity_principal(cfg_path: Option<&Path>) -> Result<Option<String>, String> {
    let Some(path) = cfg_path.filter(|p| p.is_file()) else {
        return Ok(None);
    };
    let root = load_config_json(path)?;
    let Some(ident) = root.get("identity").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let obj = ident.as_object().ok_or_else(|| {
        format!("invalid [identity] section in {}: expected table", path.display())
    })?;
    let Some(raw) = obj.get("principal").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let s = raw.as_str().ok_or_else(|| {
        format!("invalid [identity].principal in {}: expected string", path.display())
    })?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "invalid [identity].principal in {}: must not be empty",
            path.display()
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
) -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(move |method: &str, params: Value| {
        let slot = slot.clone();
        let handle = handle.clone();
        let method = method.to_string();
        let cancel = slot.stop.clone();
        let run = move || {
            handle.block_on(async move {
                let peer = tokio::time::timeout(STORE_BRIDGE_TIMEOUT, slot.wait())
                    .await
                    .map_err(|_| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "timed out waiting for Store bridge peer",
                        )
                    })?
                    .ok_or_else(|| {
                        RpcError::new(RpcErrorCode::InternalError, "Store bridge peer unavailable")
                    })?
                    .clone();
                peer.call(&method, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel)).await
            })
        };
        match tokio::runtime::Handle::try_current() {
            Ok(cur) if cur.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(run)
            }
            Ok(_) => std::thread::scope(|s| {
                s.spawn(run).join().unwrap_or_else(|_| {
                    Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "Store bridge RPC worker panicked",
                    ))
                })
            }),
            Err(_) => run(),
        }
    })))
}

async fn run_store_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("flywheel store task failed: {e}"))?
}

fn flywheel_store_rpc_err(err: String) -> RpcError {
    let scrubbed = redact_uri_passwords_in_text(&err);
    let code = if scrubbed.starts_with(PERMISSION_DENIED_PREFIX) {
        RpcErrorCode::Forbidden
    } else {
        RpcErrorCode::InvalidParams
    };
    RpcError::new(code, scrubbed)
}

fn flywheel_exec_rpc_err(err: String) -> RpcError {
    let scrubbed = redact_uri_passwords_in_text(&err);
    let code = if scrubbed.starts_with(PERMISSION_DENIED_PREFIX)
        || scrubbed.contains("nodes is forbidden")
        || scrubbed.contains("nodes are forbidden")
    {
        RpcErrorCode::Forbidden
    } else {
        RpcErrorCode::InternalError
    };
    RpcError::new(code, scrubbed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreAccessNeed {
    Read,
    Write,
}

/// Agent-scope capability `core::Plugin` exposing `flywheel_cleanup`.
#[derive(Clone)]
pub struct Flywheel {
    pub store: Arc<dyn StoreBackend>,
    pub caller: Caller,
    pub config: FlywheelConfig,
}

impl Flywheel {
    pub fn new(
        store: impl Into<Arc<dyn StoreBackend>>,
        caller: Caller,
        config: FlywheelConfig,
    ) -> Self {
        Self { store: store.into(), caller, config }
    }
}

impl Plugin for Flywheel {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.config.validate()?;
        let slot =
            StoreSlot::with_store(self.store.clone(), self.caller.clone(), self.config.clone());
        let peer_slot = PluginPeerSlot::new();
        let flags_slot = Arc::new(Mutex::new(GroupFlags::default()));
        ctx.tool(build_cleanup_tool(&slot));
        ctx.tool(build_media_poll_tool(&slot, &peer_slot, &flags_slot));
        ctx.tool(build_media_ingest_tool(&slot, &peer_slot, &flags_slot));
        ctx.tool(build_media_status_tool(&slot, &peer_slot, &flags_slot));
        ctx.tool(build_media_feedback_tool(&slot, &peer_slot, &flags_slot));
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct GroupFlags {
    agent_enabled: bool,
    landing_gate_enabled: bool,
    cleanup_enabled: bool,
    channel_enabled: bool,
    media_enabled: bool,
    shift_left_enabled: bool,
    /// True when this plugin instance owns the store-scoped `flywheel_channel` group (as opposed
    /// to an agent-only host whose `group_configs` omits store groups).
    manages_channel: bool,
}

impl Default for GroupFlags {
    fn default() -> Self {
        Self {
            agent_enabled: true,
            landing_gate_enabled: true,
            cleanup_enabled: true,
            channel_enabled: true,
            media_enabled: true,
            shift_left_enabled: true,
            manages_channel: true,
        }
    }
}

fn resolve_group_flags(
    groups: &BTreeMap<String, impromptu_core::plugin::GroupConfigEntry>,
) -> GroupFlags {
    if groups.is_empty() {
        return GroupFlags::default();
    }
    GroupFlags {
        agent_enabled: groups.get(PLUGIN_NAME).is_some_and(|g| g.enabled),
        landing_gate_enabled: groups.get(LANDING_GATE_NAME).is_some_and(|g| g.enabled),
        cleanup_enabled: groups.get(CLEANUP_GROUP_NAME).is_some_and(|g| g.enabled),
        channel_enabled: groups.get(CHANNEL_GROUP_NAME).is_some_and(|g| g.enabled),
        media_enabled: groups.get(MEDIA_GROUP_NAME).is_some_and(|g| g.enabled),
        shift_left_enabled: groups.get(SHIFT_LEFT_GROUP_NAME).is_some_and(|g| g.enabled),
        manages_channel: groups.contains_key(CHANNEL_GROUP_NAME)
            || groups.contains_key(LANDING_GATE_NAME)
            || groups.contains_key(CLEANUP_GROUP_NAME)
            || groups.contains_key(SHIFT_LEFT_GROUP_NAME),
    }
}

fn is_privileged_caller(caller: &Caller) -> bool {
    caller.is_human() || caller.is_store()
}

fn config_is_multi_user(cfg_path: Option<&std::path::Path>) -> Result<bool, String> {
    let Some(path) = cfg_path.filter(|p| p.exists()) else {
        return Ok(false);
    };
    let root = load_config_json(path)?;
    let entry = impromptu_core::plugin::resolve_named_plugin_group(
        root.as_object(),
        "store",
        "rbac",
        true,
        None,
        None,
    )?;
    Ok(entry
        .config
        .pointer("/tenancy/mode")
        .and_then(Value::as_str)
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("multi_user")))
}

fn resolve_default_host_caller(
    multi_user: bool,
    cfg_path: Option<&std::path::Path>,
    cfg: &FlywheelConfig,
) -> Result<Caller, String> {
    if !multi_user {
        return Ok(human_caller());
    }
    if let Some(raw) = read_identity_principal(cfg_path)? {
        validate_multi_user_principal("identity.principal", &raw)
            .map_err(|e| e.to_string())?;
        return Caller::from_external(&raw);
    }
    if let Some(owner) = cfg.instance_owner.as_deref() {
        if validate_multi_user_principal("instance_owner", owner).is_ok() {
            if let Ok(caller) = Caller::from_external(owner) {
                return Ok(caller);
            }
        }
    }
    Ok(Caller::raw(OMITTED_ACTOR))
}

#[derive(Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    bridged: bool,
    is_store_host: bool,
    is_ui_host: bool,
    uses_default_host_caller: bool,
    explicit_human_principal: Option<String>,
    cfg_multi_user: bool,
    store_multi_user: Option<bool>,
    target: Option<StoreTarget>,
    target_is_noop: bool,
    cfg_path: Option<PathBuf>,
    bridge_can_read: bool,
    bridge_can_write: bool,
    config: FlywheelConfig,
    caller: Caller,
}

type StoreSlotState = (Option<Arc<dyn StoreBackend>>, PendingStoreSpec);

#[derive(Clone, Default)]
struct StoreSlot {
    inner: Arc<Mutex<StoreSlotState>>,
    secondary_stores: Arc<Mutex<BTreeMap<String, Arc<dyn StoreBackend>>>>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    peer_slot: Option<PluginPeerSlot>,
    rt_handle: Arc<Mutex<Option<tokio::runtime::Handle>>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

fn canonical_store_target_key(target: &StoreTarget) -> String {
    match target {
        StoreTarget::Memory => ":memory:".to_string(),
        StoreTarget::Uri(u) => format!("uri:{}", u.trim()),
        StoreTarget::Sqlite(p) => {
            let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            format!("sqlite:{}", resolved.to_string_lossy())
        }
    }
}

fn target_backend_kind(target: &StoreTarget) -> Option<StoreBackendKind> {
    match target {
        StoreTarget::Memory => Some(StoreBackendKind::Sqlite),
        StoreTarget::Sqlite(p) => {
            (!is_noop_target(&p.to_string_lossy())).then_some(StoreBackendKind::Sqlite)
        }
        StoreTarget::Uri(u) => parse_store_uri_scheme(u).and_then(|(scheme, _)| {
            let s = scheme.to_ascii_lowercase();
            if s == "noop" {
                return None;
            }
            let kind = match StoreBackendKind::parse(&s) {
                Ok(StoreBackendKind::Memory) => StoreBackendKind::Sqlite,
                Ok(k) => k,
                Err(_) => StoreBackendKind::Plugin(s),
            };
            Some(kind)
        }),
    }
}

impl StoreSlot {
    fn with_store(
        store: impl Into<Arc<dyn StoreBackend>>,
        caller: Caller,
        config: FlywheelConfig,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new((
                Some(store.into()),
                PendingStoreSpec {
                    preconfigured: true,
                    config,
                    caller,
                    ..Default::default()
                },
            ))),
            secondary_stores: Arc::new(Mutex::new(BTreeMap::new())),
            store_host: None,
            peer_slot: None,
            rt_handle: Arc::new(Mutex::new(None)),
            store_socket: None,
            env: BTreeMap::new(),
        }
    }

    fn with_env(env: &BTreeMap<String, String>) -> Self {
        Self::with_env_and_host(env, None)
    }

    fn with_env_and_host(
        env: &BTreeMap<String, String>,
        store_host: Option<Arc<dyn PluginStoreHost>>,
    ) -> Self {
        let store_socket = env
            .get(STORE_SOCKET_ENV)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(PathBuf::from);
        Self {
            inner: Arc::new(Mutex::new((None, PendingStoreSpec::default()))),
            secondary_stores: Arc::new(Mutex::new(BTreeMap::new())),
            store_host,
            peer_slot: None,
            rt_handle: Arc::new(Mutex::new(None)),
            store_socket,
            env: env.clone(),
        }
    }

    fn capture_runtime_handle(&self) {
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            *lock_or_recover(&self.rt_handle) = Some(h);
        }
    }

    fn runtime_handle(&self) -> Result<tokio::runtime::Handle, String> {
        if let Some(h) = lock_or_recover(&self.rt_handle).clone() {
            return Ok(h);
        }
        tokio::runtime::Handle::try_current()
            .map_err(|e| format!("flywheel Store bridge runtime unavailable: {e}"))
    }

    fn is_bridged(&self) -> bool {
        lock_or_recover(&self.inner).1.bridged
    }

    fn ensure_bridge_allows_delegated_caller(
        &self,
        delegated: Option<&str>,
        require_non_human_session: bool,
    ) -> Result<(), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        if !spec.bridged {
            return Ok(());
        }
        if let Some(raw) = delegated.map(str::trim).filter(|s| !s.is_empty()) {
            let low = raw.to_ascii_lowercase();
            let bridge_self = low == BRIDGE_CALLER_PRINCIPAL || low == format!("agent:{PLUGIN_NAME}");
            if !bridge_self {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}delegated caller '{}' over the flywheel Store bridge requires a host-injected PluginStoreHost",
                    redact_uri_passwords_in_text(raw)
                ));
            }
        }
        if require_non_human_session {
            if let Some(ref human) = spec.explicit_human_principal {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}delegated human caller '{}' over the flywheel Store bridge requires a host-injected PluginStoreHost",
                    redact_uri_passwords_in_text(human)
                ));
            }
        }
        Ok(())
    }

    fn env_var(&self, key: &str) -> Option<String> {
        match self.env.get(key) {
            Some(v) => opt_trimmed(Some(v)),
            None => std::env::var(key).ok().and_then(|v| opt_trimmed(Some(&v))),
        }
    }

    fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    fn is_store_host(&self) -> bool {
        lock_or_recover(&self.inner).1.is_store_host
    }

    fn is_trusted_triage_host(&self) -> bool {
        let g = lock_or_recover(&self.inner);
        !g.1.bridged && (g.1.is_store_host || g.1.is_ui_host)
    }

    fn open_store_for_triage(
        &self,
        store_path: Option<&str>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        self.open_store_for_triage_with_need(store_path, StoreAccessNeed::Write)
    }

    fn open_store_for_triage_with_need(
        &self,
        store_path: Option<&str>,
        need: StoreAccessNeed,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let Some(raw) = store_path.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.get_or_open_with_need(need, false);
        };
        let want_target = if raw.eq_ignore_ascii_case(":memory:") {
            StoreTarget::Memory
        } else {
            StoreTarget::parse(raw).map_err(|e| redact_uri_passwords_in_text(&e))?
        };
        let (has_preconfigured, spec) = {
            let g = lock_or_recover(&self.inner);
            (g.0.is_some() && g.1.preconfigured, g.1.clone())
        };
        if matches!(want_target, StoreTarget::Memory) {
            if spec.target == Some(StoreTarget::Memory)
                || (has_preconfigured && spec.target.is_none())
            {
                return self.get_or_open_with_need(need, false);
            }
            return Err("in-memory store override is not permitted".into());
        }
        let want_key = canonical_store_target_key(&want_target);
        if spec
            .target
            .as_ref()
            .is_some_and(|t| canonical_store_target_key(t) == want_key)
        {
            return self.get_or_open_with_need(need, false);
        }
        if !spec.is_store_host && !spec.is_ui_host {
            return Err("store_path override is only permitted for trusted store/UI hosts".into());
        }
        if self.store_host.is_none() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}store_path override '{}' requires a host-injected PluginStoreHost",
                redact_store_uri(raw)
            ));
        }
        if let Some(cached) = lock_or_recover(&self.secondary_stores).get(&want_key).cloned() {
            return Ok(cached);
        }
        let store = self.open_target_with_socket(&spec, &want_target, false, false, need)?;
        let mut cache = lock_or_recover(&self.secondary_stores);
        Ok(Arc::clone(cache.entry(want_key).or_insert(store)))
    }

    fn matching_env_socket(&self, target: &StoreTarget) -> Option<PathBuf> {
        let kind = target_backend_kind(target)?;
        if let Some(ref sock) = self.store_socket {
            let matches = if let Some(raw) = self.env.get(STORE_SOCKET_BACKEND_ENV) {
                let declared = opt_trimmed(Some(raw));
                socket_backend_matches(&kind, declared.as_deref())
            } else {
                let proc_env_sock = std::env::var(STORE_SOCKET_ENV)
                    .ok()
                    .and_then(|v| opt_trimmed(Some(&v)))
                    .map(PathBuf::from);
                let proc_env_backend = std::env::var(STORE_SOCKET_BACKEND_ENV)
                    .ok()
                    .and_then(|v| opt_trimmed(Some(&v)));
                if proc_env_sock.as_deref() == Some(sock.as_path()) {
                    socket_backend_matches(&kind, proc_env_backend.as_deref())
                } else {
                    matches!(kind, StoreBackendKind::Sqlite)
                        || socket_backend_matches(&kind, proc_env_backend.as_deref())
                }
            };
            return matches.then(|| sock.clone());
        }
        let raw = self.env_var(STORE_SOCKET_ENV)?;
        let backend = self.env_var(STORE_SOCKET_BACKEND_ENV);
        socket_backend_matches(&kind, backend.as_deref()).then(|| PathBuf::from(raw))
    }

    fn existing_shared_socket(&self, target: &StoreTarget) -> Option<PathBuf> {
        if let Some(sock) = self.matching_env_socket(target) {
            return sock.exists().then_some(sock);
        }
        match target {
            StoreTarget::Sqlite(p) if !is_noop_target(&p.to_string_lossy()) => {
                let sock = resolve_shared_store_socket_path(p);
                sock.exists().then_some(sock)
            }
            _ => None,
        }
    }

    fn can_backfill_on_hello(&self) -> bool {
        let (has_open, spec) = {
            let g = lock_or_recover(&self.inner);
            (g.0.is_some(), g.1.clone())
        };
        if !is_privileged_caller(&spec.caller) {
            return false;
        }
        if has_open {
            return !spec.bridged;
        }
        // Standalone OOP sessions without an injected `PluginStoreHost` speak only the host
        // reverse-RPC `BridgeStoreBackend` and never perform unsolicited `on_hello` Store I/O.
        if self.store_host.is_none() {
            return false;
        }
        let Some(ref target) = spec.target else {
            return false;
        };
        if spec.is_store_host {
            // Only dial back into an already-bound shared Store socket so a store-hosted OOP
            // plugin never recursively spawns a second `impromptu-store` child. (In-process and
            // stdio stores without a shared socket backfill via `ChannelPopulator::on_after`.)
            return self.existing_shared_socket(target).is_some();
        }
        match target {
            StoreTarget::Memory => false,
            StoreTarget::Uri(u) => !u.trim().to_ascii_lowercase().starts_with("memory:"),
            StoreTarget::Sqlite(_) => true,
        }
    }

    fn existing_store(&self) -> Option<Arc<dyn StoreBackend>> {
        lock_or_recover(&self.inner).0.clone()
    }

    fn configure_from_hello(
        &self,
        params: &HelloParams,
        cfg: FlywheelConfig,
    ) -> Result<(), String> {
        let explicit_principal = params
            .host
            .principal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.env_var("IMP_PRINCIPAL").map(|s| s.trim().to_string()));
        let principal_raw = explicit_principal.clone().or_else(|| {
            let id = params.agent_id.trim();
            (!id.is_empty()).then(|| id.to_string())
        });
        // Store-scoped OOP hosts pass `principal = "store"`; UI's `PluginHost` passes
        // `agent_id = "ui-plugin-host"` with either no overriding `principal` or the default
        // `human:owner` principal (`PluginHostConfig::principal`). External `store/commit`
        // RPCs unconditionally reject `"store"` even for admin sessions, so use the canonical
        // privileged `human_caller()` (matching `consolidate_main_channel` and UI channel sync;
        // enforced server-side by the RPC session's admin/principal token and `ui`'s human auth
        // gate, never escalating an `agent:*`-bound session).
        let is_store_host =
            principal_raw.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(STORE_PRINCIPAL));
        let explicit_is_human = explicit_principal
            .as_deref()
            .is_some_and(|p| is_human_principal(&p.to_ascii_lowercase()));
        let explicit_human_principal =
            explicit_is_human.then(|| explicit_principal.clone()).flatten();
        let is_ui_host = params.agent_id.trim() == "ui-plugin-host"
            && (explicit_principal.is_none() || explicit_is_human);
        let raw_target = params
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.env_var("IMP_STORE_TARGET"))
            .or_else(|| self.env_var("IMP_STORE_PATH"));
        let target_is_noop = raw_target.as_deref().is_some_and(is_noop_target);
        let target = raw_target
            .as_deref()
            .map(StoreTarget::parse)
            .transpose()
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let bridge_can_read =
            params.granted.iter().any(|c| c == Capability::GraphRead.as_str());
        let bridge_can_write =
            params.granted.iter().any(|c| c == Capability::GraphWrite.as_str());
        // Preserve `human_caller()` on `SingleUser` Stores so durable
        // `state:human:owner:flywheel.*` train state and bootstrap RBAC `Owner` status stay
        // intact. Keep explicit `principal` precedence for `ui-plugin-host`. On `MultiUser`
        // Stores, resolve `[identity].principal` ahead of `cfg.instance_owner` and fail closed
        // to `OMITTED_ACTOR` (never `human:owner`) when absent. Keep bridged `on_hello` 100%
        // zero-I/O (never performing synchronous reverse-RPC during handshake).
        let uses_default_host_caller =
            is_store_host || (is_ui_host && explicit_principal.is_none());
        let existing_non_bridged = {
            let g = lock_or_recover(&self.inner);
            (!g.1.bridged).then(|| g.0.clone()).flatten()
        };
        let (cfg_multi_user, store_multi_user, caller) = if uses_default_host_caller {
            let cfg_mu = config_is_multi_user(cfg_path.as_deref())?;
            let store_mu = match existing_non_bridged {
                Some(st) => Some(is_effective_multi_user_backend(st.as_ref())?),
                None => None,
            };
            let caller = resolve_default_host_caller(
                cfg_mu || store_mu == Some(true),
                cfg_path.as_deref(),
                &cfg,
            )?;
            (cfg_mu, store_mu, caller)
        } else {
            let caller = match principal_raw.as_deref() {
                Some(raw) => Caller::from_external(raw)?,
                None => Caller::agent(PLUGIN_NAME)?,
            };
            (false, None, caller)
        };
        let mut g = lock_or_recover(&self.inner);
        if !g.1.preconfigured
            && g.1.bridged
            && (g.1.target != target
                || g.1.target_is_noop != target_is_noop
                || g.1.cfg_path != cfg_path)
        {
            g.0 = None;
            g.1.bridged = false;
        }
        g.1.is_store_host = is_store_host;
        g.1.is_ui_host = is_ui_host;
        g.1.uses_default_host_caller = uses_default_host_caller;
        g.1.explicit_human_principal = explicit_human_principal;
        g.1.cfg_multi_user = cfg_multi_user;
        g.1.store_multi_user = store_multi_user;
        g.1.target = target;
        g.1.target_is_noop = target_is_noop;
        g.1.cfg_path = cfg_path;
        g.1.bridge_can_read = bridge_can_read;
        g.1.bridge_can_write = bridge_can_write;
        g.1.config = cfg;
        g.1.caller = caller;
        Ok(())
    }

    fn update_config(&self, cfg: FlywheelConfig) -> Result<(), String> {
        let (uses_default, cfg_path, store_mu) = {
            let g = lock_or_recover(&self.inner);
            (g.1.uses_default_host_caller, g.1.cfg_path.clone(), g.1.store_multi_user)
        };
        let refreshed = if uses_default {
            let cfg_mu = config_is_multi_user(cfg_path.as_deref())?;
            let caller = resolve_default_host_caller(
                cfg_mu || store_mu == Some(true),
                cfg_path.as_deref(),
                &cfg,
            )?;
            Some((cfg_mu, caller))
        } else {
            None
        };
        let mut g = lock_or_recover(&self.inner);
        g.1.config = cfg;
        if let Some((cfg_mu, caller)) = refreshed {
            if g.1.uses_default_host_caller {
                g.1.cfg_multi_user = cfg_mu;
                g.1.caller = caller;
            }
        }
        Ok(())
    }

    fn current_config_and_caller(&self) -> (FlywheelConfig, Caller) {
        let g = lock_or_recover(&self.inner);
        let caller = if g.1.bridged {
            Self::bridge_caller_for(&g.1)
        } else {
            g.1.caller.clone()
        };
        (g.1.config.clone(), caller)
    }

    fn bridge_caller_for(spec: &PendingStoreSpec) -> Caller {
        let direct = format!("agent:{PLUGIN_NAME}");
        if spec.caller.principal == direct {
            Caller::raw(direct)
        } else {
            Caller::raw(BRIDGE_CALLER_PRINCIPAL)
        }
    }

    fn config_and_caller_for_store(
        &self,
        store: &dyn StoreBackend,
    ) -> Result<(FlywheelConfig, Caller), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        if spec.bridged {
            return Ok((spec.config.clone(), Self::bridge_caller_for(&spec)));
        }
        if spec.uses_default_host_caller
            && !spec.cfg_multi_user
            && spec.store_multi_user != Some(true)
            && is_effective_multi_user_backend(store)?
        {
            let caller = resolve_default_host_caller(true, spec.cfg_path.as_deref(), &spec.config)?;
            return Ok((spec.config, caller));
        }
        Ok((spec.config, spec.caller))
    }

    fn get_or_open(&self) -> Result<Arc<dyn StoreBackend>, String> {
        self.get_or_open_with_need(StoreAccessNeed::Write, false)
    }

    fn get_or_open_read(&self) -> Result<Arc<dyn StoreBackend>, String> {
        self.get_or_open_with_need(StoreAccessNeed::Read, false)
    }

    fn open_target_with_socket(
        &self,
        spec: &PendingStoreSpec,
        target: &StoreTarget,
        use_primary_socket: bool,
        require_shared_socket_for_store_host: bool,
        need: StoreAccessNeed,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let mut sock_override: Option<PathBuf> = None;
        if use_primary_socket {
            if spec.is_store_host {
                match self.existing_shared_socket(target) {
                    Some(sock) => sock_override = Some(sock),
                    None if require_shared_socket_for_store_host => {
                        return Err(
                            "flywheel: no active shared Store socket for store-host backfill"
                                .to_string(),
                        );
                    }
                    None => {}
                }
            } else if self.store_socket.is_some() {
                sock_override = self.matching_env_socket(target);
            }
        }
        if let Some(ref host) = self.store_host {
            return host
                .open_from_config_with_socket(
                    target,
                    spec.cfg_path.as_deref(),
                    sock_override.as_deref(),
                )
                .map_err(|e| redact_uri_passwords_in_text(&e));
        }
        if require_shared_socket_for_store_host {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}store-host shared-socket backfill requires a host-injected PluginStoreHost"
            ));
        }
        if spec.target_is_noop {
            return Err("flywheel: Store target is disabled (noop)".to_string());
        }
        if !spec.bridge_can_read {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}flywheel Store bridge requires capability '{}'",
                Capability::GraphRead.as_str()
            ));
        }
        if need == StoreAccessNeed::Write && !spec.bridge_can_write {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}flywheel Store bridge requires capability '{}'",
                Capability::GraphWrite.as_str()
            ));
        }
        let peer_slot = self
            .peer_slot
            .clone()
            .ok_or_else(|| "flywheel Store bridge peer unavailable".to_string())?;
        let handle = self.runtime_handle()?;
        Ok(build_bridge_store_backend(peer_slot, handle))
    }

    fn open_target(&self, raw: &str) -> Result<Arc<dyn StoreBackend>, String> {
        let target = StoreTarget::parse(raw).map_err(|e| redact_uri_passwords_in_text(&e))?;
        let spec = lock_or_recover(&self.inner).1.clone();
        if spec.target.as_ref().is_some_and(|p| store_targets_match(p, &target)) {
            return self.get_or_open();
        }
        if self.store_host.is_none() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}store_path override '{}' requires a host-injected PluginStoreHost",
                redact_store_uri(raw)
            ));
        }
        self.open_target_with_socket(&spec, &target, true, false, StoreAccessNeed::Write)
            .map_err(|e| {
                let scrubbed = redact_uri_passwords_in_text(&e);
                if scrubbed.starts_with(PERMISSION_DENIED_PREFIX) {
                    scrubbed
                } else {
                    format!("flywheel store open '{}': {scrubbed}", redact_store_uri(raw))
                }
            })
    }

    fn get_or_open_inner(
        &self,
        require_shared_socket_for_store_host: bool,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        self.get_or_open_with_need(StoreAccessNeed::Write, require_shared_socket_for_store_host)
    }

    fn get_or_open_with_need(
        &self,
        need: StoreAccessNeed,
        require_shared_socket_for_store_host: bool,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let (existing, spec) = {
            let g = lock_or_recover(&self.inner);
            if let Some(ref st) = g.0 {
                if g.1.bridged {
                    if !g.1.bridge_can_read {
                        return Err(format!(
                            "{PERMISSION_DENIED_PREFIX}flywheel Store bridge requires capability '{}'",
                            Capability::GraphRead.as_str()
                        ));
                    }
                    if need == StoreAccessNeed::Write && !g.1.bridge_can_write {
                        return Err(format!(
                            "{PERMISSION_DENIED_PREFIX}flywheel Store bridge requires capability '{}'",
                            Capability::GraphWrite.as_str()
                        ));
                    }
                    return Ok(Arc::clone(st));
                }
                if !g.1.uses_default_host_caller || g.1.store_multi_user.is_some() {
                    return Ok(Arc::clone(st));
                }
            }
            (g.0.clone(), g.1.clone())
        };
        let (store, opened_via_bridge) = match existing {
            Some(st) => (st, false),
            None => {
                let target = spec
                    .target
                    .as_ref()
                    .ok_or_else(|| "flywheel: no Store target configured".to_string())?
                    .clone();
                let via_bridge = self.store_host.is_none();
                let opened = self.open_target_with_socket(
                    &spec,
                    &target,
                    true,
                    require_shared_socket_for_store_host,
                    need,
                )?;
                (opened, via_bridge)
            }
        };
        let resolved_mu = if !opened_via_bridge && spec.uses_default_host_caller {
            let store_mu = is_effective_multi_user_backend(store.as_ref())?;
            let caller = resolve_default_host_caller(
                spec.cfg_multi_user || store_mu,
                spec.cfg_path.as_deref(),
                &spec.config,
            )?;
            Some((store_mu, caller))
        } else {
            None
        };
        let mut g = lock_or_recover(&self.inner);
        if opened_via_bridge {
            g.1.bridged = true;
        }
        if let Some((store_mu, caller)) = resolved_mu {
            if g.1.uses_default_host_caller {
                g.1.store_multi_user = Some(store_mu);
                if !g.1.cfg_multi_user || spec.cfg_multi_user || store_mu {
                    g.1.caller = caller;
                }
            }
        }
        g.0 = Some(Arc::clone(&store));
        Ok(store)
    }
}

fn store_targets_match(a: &StoreTarget, b: &StoreTarget) -> bool {
    match (a, b) {
        (StoreTarget::Sqlite(pa), StoreTarget::Sqlite(pb)) => {
            let ca = std::fs::canonicalize(pa).unwrap_or_else(|_| pa.clone());
            let cb = std::fs::canonicalize(pb).unwrap_or_else(|_| pb.clone());
            ca == cb
        }
        _ => a == b,
    }
}

fn resolve_flywheel_config(
    cfg_path: Option<&std::path::Path>,
    stack_env: Option<&str>,
    fallback_owner: Option<&str>,
    host: &HostContext,
    top_cfg: &Value,
    group_configs: &BTreeMap<String, impromptu_core::plugin::GroupConfigEntry>,
) -> Result<FlywheelConfig, String> {
    let mut layers: Vec<(Option<String>, Value)> = Vec::new();
    let mut file_resolved_enabled = false;
    let mut has_stack_layers = false;
    let mut instance_owner: Option<String> = config::normalize_instance_owner_principal(
        host.principal
            .as_deref()
            .filter(|p| p.trim().to_ascii_lowercase().starts_with("human:")),
    );
    let is_store_scope = host.principal.as_deref() == Some(STORE_PRINCIPAL)
        || (!group_configs.contains_key(PLUGIN_NAME)
            && [
                LANDING_GATE_NAME,
                CLEANUP_GROUP_NAME,
                CHANNEL_GROUP_NAME,
                SHIFT_LEFT_GROUP_NAME,
            ]
            .iter()
            .any(|g| group_configs.contains_key(*g)));
    let scope = if is_store_scope { "store" } else { "agent" };
    let store_alias = host
        .store_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(':'));
    if let Some(path) = cfg_path.filter(|p| p.is_file()) {
        let (stack_files, _) = config::resolve_stack_layer_config_paths(path, stack_env)
            .map_err(|e| format!("invalid [plugins.flywheel] config in '{}': {e}", path.display()))?;
        has_stack_layers = !stack_files.is_empty();
        let mut inherited_enabled = false;
        for (label, layer_path) in stack_files {
            let layer_root = try_load_config_value(&layer_path).map_err(|e| {
                format!(
                    "invalid [plugins.flywheel] config in stack layer '{label}' ('{}'): {e}",
                    layer_path.display()
                )
            })?;
            let (extracted, layer_owner) = config::extract_flywheel_layers_from_root(
                &layer_root,
                &layer_path,
                &label,
                scope,
                host.role.as_deref(),
                store_alias,
                &mut inherited_enabled,
            )?;
            if layer_owner.is_some() {
                instance_owner = layer_owner;
            }
            layers.extend(extracted);
        }
        let root = try_load_config_value(path)
            .map_err(|e| format!("invalid [plugins.flywheel] config in '{}': {e}", path.display()))?;
        let (extracted, root_owner) = config::extract_flywheel_layers_from_root(
            &root,
            path,
            config::ROOT_STACK_LAYER_LABEL,
            scope,
            host.role.as_deref(),
            store_alias,
            &mut inherited_enabled,
        )?;
        if root_owner.is_some() {
            instance_owner = root_owner;
        }
        layers.extend(extracted);
        layers.push((None, serde_json::json!({ "enabled": inherited_enabled })));
        file_resolved_enabled = true;
    }
    // When `[[stack]]` layers were resolved from disk, host `top_cfg` / `group_configs` may carry
    // array-replaced `sources`/`executors` from `core::stack::merge_config_leaf_keys`; strip
    // duplicate array fields from inline host overlays when `cfg_path` already supplied all
    // `[[stack]]` + root `sources`/`executors` so ID-keyed merging and layer provenance hold.
    let strip_host_arrays = |v: &Value| -> Value {
        if !has_stack_layers {
            return v.clone();
        }
        let Some(obj) = v.as_object() else {
            return v.clone();
        };
        if !obj.contains_key("sources") && !obj.contains_key("executors") {
            return v.clone();
        }
        let mut copy = obj.clone();
        copy.remove("sources");
        copy.remove("executors");
        Value::Object(copy)
    };
    if !top_cfg.is_null() {
        if !top_cfg.is_object() {
            return Err("invalid [plugins.flywheel] config: expected a table/object".to_string());
        }
        let cleaned = strip_host_arrays(top_cfg);
        if !cleaned.as_object().is_some_and(|m| m.is_empty()) {
            layers.push((None, cleaned));
        }
    }
    let mut explicit_group_enabled = top_cfg.get("enabled").is_some();
    for key in [PLUGIN_NAME, LANDING_GATE_NAME, CLEANUP_GROUP_NAME, CHANNEL_GROUP_NAME] {
        if let Some(entry) = group_configs.get(key) {
            if !entry.config.is_null() {
                if !entry.config.is_object() {
                    return Err(format!("invalid [plugins.{key}] config: expected a table/object"));
                }
                if entry.config.get("enabled").is_some() {
                    explicit_group_enabled = true;
                }
                let cleaned = strip_host_arrays(&entry.config);
                if !cleaned.as_object().is_some_and(|m| m.is_empty()) {
                    layers.push((None, cleaned));
                }
            }
        }
    }
    if let Some(entry) = group_configs.get(PLUGIN_NAME) {
        if !explicit_group_enabled && (!entry.enabled || !file_resolved_enabled) {
            layers.push((None, serde_json::json!({ "enabled": entry.enabled })));
        }
    } else if !file_resolved_enabled && !explicit_group_enabled && is_store_scope {
        // Match `plugin.toml` `default_enabled = false` when a store host launches
        // without a config file or explicit `enabled` override.
        layers.push((None, serde_json::json!({ "enabled": false })));
    }
    if let Some(entry) = group_configs.get(MEDIA_GROUP_NAME) {
        if !entry.config.is_null() {
            if !entry.config.is_object() {
                return Err(format!(
                    "invalid [plugins.{MEDIA_GROUP_NAME}] config: expected a table/object"
                ));
            }
            if !entry.config.as_object().is_some_and(|m| m.is_empty()) {
                let wrapped = if entry.config.get("media").is_some() {
                    entry.config.clone()
                } else {
                    serde_json::json!({ "media": entry.config })
                };
                layers.push((None, wrapped));
            }
        }
    }
    let refs: Vec<(Option<&str>, &Value)> =
        layers.iter().map(|(l, v)| (l.as_deref(), v)).collect();
    let mut cfg = FlywheelConfig::from_optional_labeled_layers(&refs)?;
    if cfg.instance_owner.is_none() {
        cfg.instance_owner =
            instance_owner.or_else(|| config::normalize_instance_owner_principal(fallback_owner));
    }
    Ok(cfg)
}

fn build_cleanup_tool(slot: &StoreSlot) -> Func {
    let slot_c = slot.clone();
    Func::tool_typed_with_door(
        "flywheel_cleanup",
        "Idempotently reap finished ephemeral task workers, remove verified-clean completed workspaces inside workspace.root, and prune closed-task scratch directories.",
        DoorClass::TwoWay,
        move |req: CleanupReq, _inp: Input| {
            let slot = slot_c.clone();
            async move {
                let (store, cfg, caller) = run_store_blocking(move || {
                    let store = slot.get_or_open()?;
                    slot.ensure_bridge_allows_delegated_caller(None, true)?;
                    let (cfg, caller) = slot.current_config_and_caller();
                    Ok((store, cfg, caller))
                })
                .await?;
                let report = run_store_cleanup(store.as_ref(), &caller, &cfg, &req).await?;
                Ok(Output {
                    value: serde_json::to_value(&report)
                        .map_err(|e| format!("encode cleanup report: {e}"))?,
                    ..Output::default()
                })
            }
        },
    )
}

fn build_health_run_tool(slot: &StoreSlot) -> Func {
    let slot_c = slot.clone();
    Func::tool_typed_with_door(
        TOOL_FLYWHEEL_HEALTH_RUN,
        "Run configured [flywheel.health.suites] checks, enforce monotonic ratchets, persist snapshots, and emit new fingerprinted findings to human triage.",
        DoorClass::TwoWay,
        move |req: HealthRunReq, _inp: Input| {
            let slot = slot_c.clone();
            async move {
                let (store, cfg, caller) = run_store_blocking(move || {
                    let store = slot.get_or_open()?;
                    slot.ensure_bridge_allows_delegated_caller(None, true)?;
                    let (cfg, caller) = slot.current_config_and_caller();
                    Ok((store, cfg, caller))
                })
                .await?;
                let now_ms = epoch_now_ms();
                let mut report =
                    run_health_suites(Arc::clone(&store), &caller, &cfg, &req, now_ms).await?;
                let suite_id = req.suite_id.clone();
                let report = run_store_blocking(move || {
                    if let Err(e) = reconcile_health_run_report(
                        store.as_ref(),
                        &caller,
                        &cfg,
                        suite_id.as_deref(),
                        now_ms,
                        &mut report,
                    ) {
                        eprintln!("[flywheel] health binding reconciliation failed: {e}");
                    }
                    Ok(report)
                })
                .await?;
                Ok(Output {
                    value: serde_json::to_value(&report)
                        .map_err(|e| format!("encode health run report: {e}"))?,
                    ..Output::default()
                })
            }
        },
    )
}

fn build_health_status_tool(slot: &StoreSlot) -> Func {
    let slot_c = slot.clone();
    Func::tool_typed_with_door(
        TOOL_FLYWHEEL_HEALTH_STATUS,
        "Inspect configured [flywheel.health.suites], metric ratchets, historical trends, and open health triage findings.",
        DoorClass::Read,
        move |_req: Value, _inp: Input| {
            let slot = slot_c.clone();
            async move {
                let report = run_store_blocking(move || {
                    let store = slot.get_or_open_read()?;
                    let (cfg, _) = slot.current_config_and_caller();
                    query_health_status(store.as_ref(), &cfg, epoch_now_ms())
                })
                .await?;
                Ok(Output {
                    value: serde_json::to_value(&report)
                        .map_err(|e| format!("encode health status report: {e}"))?,
                    ..Output::default()
                })
            }
        },
    )
}

fn resolve_media_repo_root(cfg: &FlywheelConfig) -> Option<PathBuf> {
    let brief_root = cfg.media.brief.repo_root.trim();
    if !brief_root.is_empty() && brief_root != "." {
        return Some(PathBuf::from(brief_root));
    }
    cfg.promotion
        .workspace_root
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| cfg.workspace.root.as_deref().map(PathBuf::from))
        .or_else(|| std::env::current_dir().ok())
}

fn store_target_to_wire(target: &StoreTarget) -> String {
    match target {
        StoreTarget::Memory => ":memory:".to_string(),
        StoreTarget::Uri(u) => u.trim().to_string(),
        StoreTarget::Sqlite(p) => p.to_string_lossy().into_owned(),
    }
}

fn build_media_rpc_target(slot: &StoreSlot) -> Result<media_rpc::MediaRpcTarget, String> {
    let spec = lock_or_recover(&slot.inner).1.clone();
    let caller = match slot.existing_store() {
        Some(ref st) => slot.config_and_caller_for_store(st.as_ref())?.1,
        None => spec.caller.clone(),
    };
    let mut extra_env: Vec<(String, String)> = Vec::new();
    if let Some(ref target) = spec.target {
        if spec.is_store_host {
            if let Some(sock) = slot.existing_shared_socket(target) {
                extra_env.push((
                    STORE_SOCKET_ENV.to_string(),
                    sock.to_string_lossy().into_owned(),
                ));
                if let Some(kind) = target_backend_kind(target) {
                    extra_env.push((STORE_SOCKET_BACKEND_ENV.to_string(), kind.as_str().to_string()));
                }
            }
        } else if let Some(sock) = slot.matching_env_socket(target) {
            extra_env.push((
                STORE_SOCKET_ENV.to_string(),
                sock.to_string_lossy().into_owned(),
            ));
            if let Some(kind) = target_backend_kind(target) {
                extra_env.push((STORE_SOCKET_BACKEND_ENV.to_string(), kind.as_str().to_string()));
            }
        }
    } else if let Some(sock) = slot
        .store_socket
        .clone()
        .or_else(|| slot.env_var(STORE_SOCKET_ENV).map(PathBuf::from))
    {
        extra_env.push((
            STORE_SOCKET_ENV.to_string(),
            sock.to_string_lossy().into_owned(),
        ));
        if let Some(backend) = slot.env_var(STORE_SOCKET_BACKEND_ENV) {
            extra_env.push((STORE_SOCKET_BACKEND_ENV.to_string(), backend));
        }
    }
    let repo_root = resolve_media_repo_root(&spec.config);
    Ok(media_rpc::MediaRpcTarget {
        media: spec.config.media,
        repo_root,
        instance_owner_principal: spec.config.instance_owner,
        store_target: spec.target.as_ref().map(store_target_to_wire),
        config_path: spec.cfg_path,
        principal: caller.principal,
        extra_env,
    })
}

fn build_media_poll_tool(
    slot: &StoreSlot,
    peer: &PluginPeerSlot,
    flags: &Arc<Mutex<GroupFlags>>,
) -> Func {
    let slot_c = slot.clone();
    let peer_c = peer.clone();
    let flags_c = Arc::clone(flags);
    Func::tool_typed_with_door(
        TOOL_FLYWHEEL_MEDIA_POLL,
        "Run one public-only media flywheel poll + distillation + GitHub issue filing pass across enabled feeds.",
        DoorClass::TwoWay,
        move |req: MediaPollReq, _inp: Input| {
            let slot = slot_c.clone();
            let peer = peer_c.clone();
            let flags = Arc::clone(&flags_c);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err("flywheel.media group is disabled".to_string());
                }
                let target = build_media_rpc_target(&slot)?;
                let params = serde_json::to_value(&req)
                    .map_err(|e| format!("encode media poll request: {e}"))?;
                let value = media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_POLL,
                    params,
                )
                .await?;
                Ok(Output {
                    value,
                    ..Output::default()
                })
            }
        },
    )
}

fn build_media_ingest_tool(
    slot: &StoreSlot,
    peer: &PluginPeerSlot,
    flags: &Arc<Mutex<GroupFlags>>,
) -> Func {
    let slot_c = slot.clone();
    let peer_c = peer.clone();
    let flags_c = Arc::clone(flags);
    Func::tool_typed_with_door(
        TOOL_FLYWHEEL_MEDIA_INGEST,
        "Manually ingest a single public URL (YouTube, blog, arXiv, GitHub release) into the media flywheel, bypassing pre-filter and backlog cap while preserving leak firewall and daily limits.",
        DoorClass::OneWay,
        move |req: MediaIngestReq, _inp: Input| {
            let slot = slot_c.clone();
            let peer = peer_c.clone();
            let flags = Arc::clone(&flags_c);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err("flywheel.media group is disabled".to_string());
                }
                let target = build_media_rpc_target(&slot)?;
                let params = serde_json::to_value(&req)
                    .map_err(|e| format!("encode media ingest request: {e}"))?;
                let value = media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_INGEST,
                    params,
                )
                .await?;
                Ok(Output {
                    value,
                    ..Output::default()
                })
            }
        },
    )
}

fn build_media_status_tool(
    slot: &StoreSlot,
    peer: &PluginPeerSlot,
    flags: &Arc<Mutex<GroupFlags>>,
) -> Func {
    let slot_c = slot.clone();
    let peer_c = peer.clone();
    let flags_c = Arc::clone(flags);
    Func::tool_typed_with_door(
        TOOL_FLYWHEEL_MEDIA_STATUS,
        "Inspect media flywheel feed cursors, daily budgets, backlog count, precision calibration, and recent proposals.",
        DoorClass::Read,
        move |_req: serde_json::Map<String, Value>, _inp: Input| {
            let slot = slot_c.clone();
            let peer = peer_c.clone();
            let flags = Arc::clone(&flags_c);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err("flywheel.media group is disabled".to_string());
                }
                let target = build_media_rpc_target(&slot)?;
                let value = media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_STATUS,
                    serde_json::json!({}),
                )
                .await?;
                Ok(Output {
                    value,
                    ..Output::default()
                })
            }
        },
    )
}

fn build_media_feedback_tool(
    slot: &StoreSlot,
    peer: &PluginPeerSlot,
    flags: &Arc<Mutex<GroupFlags>>,
) -> Func {
    let slot_c = slot.clone();
    let peer_c = peer.clone();
    let flags_c = Arc::clone(flags);
    Func::tool_typed_with_door(
        TOOL_FLYWHEEL_MEDIA_FEEDBACK,
        "Record manual triage outcome (accepted, landed, rejected with reason, or deferred) on a media_proposal to update per-feed precision calibration.",
        DoorClass::TwoWay,
        move |req: MediaFeedbackReq, _inp: Input| {
            let slot = slot_c.clone();
            let peer = peer_c.clone();
            let flags = Arc::clone(&flags_c);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err("flywheel.media group is disabled".to_string());
                }
                let target = build_media_rpc_target(&slot)?;
                let params = serde_json::to_value(&req)
                    .map_err(|e| format!("encode media feedback request: {e}"))?;
                let value = media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_FEEDBACK,
                    params,
                )
                .await?;
                Ok(Output {
                    value,
                    ..Output::default()
                })
            }
        },
    )
}

fn out_to_event_result(out: Output) -> EventHandleResult {
    let emit = out
        .emit
        .into_iter()
        .map(|em| {
            let targets: Vec<String> = em
                .meta
                .get("targets")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            EmitMsg {
                kind: em.kind,
                payload: em.payload,
                parts: Vec::new(),
                priority: em.priority,
                targets,
            }
        })
        .collect();
    EventHandleResult { state_patch: out.state_patch, emit, ..Default::default() }
}

/// Runs a background loop on a dedicated OS thread with its own `current_thread` Tokio runtime.
///
/// When `flywheel` runs in-process inside the Store daemon, its `Store` handle dials back into the
/// same daemon via synchronous `RpcStoreBackend` calls. Blocking a host Tokio worker stalls a
/// `current_thread` server or traps existing `RpcPeer` tasks in a multi-thread worker's
/// non-stealable `lifo_slot`/`defer` queue until the RPC timeout expires. Dropping the returned
/// future (on `JoinHandle::abort()` or host runtime shutdown) cancels `fut` at its next `.await`.
pub(crate) fn run_on_isolated_runtime<F>(
    name: &'static str,
    fut: F,
) -> impl std::future::Future<Output = ()> + Send + 'static
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let abort = tokio_util::sync::CancellationToken::new();
    let abort_guard = abort.clone().drop_guard();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("[flywheel] {name} runtime init failed: {err}");
                    return;
                }
            };
            rt.block_on(async move {
                tokio::select! {
                    biased;
                    () = abort.cancelled() => {}
                    () = fut => {}
                }
            });
            rt.shutdown_timeout(std::time::Duration::from_secs(1));
            let _ = done_tx.send(());
        });
    if let Err(err) = spawned {
        eprintln!("[flywheel] failed to spawn {name} thread: {err}");
    }
    async move {
        let _abort_guard = abort_guard;
        let _ = done_rx.await;
    }
}

/// Returns `true` when a `store.commit.after` `StoreEvent` may affect `PromoteTrain` work.
/// Fails open when `kind` or `payload.tags` is absent; `poll_interval_ms` remains the fallback.
fn should_wake_promote_train(event: &Value) -> bool {
    let Some(kind) = event.get("kind").and_then(Value::as_str).map(str::trim) else {
        return true;
    };
    if kind.is_empty() || kind.starts_with("task.") || kind.starts_with("review.") {
        return true;
    }
    if kind == StoreEventKind::EdgePut.as_str()
        && event
            .get("payload")
            .and_then(|p| p.get("kind"))
            .and_then(Value::as_str)
            == Some("requests_changes")
    {
        return true;
    }
    if kind != StoreEventKind::NodePut.as_str()
        && kind != StoreEventKind::NodeTagsAdded.as_str()
        && kind != StoreEventKind::NodeTagsRemoved.as_str()
    {
        return false;
    }
    match event.get("payload").and_then(|p| p.get("tags")).and_then(Value::as_array) {
        Some(tags) => tags
            .iter()
            .any(|t| t.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case(channel::TAG_TASK))),
        None => true,
    }
}

fn map_triage_err_to_rpc(err: TriageRpcError) -> RpcError {
    match err {
        TriageRpcError::PermissionDenied(m) => RpcError::new(RpcErrorCode::Forbidden, m),
        TriageRpcError::Conflict(m) => RpcError::new(RpcErrorCode::PreconditionFailed, m),
        TriageRpcError::NotFound(m) => RpcError::new(RpcErrorCode::NotFound, m),
        TriageRpcError::InvalidParams(m) => RpcError::new(RpcErrorCode::InvalidParams, m),
        TriageRpcError::Internal(m) => RpcError::new(RpcErrorCode::InternalError, m),
    }
}

fn map_control_err_to_rpc(err: ControlError) -> RpcError {
    let body = err.to_json_body();
    match err {
        ControlError::PermissionDenied(m) => {
            RpcError::with_data(RpcErrorCode::Forbidden, m, body)
        }
        ControlError::InvalidParams { message, .. } => {
            RpcError::with_data(RpcErrorCode::InvalidParams, message, body)
        }
        ControlError::NotFound(m) => RpcError::with_data(RpcErrorCode::NotFound, m, body),
        ControlError::Conflict { message, .. } => {
            RpcError::with_data(RpcErrorCode::PreconditionFailed, message, body)
        }
        ControlError::Internal(m) => RpcError::with_data(RpcErrorCode::InternalError, m, body),
    }
}

fn sync_promote_train_lifecycle(
    train_slot: &Arc<Mutex<Option<(PromoteTrain, tokio_util::sync::DropGuard)>>>,
    train_booting: &Arc<std::sync::atomic::AtomicBool>,
    slot: &StoreSlot,
    cfg_slot: &Arc<RwLock<FlywheelConfig>>,
    flags: GroupFlags,
) {
    let (cfg, caller) = slot.current_config_and_caller();
    let privileged = is_privileged_caller(&caller)
        && flags.landing_gate_enabled
        && (slot.is_store_host() || slot.is_preconfigured());
    if cfg.pure_store || !privileged || !cfg.has_promote_train_commands() {
        drop(lock_or_recover(train_slot).take());
        return;
    }
    {
        let mut guard = lock_or_recover(train_slot);
        if let Some((ref train, _)) = *guard {
            train.notify_wake();
            return;
        }
        if let Some(store) = slot.existing_store() {
            let (cfg_now, caller_now) = slot.current_config_and_caller();
            if cfg_now.pure_store || !is_privileged_caller(&caller_now) {
                return;
            }
            let train = PromoteTrain::new(store, caller_now, Arc::clone(cfg_slot));
            let stop = tokio_util::sync::CancellationToken::new();
            train.clone().spawn_loop(stop.clone());
            *guard = Some((train, stop.drop_guard()));
            return;
        }
    }
    if train_booting
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_ok()
    {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let slot_bg = slot.clone();
            let cfg_bg = Arc::clone(cfg_slot);
            let train_bg = Arc::clone(train_slot);
            let booting_bg = Arc::clone(train_booting);
            handle.spawn(async move {
                struct ResetBool(Arc<std::sync::atomic::AtomicBool>);
                impl Drop for ResetBool {
                    fn drop(&mut self) {
                        self.0.store(false, std::sync::atomic::Ordering::Release);
                    }
                }
                let _reset = ResetBool(booting_bg);
                for attempt in 0..10 {
                    if slot_bg.can_backfill_on_hello() {
                        break;
                    }
                    if attempt == 9 {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                let opened = tokio::task::spawn_blocking(move || {
                    let res = slot_bg.get_or_open_inner(true);
                    (slot_bg, res)
                })
                .await;
                if let Ok((slot_bg, Ok(store))) = opened {
                    let (cfg_now, caller_now) = slot_bg.current_config_and_caller();
                    if !cfg_now.pure_store
                        && is_privileged_caller(&caller_now)
                        && flags.landing_gate_enabled
                        && (slot_bg.is_store_host() || slot_bg.is_preconfigured())
                        && cfg_now.has_promote_train_commands()
                    {
                        let mut guard = lock_or_recover(&train_bg);
                        if guard.is_none() {
                            let train = PromoteTrain::new(store, caller_now, cfg_bg);
                            let stop = tokio_util::sync::CancellationToken::new();
                            train.clone().spawn_loop(stop.clone());
                            *guard = Some((train, stop.drop_guard()));
                        }
                    }
                }
            });
        } else {
            train_booting.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

fn sync_source_pipeline_lifecycle(
    pipeline_slot: &Arc<Mutex<Option<(FlywheelPipeline, tokio_util::sync::DropGuard)>>>,
    pipeline_booting: &Arc<std::sync::atomic::AtomicBool>,
    slot: &StoreSlot,
    cfg_slot: &Arc<RwLock<FlywheelConfig>>,
    peer: &PluginPeerSlot,
    flags: GroupFlags,
) {
    let (cfg, caller) = slot.current_config_and_caller();
    let should_run = !cfg.pure_store
        && is_privileged_caller(&caller)
        && flags.channel_enabled
        && (slot.is_store_host() || slot.is_preconfigured())
        && (cfg.has_source_pipeline_configs() || cfg.has_health_suites_configured());
    if !should_run {
        drop(lock_or_recover(pipeline_slot).take());
        return;
    }
    if lock_or_recover(pipeline_slot).is_some() {
        return;
    }
    if let Some(store) = slot.existing_store() {
        let (cfg_now, caller_now) = slot.current_config_and_caller();
        if cfg_now.pure_store || !is_privileged_caller(&caller_now) {
            return;
        }
        let mut guard = lock_or_recover(pipeline_slot);
        if guard.is_none() {
            let pipe = FlywheelPipeline::new(store, caller_now, Arc::clone(cfg_slot))
                .with_peer_slot(peer.clone());
            let stop = tokio_util::sync::CancellationToken::new();
            pipe.clone().spawn_loop(stop.clone());
            *guard = Some((pipe, stop.drop_guard()));
            return;
        }
    }
    if pipeline_booting
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_ok()
    {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let slot_bg = slot.clone();
            let cfg_bg = Arc::clone(cfg_slot);
            let pipe_bg = Arc::clone(pipeline_slot);
            let booting_bg = Arc::clone(pipeline_booting);
            let peer_bg = peer.clone();
            handle.spawn(async move {
                struct ResetBool(Arc<std::sync::atomic::AtomicBool>);
                impl Drop for ResetBool {
                    fn drop(&mut self) {
                        self.0.store(false, std::sync::atomic::Ordering::Release);
                    }
                }
                let _reset = ResetBool(booting_bg);
                for attempt in 0..10 {
                    if slot_bg.can_backfill_on_hello() {
                        break;
                    }
                    if attempt == 9 {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                let opened = tokio::task::spawn_blocking(move || {
                    let res = slot_bg.get_or_open_inner(true);
                    (slot_bg, res)
                })
                .await;
                if let Ok((slot_bg, Ok(store))) = opened {
                    let (cfg_now, caller_now) = slot_bg.current_config_and_caller();
                    if !cfg_now.pure_store
                        && is_privileged_caller(&caller_now)
                        && flags.channel_enabled
                        && (slot_bg.is_store_host() || slot_bg.is_preconfigured())
                        && (cfg_now.has_source_pipeline_configs()
                            || cfg_now.has_health_suites_configured())
                    {
                        let mut guard = lock_or_recover(&pipe_bg);
                        if guard.is_none() {
                            let pipe = FlywheelPipeline::new(store, caller_now, cfg_bg)
                                .with_peer_slot(peer_bg);
                            let stop = tokio_util::sync::CancellationToken::new();
                            pipe.clone().spawn_loop(stop.clone());
                            *guard = Some((pipe, stop.drop_guard()));
                        }
                    }
                }
            });
        } else {
            pipeline_booting.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

fn sync_media_poller_lifecycle(
    poller_stop: &Arc<Mutex<Option<tokio_util::sync::DropGuard>>>,
    slot: &StoreSlot,
    peer: &PluginPeerSlot,
    flags: GroupFlags,
    restart_if_running: bool,
) {
    let (cfg, caller) = slot.current_config_and_caller();
    let should_run = !cfg.pure_store
        && is_privileged_caller(&caller)
        && cfg.enabled
        && flags.media_enabled
        && cfg.media.enabled
        && !cfg.media.feeds.is_empty()
        && (slot.is_store_host() || slot.is_preconfigured());

    let mut guard = lock_or_recover(poller_stop);
    if !should_run {
        let _ = guard.take();
        return;
    }
    if guard.is_some() {
        if !restart_if_running {
            return;
        }
        let _ = guard.take();
    }
    if slot.existing_store().is_some() {
        let (cfg_now, caller_now) = slot.current_config_and_caller();
        if cfg_now.pure_store || !is_privileged_caller(&caller_now) {
            return;
        }
        let Ok(target) = build_media_rpc_target(slot) else {
            return;
        };
        let stop = tokio_util::sync::CancellationToken::new();
        media_rpc::spawn_media_poller_rpc_loop(target, peer.clone(), stop.clone());
        *guard = Some(stop.drop_guard());
    }
}

fn build_plugin_from_slot(mut slot: StoreSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::new();
    slot.peer_slot = Some(peer_slot.clone());
    let cfg_slot = Arc::new(RwLock::new(FlywheelConfig::default()));
    let flags_slot = Arc::new(Mutex::new(GroupFlags::default()));
    let cfg_path_slot: Arc<Mutex<(Option<PathBuf>, HostContext)>> =
        Arc::new(Mutex::new((None, HostContext::default())));
    let train_slot: Arc<Mutex<Option<(PromoteTrain, tokio_util::sync::DropGuard)>>> =
        Arc::new(Mutex::new(None));
    let train_booting = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pipeline_slot: Arc<Mutex<Option<(FlywheelPipeline, tokio_util::sync::DropGuard)>>> =
        Arc::new(Mutex::new(None));
    let pipeline_booting = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let media_poller_stop: Arc<Mutex<Option<tokio_util::sync::DropGuard>>> =
        Arc::new(Mutex::new(None));

    let before_cb = CallbackDecl {
        pattern: EVENT_STORE_COMMIT_BEFORE.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Full,
        include_state: true,
        timeout_ms: Some(15_000),
        ..CallbackDecl::default()
    };
    let after_cb = CallbackDecl {
        pattern: EVENT_STORE_COMMIT_AFTER.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Full,
        include_state: true,
        ..CallbackDecl::default()
    };
    let reload_cbs = vec![before_cb.clone(), after_cb.clone()];
    let tool_func = build_cleanup_tool(&slot);
    let health_run_tool = build_health_run_tool(&slot);
    let health_status_tool = build_health_status_tool(&slot);
    let media_poll_tool = build_media_poll_tool(&slot, &peer_slot, &flags_slot);
    let media_ingest_tool = build_media_ingest_tool(&slot, &peer_slot, &flags_slot);
    let media_status_tool = build_media_status_tool(&slot, &peer_slot, &flags_slot);
    let media_feedback_tool = build_media_feedback_tool(&slot, &peer_slot, &flags_slot);
    let reload_tools: Vec<ToolDecl> = vec![
        tool_decl_from_func(&tool_func, None),
        tool_decl_from_func(&health_run_tool, None),
        tool_decl_from_func(&health_status_tool, None),
        tool_decl_from_func(&media_poll_tool, None),
        tool_decl_from_func(&media_ingest_tool, None),
        tool_decl_from_func(&media_status_tool, None),
        tool_decl_from_func(&media_feedback_tool, None),
    ];

    let slot_hello = slot.clone();
    let slot_reload = slot.clone();
    let slot_rpc = slot.clone();
    let slot_sync_rpc = slot.clone();
    let slot_triage_rpc = slot.clone();
    let slot_control_rpc = slot.clone();
    let slot_findings_rpc = slot.clone();
    let slot_sources_rpc = slot.clone();
    let slot_hrun_rpc = slot.clone();
    let slot_hstatus_rpc = slot.clone();
    let slot_slstatus_rpc = slot.clone();
    let slot_mpoll_rpc = slot.clone();
    let slot_mingest_rpc = slot.clone();
    let slot_mstatus_rpc = slot.clone();
    let slot_mfeedback_rpc = slot.clone();
    let slot_mpromote_rpc = slot.clone();
    let slot_ev = slot.clone();
    let cfg_hello = Arc::clone(&cfg_slot);
    let cfg_reload = Arc::clone(&cfg_slot);
    let cfg_ev = Arc::clone(&cfg_slot);
    let flags_hello = Arc::clone(&flags_slot);
    let flags_reload = Arc::clone(&flags_slot);
    let flags_ev = Arc::clone(&flags_slot);
    let flags_sync_rpc = Arc::clone(&flags_slot);
    let flags_mpoll_rpc = Arc::clone(&flags_slot);
    let flags_mingest_rpc = Arc::clone(&flags_slot);
    let flags_mstatus_rpc = Arc::clone(&flags_slot);
    let flags_mfeedback_rpc = Arc::clone(&flags_slot);
    let flags_mpromote_rpc = Arc::clone(&flags_slot);
    let path_hello = Arc::clone(&cfg_path_slot);
    let path_reload = Arc::clone(&cfg_path_slot);
    let train_hello = Arc::clone(&train_slot);
    let train_reload = Arc::clone(&train_slot);
    let train_ev = Arc::clone(&train_slot);
    let train_control = Arc::clone(&train_slot);
    let booting_hello = Arc::clone(&train_booting);
    let booting_reload = Arc::clone(&train_booting);
    let booting_ev = Arc::clone(&train_booting);
    let pipe_hello = Arc::clone(&pipeline_slot);
    let pipe_reload = Arc::clone(&pipeline_slot);
    let pipe_booting_hello = Arc::clone(&pipeline_booting);
    let pipe_booting_reload = Arc::clone(&pipeline_booting);
    let media_stop_hello = Arc::clone(&media_poller_stop);
    let media_stop_reload = Arc::clone(&media_poller_stop);
    let peer_hello = peer_slot.clone();
    let peer_reload = peer_slot.clone();
    let peer_ev = peer_slot.clone();
    let peer_triage_rpc = peer_slot.clone();
    let peer_sources_rpc = peer_slot.clone();
    let peer_mpoll_rpc = peer_slot.clone();
    let peer_mingest_rpc = peer_slot.clone();
    let peer_mstatus_rpc = peer_slot.clone();
    let peer_mfeedback_rpc = peer_slot.clone();
    let peer_mpromote_rpc = peer_slot.clone();

    let initial_tools = reload_tools.clone();
    let tool_funcs = [
        tool_func,
        health_run_tool,
        health_status_tool,
        media_poll_tool,
        media_ingest_tool,
        media_status_tool,
        media_feedback_tool,
    ];
    let tool_map: Arc<BTreeMap<String, Func>> = Arc::new(
        tool_funcs
            .into_iter()
            .map(|f| (f.name.clone(), f))
            .collect(),
    );
    let peer_for_tools = peer_slot.clone();

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot)
        .config::<FlywheelConfig>()
        .callbacks([before_cb, after_cb])
        .tool_decls_extend(initial_tools)
        .on_tool_call(
            move |params: ToolCallEnvelope, cancel: tokio_util::sync::CancellationToken| {
                let tool_map = Arc::clone(&tool_map);
                let slot_tool = peer_for_tools.clone();
                async move {
                    let Some(func) = tool_map.get(&params.name).cloned() else {
                        return Err(RpcError::new(
                            RpcErrorCode::MethodNotFound,
                            format!("{PLUGIN_NAME}: unknown tool '{}'", params.name),
                        ));
                    };
                    let mut inp = Input::new(
                        params.name,
                        impromptu_core::Event::new("tool.call", params.args),
                        params.turn,
                    );
                    let mut ctx = Context::default();
                    ctx.cancel = cancel;
                    if !params.trusted.is_empty() {
                        ctx.set_trusted_map(Arc::new(params.trusted));
                    }
                    inp = inp.with_ctx(Arc::new(ctx));
                    let state_fn: StateFn = Arc::new(move |key: String| {
                        let slot_tool = slot_tool.clone();
                        Box::pin(async move {
                            slot_tool.state_get(key).await.map_err(|e| e.message)
                        })
                    });
                    let out = func
                        .invoke(inp, Some(state_fn))
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    let parts = out.parts();
                    let text = match &out.value {
                        Value::Null => None,
                        Value::String(s) => Some(s.clone()),
                        other => Some(other.to_string()),
                    };
                    Ok(ToolCallResult {
                        text,
                        parts,
                        state_patch: out.state_patch,
                    })
                }
            },
        )
        .on_hello(move |params, reply, _| {
            let flags = resolve_group_flags(&params.group_configs);
            *lock_or_recover(&flags_hello) = flags;
            let cfg_path = params
                .host
                .config_path
                .clone()
                .or_else(|| slot_hello.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
            let stack_env = slot_hello.env_var(STACK_ENV_VAR);
            let fallback_owner = slot_hello
                .env_var("USER")
                .or_else(|| slot_hello.env_var("LOGNAME"));
            let mut cfg = resolve_flywheel_config(
                cfg_path.as_deref(),
                stack_env.as_deref(),
                fallback_owner.as_deref(),
                &params.host,
                &params.config,
                &params.group_configs,
            )
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            apply_pure_store_env(
                &mut cfg,
                slot_hello.env_var(ENV_FLYWHEEL_PURE_STORE).as_deref(),
            )
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            // `[[groups]] name = "flywheel"` owns the single canonical `plugins.flywheel.enabled`
            // toggle, so omit `enabled` from dynamic `HelloReply.config_schema.properties`.
            if let Some(props) = reply
                .config_schema
                .as_mut()
                .and_then(|s| s.get_mut("properties"))
                .and_then(Value::as_object_mut)
            {
                props.remove("enabled");
            }
            let pure_store = cfg.pure_store;
            let has_train = !pure_store && cfg.has_promote_train_commands();
            reply.events.retain(|cb| match cb.pattern.as_str() {
                EVENT_STORE_COMMIT_BEFORE => flags.landing_gate_enabled,
                EVENT_STORE_COMMIT_AFTER => {
                    (flags.cleanup_enabled && !pure_store)
                        || flags.channel_enabled
                        || flags.shift_left_enabled
                        || (has_train && flags.landing_gate_enabled)
                }
                _ => true,
            });
            if !flags.agent_enabled {
                reply.tools.retain(|t| {
                    flags.media_enabled && t.name.starts_with("flywheel_media_")
                });
            } else if !flags.media_enabled {
                reply.tools.retain(|t| !t.name.starts_with("flywheel_media_"));
            }
            *lock_or_recover(&path_hello) = (cfg_path, params.host.clone());
            *cfg_hello.write().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
            if slot_hello.is_preconfigured() {
                slot_hello
                    .update_config(cfg)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                sync_promote_train_lifecycle(
                    &train_hello,
                    &booting_hello,
                    &slot_hello,
                    &cfg_hello,
                    flags,
                );
                sync_source_pipeline_lifecycle(
                    &pipe_hello,
                    &pipe_booting_hello,
                    &slot_hello,
                    &cfg_hello,
                    &peer_hello,
                    flags,
                );
                sync_media_poller_lifecycle(
                    &media_stop_hello,
                    &slot_hello,
                    &peer_hello,
                    flags,
                    false,
                );
            } else {
                let should_backfill = flags.channel_enabled && cfg.enabled;
                let has_train_cmds = cfg.has_promote_train_commands();
                let has_src_pipe =
                    cfg.has_source_pipeline_configs() || cfg.has_health_suites_configured();
                let should_media_poll = !pure_store
                    && cfg.enabled
                    && flags.media_enabled
                    && cfg.media.enabled
                    && !cfg.media.feeds.is_empty()
                    && slot_hello.is_store_host();
                slot_hello.capture_runtime_handle();
                slot_hello
                    .configure_from_hello(&params, cfg)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let should_reconcile_disabled_channel = !pure_store
                    && !should_backfill
                    && flags.manages_channel
                    && slot_hello.is_store_host();
                let should_train = !pure_store
                    && has_train_cmds
                    && flags.landing_gate_enabled
                    && slot_hello.is_store_host();
                let should_pipe = !pure_store
                    && has_src_pipe
                    && flags.channel_enabled
                    && slot_hello.is_store_host();
                if should_backfill
                    || should_reconcile_disabled_channel
                    || should_train
                    || should_pipe
                    || should_media_poll
                {
                    let slot_bg = slot_hello.clone();
                    let flags_bg = Arc::clone(&flags_hello);
                    let cfg_bg = Arc::clone(&cfg_hello);
                    let train_bg = Arc::clone(&train_hello);
                    let booting_bg = Arc::clone(&booting_hello);
                    let pipe_bg = Arc::clone(&pipe_hello);
                    let pipe_booting_bg = Arc::clone(&pipe_booting_hello);
                    let media_stop_bg = Arc::clone(&media_stop_hello);
                    let peer_bg = peer_hello.clone();
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            tokio::task::yield_now().await;
                            // Wait briefly for the shared Store Unix socket if the Store host is still
                            // binding its listener during concurrent plugin startup.
                            for attempt in 0..10 {
                                if slot_bg.can_backfill_on_hello() {
                                    break;
                                }
                                if attempt == 9 {
                                    return;
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            }
                            let opened = tokio::task::spawn_blocking(move || {
                                let res = slot_bg.get_or_open_inner(true);
                                (slot_bg, res)
                            })
                            .await;
                            if let Ok((slot_bg, Ok(store))) = opened {
                                if should_backfill || should_reconcile_disabled_channel {
                                    let slot_sync = slot_bg.clone();
                                    let flags_sync = Arc::clone(&flags_bg);
                                    let _ = tokio::task::spawn_blocking(move || {
                                        let (mut cfg, caller) = slot_sync.current_config_and_caller();
                                        if !is_privileged_caller(&caller) {
                                            return;
                                        }
                                        cfg.enabled = cfg.enabled
                                            && lock_or_recover(&flags_sync).channel_enabled;
                                        let req = if cfg.enabled {
                                            ChannelSyncReq::default()
                                        } else {
                                            // Reconcile stale legacy channel nodes to disabled without
                                            // seeding `channel:imp::flywheel` on a fresh store.
                                            match store.node_get(FLYWHEEL_CHANNEL_NODE_ID) {
                                                Ok(Some(n)) if !n.deleted => {
                                                    ChannelSyncReq { metadata_only: true }
                                                }
                                                Ok(_) => return,
                                                Err(e) => {
                                                    eprintln!(
                                                        "[flywheel] startup channel lookup failed: {e}"
                                                    );
                                                    return;
                                                }
                                            }
                                        };
                                        if let Err(e) = sync_store_channel(
                                            store.as_ref(),
                                            &caller,
                                            &cfg,
                                            &req,
                                        ) {
                                            eprintln!(
                                                "[flywheel] startup channel sync failed: {e}"
                                            );
                                        }
                                    })
                                    .await;
                                }
                                let flags_now = *lock_or_recover(&flags_bg);
                                sync_promote_train_lifecycle(
                                    &train_bg,
                                    &booting_bg,
                                    &slot_bg,
                                    &cfg_bg,
                                    flags_now,
                                );
                                sync_source_pipeline_lifecycle(
                                    &pipe_bg,
                                    &pipe_booting_bg,
                                    &slot_bg,
                                    &cfg_bg,
                                    &peer_bg,
                                    flags_now,
                                );
                                sync_media_poller_lifecycle(
                                    &media_stop_bg,
                                    &slot_bg,
                                    &peer_bg,
                                    flags_now,
                                    false,
                                );
                            } else if let Ok((_, Err(e))) = opened {
                                eprintln!("[flywheel] startup store open skipped: {e}");
                            }
                        });
                    }
                }
            }
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let slot_reload = slot_reload.clone();
            let cfg_reload = Arc::clone(&cfg_reload);
            let flags_reload = Arc::clone(&flags_reload);
            let path_reload = Arc::clone(&path_reload);
            let train_reload = Arc::clone(&train_reload);
            let booting_reload = Arc::clone(&booting_reload);
            let pipe_reload = Arc::clone(&pipe_reload);
            let pipe_booting_reload = Arc::clone(&pipe_booting_reload);
            let media_stop_reload = Arc::clone(&media_stop_reload);
            let peer_reload = peer_reload.clone();
            let reload_tools = reload_tools.clone();
            let reload_cbs = reload_cbs.clone();
            async move {
                let flags = if params.group_configs.is_empty() {
                    *lock_or_recover(&flags_reload)
                } else {
                    resolve_group_flags(&params.group_configs)
                };
                let (cfg_path, host) = lock_or_recover(&path_reload).clone();
                let stack_env = slot_reload.env_var(STACK_ENV_VAR);
                let fallback_owner = slot_reload
                    .env_var("USER")
                    .or_else(|| slot_reload.env_var("LOGNAME"));
                let mut cfg = resolve_flywheel_config(
                    cfg_path.as_deref(),
                    stack_env.as_deref(),
                    fallback_owner.as_deref(),
                    &host,
                    &params.config,
                    &params.group_configs,
                )
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                apply_pure_store_env(
                    &mut cfg,
                    slot_reload.env_var(ENV_FLYWHEEL_PURE_STORE).as_deref(),
                )
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let pure_store = cfg.pure_store;
                let has_train = !pure_store && cfg.has_promote_train_commands();
                *lock_or_recover(&flags_reload) = flags;
                *cfg_reload.write().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
                slot_reload
                    .update_config(cfg.clone())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                sync_promote_train_lifecycle(
                    &train_reload,
                    &booting_reload,
                    &slot_reload,
                    &cfg_reload,
                    flags,
                );
                sync_source_pipeline_lifecycle(
                    &pipe_reload,
                    &pipe_booting_reload,
                    &slot_reload,
                    &cfg_reload,
                    &peer_reload,
                    flags,
                );
                sync_media_poller_lifecycle(
                    &media_stop_reload,
                    &slot_reload,
                    &peer_reload,
                    flags,
                    true,
                );

                if let Some(store) = slot_reload.existing_store() {
                    let (_, caller) = slot_reload.current_config_and_caller();
                    if is_privileged_caller(&caller)
                        && (flags.manages_channel || slot_reload.is_store_host())
                    {
                        let mut eff_cfg = cfg;
                        eff_cfg.enabled = eff_cfg.enabled && flags.channel_enabled;
                        let _ = tokio::task::spawn_blocking(move || {
                            sync_store_channel(
                                store.as_ref(),
                                &caller,
                                &eff_cfg,
                                &ChannelSyncReq { metadata_only: true },
                            )
                        })
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    }
                }

                let mut active_groups = Vec::new();
                if flags.agent_enabled {
                    active_groups.push(PLUGIN_NAME.to_string());
                }
                if flags.landing_gate_enabled {
                    active_groups.push(LANDING_GATE_NAME.to_string());
                }
                if flags.cleanup_enabled {
                    active_groups.push(CLEANUP_GROUP_NAME.to_string());
                }
                if flags.channel_enabled {
                    active_groups.push(CHANNEL_GROUP_NAME.to_string());
                }
                if flags.media_enabled {
                    active_groups.push(MEDIA_GROUP_NAME.to_string());
                }
                if flags.shift_left_enabled {
                    active_groups.push(SHIFT_LEFT_GROUP_NAME.to_string());
                }
                let tools: Vec<ToolDecl> = reload_tools
                    .into_iter()
                    .filter(|t| {
                        if t.name.starts_with("flywheel_media_") {
                            flags.media_enabled
                        } else {
                            flags.agent_enabled
                        }
                    })
                    .collect();
                let events = reload_cbs
                    .into_iter()
                    .filter(|cb| match cb.pattern.as_str() {
                        EVENT_STORE_COMMIT_BEFORE => flags.landing_gate_enabled,
                        EVENT_STORE_COMMIT_AFTER => {
                            (flags.cleanup_enabled && !pure_store)
                                || flags.channel_enabled
                                || flags.shift_left_enabled
                                || has_train
                        }
                        _ => true,
                    })
                    .collect();
                Ok(ConfigReloadResult { ok: true, active_groups, tools, events })
            }
        })
        .on_event_handle(move |ev: EventParams| {
            let slot_ev = slot_ev.clone();
            let cfg_ev = Arc::clone(&cfg_ev);
            let flags_ev = Arc::clone(&flags_ev);
            let train_ev = Arc::clone(&train_ev);
            let booting_ev = Arc::clone(&booting_ev);
            let peer_ev = peer_ev.clone();
            async move {
                let flags = *lock_or_recover(&flags_ev);
                let cfg = cfg_ev.read().unwrap_or_else(|e| e.into_inner()).clone();
                let state_fn: StateFn =
                    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
                        let peer = peer_ev.clone();
                        Box::pin(
                            async move { peer.state_get(&key).await.map_err(|e| e.to_string()) },
                        )
                    });
                match ev.kind.as_str() {
                    EVENT_STORE_COMMIT_BEFORE if flags.landing_gate_enabled => {
                        let meta = ev.payload.get("meta").unwrap_or(&Value::Null);
                        let out = LandingGate::new(cfg)
                            .on_before_with_meta(&ev.payload, meta, &state_fn)
                            .await
                            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                        Ok(out_to_event_result(out))
                    }
                    EVENT_STORE_COMMIT_AFTER
                        if flags.channel_enabled
                            || (flags.cleanup_enabled && !cfg.pure_store)
                            || flags.shift_left_enabled
                            || (!cfg.pure_store && cfg.has_promote_train_commands()) =>
                    {
                        if !cfg.pure_store && cfg.has_promote_train_commands() {
                            let should_wake = should_wake_promote_train(&ev.payload);
                            let running = {
                                if let Some((ref train, _)) = *lock_or_recover(&train_ev) {
                                    if should_wake {
                                        train.notify_wake();
                                    }
                                    true
                                } else {
                                    false
                                }
                            };
                            if !running {
                                sync_promote_train_lifecycle(
                                    &train_ev,
                                    &booting_ev,
                                    &slot_ev,
                                    &cfg_ev,
                                    flags,
                                );
                            }
                        }
                        let mut merged = Output::default();
                        if flags.channel_enabled {
                            let ch_out = ChannelPopulator::new(cfg.clone())
                                .on_after(&ev.payload, &state_fn)
                                .await
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            merged.emit.extend(ch_out.emit);
                        }
                        if flags.cleanup_enabled && !cfg.pure_store {
                            let cl_out = WorkspaceCleaner::new(cfg.clone())
                                .on_after(&ev.payload, &state_fn)
                                .await
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            merged.emit.extend(cl_out.emit);
                        }
                        if flags.shift_left_enabled {
                            let sl_out = ShiftLeftSubscriber::new(cfg)
                                .on_after(&ev.payload, &state_fn, shift_left_now_ms())
                                .await
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            merged.emit.extend(sl_out.emit);
                        }
                        Ok(out_to_event_result(merged))
                    }
                    _ => Ok(EventHandleResult::default()),
                }
            }
        })
        .rpc_method(METHOD_FLYWHEEL_CLEANUP, move |req: CleanupReq| {
            let slot = slot_rpc.clone();
            async move {
                let (store, cfg, caller) = tokio::task::spawn_blocking(move || {
                    let store = slot.get_or_open().map_err(flywheel_store_rpc_err)?;
                    slot.ensure_bridge_allows_delegated_caller(None, true)
                        .map_err(flywheel_store_rpc_err)?;
                    let (cfg, caller) = slot.current_config_and_caller();
                    Ok::<_, RpcError>((store, cfg, caller))
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
                run_store_cleanup(store.as_ref(), &caller, &cfg, &req)
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_FLYWHEEL_CHANNEL_SYNC, move |req: ChannelSyncReq| {
            let slot = slot_sync_rpc.clone();
            let flags_sync = Arc::clone(&flags_sync_rpc);
            async move {
                tokio::task::spawn_blocking(move || {
                    let store = slot.get_or_open().map_err(flywheel_store_rpc_err)?;
                    slot.ensure_bridge_allows_delegated_caller(None, true)
                        .map_err(flywheel_store_rpc_err)?;
                    let (mut cfg, caller) = slot.current_config_and_caller();
                    let flags = *lock_or_recover(&flags_sync);
                    if flags.manages_channel || slot.is_store_host() {
                        cfg.enabled = cfg.enabled && flags.channel_enabled;
                    }
                    sync_store_channel(store.as_ref(), &caller, &cfg, &req)
                        .map_err(flywheel_exec_rpc_err)
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            }
        })
        .rpc_method(METHOD_FLYWHEEL_TRIAGE, move |input: TriageRpcInput| {
            let slot = slot_triage_rpc.clone();
            let peer = peer_triage_rpc.clone();
            async move {
                let store_path_opt = input.store_path.clone();
                let is_list = input.base.action == TriageAction::List;
                let need = if is_list {
                    StoreAccessNeed::Read
                } else {
                    StoreAccessNeed::Write
                };
                let delegated = input.base.caller_principal.clone();
                let (store, cfg, caller, is_trusted_host) = tokio::task::spawn_blocking(move || {
                    let store = slot
                        .open_store_for_triage_with_need(store_path_opt.as_deref(), need)
                        .map_err(flywheel_store_rpc_err)?;
                    slot.ensure_bridge_allows_delegated_caller(delegated.as_deref(), !is_list)
                        .map_err(flywheel_store_rpc_err)?;
                    let (cfg, caller) = slot
                        .config_and_caller_for_store(store.as_ref())
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    Ok::<_, RpcError>((store, cfg, caller, slot.is_trusted_triage_host()))
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;

                let req = input.base;
                let detailed = input.detailed;
                let source_filter = input.source_filter;
                let ext_opts = TriageMutationOpts {
                    priority: input.priority,
                    expected_version: input.expected_version,
                    note: input.note,
                    client_op_id: input.client_op_id.clone(),
                };

                if detailed && req.action == TriageAction::List {
                    let store_b = store.clone();
                    let cfg_b = cfg.clone();
                    let status_b = req.status_filter.clone();
                    let source_b = source_filter.clone();
                    let payload = tokio::task::spawn_blocking(move || {
                        build_triage_list_payload(
                            store_b.as_ref(),
                            &cfg_b,
                            status_b.as_deref(),
                            source_b.as_deref(),
                        )
                        .map_err(|err| RpcError::new(RpcErrorCode::InvalidParams, err.to_string()))
                    })
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
                    return Ok(TriageRpcOutput {
                        base: TriageResp {
                            ok: true,
                            changed: false,
                            binding: None,
                            bindings: Vec::new(),
                        },
                        receipt: None,
                        ui_payload: Some(payload),
                    });
                }

                let store_for_triage = store.clone();
                let cfg_for_triage = cfg.clone();
                let caller_for_triage = caller.clone();
                let req_for_triage = req.clone();
                enum TriageCallOutcome {
                    Resp(Box<TriageExtOutcome>),
                    ConflictPayload(Value),
                }
                let outcome = tokio::task::spawn_blocking(move || {
                    match handle_triage_rpc_ext(
                        store_for_triage.as_ref(),
                        &caller_for_triage,
                        is_trusted_host,
                        &cfg_for_triage,
                        &req_for_triage,
                        &ext_opts,
                    ) {
                        Ok(ext) => Ok(TriageCallOutcome::Resp(Box::new(ext))),
                        Err(TriageRpcError::Conflict(m)) if detailed => {
                            let bid = req_for_triage.binding_id.as_deref().unwrap_or("");
                            let payload = build_triage_conflict_payload(
                                store_for_triage.as_ref(),
                                &cfg_for_triage,
                                bid,
                                req_for_triage.expected_revision.as_deref(),
                                &m,
                            );
                            Ok(TriageCallOutcome::ConflictPayload(payload))
                        }
                        Err(err) => Err(map_triage_err_to_rpc(err)),
                    }
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;

                let mut ext = match outcome {
                    TriageCallOutcome::ConflictPayload(payload) => {
                        return Ok(TriageRpcOutput {
                            base: TriageResp {
                                ok: false,
                                changed: false,
                                binding: None,
                                bindings: Vec::new(),
                            },
                            receipt: None,
                            ui_payload: Some(payload),
                        });
                    }
                    TriageCallOutcome::Resp(r) => *r,
                };

                let exec_caller = if is_trusted_host {
                    req.caller_principal
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .and_then(|s| Caller::from_external(s).ok())
                        .unwrap_or_else(|| caller.clone())
                } else {
                    caller.clone()
                };
                match req.action {
                    TriageAction::Accept => {
                        if let Some(ref binding) = ext.resp.binding {
                            let pipe = FlywheelPipeline::new(
                                store.clone(),
                                exec_caller.clone(),
                                Arc::new(RwLock::new(cfg.clone())),
                            )
                            .with_peer_slot(peer);
                            if let Some(dispatched) = pipe
                                .dispatch_accepted_binding(&binding.binding_id)
                                .await
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
                            {
                                if let Some(ref exec_id) = dispatched.execution_id {
                                    if !ext.touched_ids.iter().any(|id| id == exec_id) {
                                        ext.touched_ids.push(exec_id.clone());
                                    }
                                    if let Ok(seq) = store.head_seq() {
                                        ext.store_seq = ext.store_seq.max(seq);
                                    }
                                }
                                ext.resp.binding = Some(dispatched);
                            }
                        }
                    }
                    TriageAction::Reject => {
                        if let Some(ref binding) = ext.resp.binding {
                            let pipe = FlywheelPipeline::new(
                                store.clone(),
                                exec_caller.clone(),
                                Arc::new(RwLock::new(cfg.clone())),
                            )
                            .with_peer_slot(peer);
                            if let Err(err) = pipe
                                .cancel_rejected_binding(binding, req.reason.as_deref())
                                .await
                            {
                                eprintln!(
                                    "[flywheel] cancel_rejected_binding({}) failed: {err}",
                                    binding.binding_id
                                );
                            }
                        }
                    }
                    TriageAction::Reopen => {
                        if let Some(ref handle) = ext.reopen_external_handle {
                            let pipe = FlywheelPipeline::new(
                                store.clone(),
                                exec_caller.clone(),
                                Arc::new(RwLock::new(cfg.clone())),
                            )
                            .with_peer_slot(peer);
                            if let Err(err) = pipe
                                .cancel_execution_handle(handle, req.reason.as_deref())
                                .await
                            {
                                eprintln!(
                                    "[flywheel] cancel_execution_handle({}) failed: {err}",
                                    handle.execution_id
                                );
                            }
                        }
                    }
                    TriageAction::Defer | TriageAction::List => {}
                }

                let receipt = (req.action != TriageAction::List).then(|| {
                    build_triage_receipt(&ext, req.action, input.client_op_id.as_deref())
                });
                let ui_payload = if detailed {
                    let now_ms = epoch_now_ms();
                    if let Some(b) = ext.resp.binding.clone() {
                        let store_b = store.clone();
                        let cfg_b = cfg.clone();
                        let bid = b.binding_id.clone();
                        let item = tokio::task::spawn_blocking(move || {
                            triage::serialize_triage_binding_with_store(store_b.as_ref(), &b, &cfg_b, now_ms)
                        })
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
                        Some(serde_json::json!({
                            "ok": true,
                            "changed": ext.resp.changed,
                            "binding_id": bid,
                            "cancelled_execution_id": ext.cancelled_execution_id,
                            "item": item,
                            "receipt": receipt,
                        }))
                    } else {
                        None
                    }
                } else {
                    None
                };

                Ok(TriageRpcOutput {
                    base: ext.resp,
                    receipt,
                    ui_payload,
                })
            }
        })
        .rpc_method(METHOD_FLYWHEEL_CONTROL, move |req: ControlReq| {
            let slot = slot_control_rpc.clone();
            let train_slot = Arc::clone(&train_control);
            async move {
                let store_path_opt = req.store_path.clone();
                let delegated = req.caller_principal.clone();
                let (store, cfg, caller, is_trusted_host) = tokio::task::spawn_blocking(move || {
                    let store = slot
                        .open_store_for_triage(store_path_opt.as_deref())
                        .map_err(flywheel_store_rpc_err)?;
                    slot.ensure_bridge_allows_delegated_caller(delegated.as_deref(), true)
                        .map_err(flywheel_store_rpc_err)?;
                    let (cfg, caller) = slot
                        .config_and_caller_for_store(store.as_ref())
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    Ok::<_, RpcError>((store, cfg, caller, slot.is_trusted_triage_host()))
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;

                let http_envelope = req.http_envelope;
                let store_for_ctrl = store.clone();
                let cfg_for_ctrl = cfg.clone();
                let caller_for_ctrl = caller.clone();
                enum CtrlCallOutcome {
                    Ok(Box<(ControlResp, ControlFollowUp)>),
                    HttpErr(Value),
                }
                let ctrl_res = tokio::task::spawn_blocking(move || {
                    let ledger = control::load_ledger_park_snapshots(store_for_ctrl.as_ref());
                    match handle_control_rpc(
                        store_for_ctrl.as_ref(),
                        &caller_for_ctrl,
                        is_trusted_host,
                        &cfg_for_ctrl,
                        &req,
                        &ledger,
                    ) {
                        Ok(pair) => Ok::<_, RpcError>(CtrlCallOutcome::Ok(Box::new(pair))),
                        Err(err) if http_envelope => {
                            let status = err.http_status();
                            let mut body = err.to_json_body();
                            if let Some(obj) = body.as_object_mut() {
                                obj.insert("http_status".into(), serde_json::json!(status));
                            }
                            Ok(CtrlCallOutcome::HttpErr(body))
                        }
                        Err(err) => Err(map_control_err_to_rpc(err)),
                    }
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
                let (resp, follow_up) = match ctrl_res {
                    CtrlCallOutcome::HttpErr(body) => return Ok(body),
                    CtrlCallOutcome::Ok(pair) => *pair,
                };

                if follow_up.wake_submit
                    || follow_up.wake_promote
                    || follow_up.clear_submit_cooldowns
                {
                    if let Some((ref train, _)) = *lock_or_recover(&train_slot) {
                        apply_train_follow_up(train, &follow_up);
                    }
                }
                if let Some(ref suite_id) = follow_up.recheck_suite_id {
                    let has_suite = cfg.health.enabled
                        && cfg
                            .effective_health_suites()
                            .iter()
                            .any(|s| s.enabled && s.id == *suite_id);
                    if has_suite {
                        let recheck_caller = if is_privileged_caller(&caller) {
                            caller.clone()
                        } else {
                            Caller::new(STORE_PRINCIPAL)
                        };
                        let hreq = HealthRunReq {
                            suite_id: Some(suite_id.clone()),
                            force: true,
                            ..Default::default()
                        };
                        let now_ms = epoch_now_ms();
                        if let Ok(mut report) =
                            run_health_suites(Arc::clone(&store), &recheck_caller, &cfg, &hreq, now_ms).await
                        {
                            let _ = reconcile_health_run_report(
                                store.as_ref(),
                                &recheck_caller,
                                &cfg,
                                Some(suite_id.as_str()),
                                now_ms,
                                &mut report,
                            );
                        }
                    }
                }
                serde_json::to_value(resp)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
            }
        })
        .rpc_method(
            METHOD_FLYWHEEL_HEALTH_FINDINGS,
            move |req: HealthFindingsTriageReq| {
                let slot = slot_findings_rpc.clone();
                async move {
                    let store_path_opt = req.store_path.clone();
                    let delegated = req.caller_principal.clone();
                    let (store, cfg, caller, is_trusted_host) =
                        tokio::task::spawn_blocking(move || {
                            let store = slot
                                .open_store_for_triage(store_path_opt.as_deref())
                                .map_err(flywheel_store_rpc_err)?;
                            slot.ensure_bridge_allows_delegated_caller(delegated.as_deref(), true)
                                .map_err(flywheel_store_rpc_err)?;
                            let (cfg, caller) = slot
                                .config_and_caller_for_store(store.as_ref())
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            Ok::<_, RpcError>((store, cfg, caller, slot.is_trusted_triage_host()))
                        })
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;

                    let http_envelope = req.http_envelope;
                    let store_for_call = store.clone();
                    let cfg_for_call = cfg.clone();
                    let caller_for_call = caller.clone();
                    let req_for_call = req.clone();
                    enum FindingsCallOutcome {
                        Ok(Box<HealthFindingsTriageOutcome>),
                        Conflict(Value),
                    }
                    let call_res = tokio::task::spawn_blocking(move || {
                        match handle_health_findings_triage(
                            store_for_call.as_ref(),
                            &caller_for_call,
                            is_trusted_host,
                            &cfg_for_call,
                            &req_for_call,
                        ) {
                            Ok(o) => Ok::<_, RpcError>(FindingsCallOutcome::Ok(Box::new(o))),
                            Err(TriageRpcError::Conflict(m)) => {
                                let mut body = build_health_findings_conflict_payload(
                                    store_for_call.as_ref(),
                                    &req_for_call.suite_id,
                                    req_for_call.expected_version,
                                    &m,
                                );
                                if http_envelope {
                                    if let Some(obj) = body.as_object_mut() {
                                        obj.insert("http_status".into(), serde_json::json!(409));
                                    }
                                    Ok(FindingsCallOutcome::Conflict(body))
                                } else {
                                    Err(RpcError::with_data(
                                        RpcErrorCode::PreconditionFailed,
                                        m,
                                        body,
                                    ))
                                }
                            }
                            Err(other) => Err(map_triage_err_to_rpc(other)),
                        }
                    })
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
                    let mut outcome = match call_res {
                        FindingsCallOutcome::Conflict(body) => return Ok(body),
                        FindingsCallOutcome::Ok(o) => *o,
                    };

                    if matches!(req.action, TriageAction::Accept | TriageAction::Reject) {
                        let exec_caller = if is_trusted_host {
                            req.caller_principal
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .and_then(|s| Caller::from_external(s).ok())
                                .unwrap_or_else(|| caller.clone())
                        } else {
                            caller.clone()
                        };
                        if req.action == TriageAction::Accept
                            && outcome.binding.execution_id.is_none()
                        {
                            let pipe = FlywheelPipeline::new(
                                store.clone(),
                                exec_caller,
                                Arc::new(RwLock::new(cfg.clone())),
                            );
                            if let Some(dispatched) = pipe
                                .dispatch_accepted_binding(&outcome.binding.binding_id)
                                .await
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
                            {
                                if let Some(ref exec_id) = dispatched.execution_id {
                                    if !outcome.receipt.touched_ids.iter().any(|id| id == exec_id) {
                                        outcome.receipt.touched_ids.push(exec_id.clone());
                                    }
                                    if let Ok(seq) = store.head_seq() {
                                        outcome.receipt.store_seq =
                                            outcome.receipt.store_seq.max(seq);
                                    }
                                }
                                outcome.binding = dispatched;
                            }
                        } else if req.action == TriageAction::Reject && outcome.changed {
                            let pipe = FlywheelPipeline::new(
                                store.clone(),
                                exec_caller,
                                Arc::new(RwLock::new(cfg.clone())),
                            );
                            if let Err(err) = pipe
                                .cancel_rejected_binding(&outcome.binding, req.reason.as_deref())
                                .await
                            {
                                eprintln!(
                                    "flywheel: cancel_rejected_binding on health/findings reject failed for {}: {err}",
                                    outcome.binding.binding_id
                                );
                            } else if let Some(ref exec_id) = outcome.binding.execution_id {
                                if !outcome.receipt.touched_ids.iter().any(|id| id == exec_id) {
                                    outcome.receipt.touched_ids.push(exec_id.clone());
                                }
                                if let Ok(seq) = store.head_seq() {
                                    outcome.receipt.store_seq = outcome.receipt.store_seq.max(seq);
                                }
                            }
                        }
                    }

                    Ok(outcome.into_json(&cfg))
                }
            },
        )
        .rpc_method(METHOD_FLYWHEEL_SYNC_SOURCES, move |req: SyncSourcesReq| {
            let slot = slot_sources_rpc.clone();
            let peer = peer_sources_rpc.clone();
            async move {
                let (store, cfg, caller) = tokio::task::spawn_blocking(move || {
                    let store = slot.get_or_open().map_err(flywheel_store_rpc_err)?;
                    slot.ensure_bridge_allows_delegated_caller(None, true)
                        .map_err(flywheel_store_rpc_err)?;
                    let (cfg, caller) = slot.current_config_and_caller();
                    Ok::<_, RpcError>((store, cfg, caller))
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
                if !is_privileged_caller(&caller) {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "permission denied: agent principals cannot invoke flywheel/sync_sources",
                    ));
                }
                let pipe = FlywheelPipeline::new(store, caller, Arc::new(RwLock::new(cfg)))
                    .with_peer_slot(peer);
                pipe.sync_once(&req)
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_FLYWHEEL_HEALTH_RUN, move |req: HealthRunReq| {
            let slot = slot_hrun_rpc.clone();
            async move {
                let (_, pre_caller) = slot.current_config_and_caller();
                if !slot.is_bridged() && !is_privileged_caller(&pre_caller) {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        "permission denied: agent principals cannot invoke flywheel/health_run",
                    ));
                }
                let store_path_opt = req.store_path.clone();
                let (store, cfg, caller) = tokio::task::spawn_blocking(move || {
                    let store = match store_path_opt
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(raw) => slot.open_target(raw).map_err(flywheel_store_rpc_err)?,
                        None => slot.get_or_open().map_err(flywheel_store_rpc_err)?,
                    };
                    slot.ensure_bridge_allows_delegated_caller(None, true)
                        .map_err(flywheel_store_rpc_err)?;
                    let (cfg, caller) = slot
                        .config_and_caller_for_store(store.as_ref())
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    if !is_privileged_caller(&caller) {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            "permission denied: explicit human principal is required to invoke flywheel/health_run",
                        ));
                    }
                    Ok::<_, RpcError>((store, cfg, caller))
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))??;
                let now_ms = epoch_now_ms();
                let mut report = run_health_suites(Arc::clone(&store), &caller, &cfg, &req, now_ms)
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                let suite_id = req.suite_id.clone();
                let report = tokio::task::spawn_blocking(move || {
                    if let Err(e) = reconcile_health_run_report(
                        store.as_ref(),
                        &caller,
                        &cfg,
                        suite_id.as_deref(),
                        now_ms,
                        &mut report,
                    ) {
                        eprintln!("[flywheel] health binding reconciliation failed: {e}");
                    }
                    report
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?;
                Ok(report)
            }
        })
        .rpc_method(METHOD_FLYWHEEL_HEALTH_STATUS, move |_req: Value| {
            let slot = slot_hstatus_rpc.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let store = slot.get_or_open_read().map_err(flywheel_store_rpc_err)?;
                    let (cfg, _) = slot.current_config_and_caller();
                    query_health_status(store.as_ref(), &cfg, epoch_now_ms())
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            }
        })
        .rpc_method(METHOD_FLYWHEEL_SHIFT_LEFT_STATUS, move |_req: Value| {
            let slot = slot_slstatus_rpc.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let store = slot.get_or_open_read().map_err(flywheel_store_rpc_err)?;
                    let (cfg, _) = slot.current_config_and_caller();
                    query_shift_left_status(store.as_ref(), &cfg, shift_left_now_ms())
                        .map_err(flywheel_exec_rpc_err)
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            }
        })
        .rpc_method(METHOD_FLYWHEEL_MEDIA_POLL, move |req: MediaPollReq| {
            let slot = slot_mpoll_rpc.clone();
            let peer = peer_mpoll_rpc.clone();
            let flags = Arc::clone(&flags_mpoll_rpc);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "flywheel.media group is disabled",
                    ));
                }
                let target = build_media_rpc_target(&slot)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let params = serde_json::to_value(&req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
                media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_POLL,
                    params,
                )
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_FLYWHEEL_MEDIA_INGEST, move |req: MediaIngestReq| {
            let slot = slot_mingest_rpc.clone();
            let peer = peer_mingest_rpc.clone();
            let flags = Arc::clone(&flags_mingest_rpc);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "flywheel.media group is disabled",
                    ));
                }
                let target = build_media_rpc_target(&slot)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let params = serde_json::to_value(&req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
                media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_INGEST,
                    params,
                )
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_FLYWHEEL_MEDIA_STATUS, move |_req: Value| {
            let slot = slot_mstatus_rpc.clone();
            let peer = peer_mstatus_rpc.clone();
            let flags = Arc::clone(&flags_mstatus_rpc);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "flywheel.media group is disabled",
                    ));
                }
                let target = build_media_rpc_target(&slot)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_STATUS,
                    serde_json::json!({}),
                )
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_FLYWHEEL_MEDIA_FEEDBACK, move |req: MediaFeedbackReq| {
            let slot = slot_mfeedback_rpc.clone();
            let peer = peer_mfeedback_rpc.clone();
            let flags = Arc::clone(&flags_mfeedback_rpc);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "flywheel.media group is disabled",
                    ));
                }
                let target = build_media_rpc_target(&slot)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let params = serde_json::to_value(&req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
                media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_FEEDBACK,
                    params,
                )
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_FLYWHEEL_MEDIA_PROMOTE, move |req: MediaPromoteReq| {
            let slot = slot_mpromote_rpc.clone();
            let peer = peer_mpromote_rpc.clone();
            let flags = Arc::clone(&flags_mpromote_rpc);
            async move {
                if !lock_or_recover(&flags).media_enabled {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidRequest,
                        "flywheel.media group is disabled",
                    ));
                }
                let target = build_media_rpc_target(&slot)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let params = serde_json::to_value(&req)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e.to_string()))?;
                media_rpc::call_media_plugin_rpc(
                    &target,
                    peer,
                    media_rpc::METHOD_MEDIA_PROMOTE,
                    params,
                )
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
}

/// Runs the `flywheel` OOP plugin over stdin/stdout JSON-RPC (standalone `BridgeStoreBackend` mode).
pub async fn run_stdio_plugin() -> Result<(), String> {
    build_plugin_from_slot(StoreSlot::default()).serve_stdio().await
}

/// Runs the `flywheel` OOP plugin over stdin/stdout JSON-RPC with a host-injected
/// [`PluginStoreHost`] (for host-backed subprocess harnesses).
pub async fn run_stdio_plugin_with_host(host: Arc<dyn PluginStoreHost>) -> Result<(), String> {
    build_plugin_from_slot(StoreSlot::with_env_and_host(&BTreeMap::new(), Some(host)))
        .serve_stdio()
        .await
}

/// Runs the `flywheel` plugin over an arbitrary duplex stream in standalone reverse-RPC bridge mode.
pub async fn run_plugin_io_with_env<R, W>(
    r: R,
    w: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(StoreSlot::with_env(env)).serve_io(r, w).await
}

/// Runs the `flywheel` plugin over an arbitrary in-process duplex stream with per-plugin env and
/// an injected [`PluginStoreHost`] (`DefaultPluginStoreHost` when hosted in-process).
pub async fn run_plugin_io_with_env_and_host<R, W>(
    r: R,
    w: W,
    env: &BTreeMap<String, String>,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(StoreSlot::with_env_and_host(env, Some(host))).serve_io(r, w).await
}

/// Runs the `flywheel` plugin over an arbitrary stream bound to a pre-opened [`StoreBackend`] (for tests).
pub async fn run_plugin_io_with_store<R, W>(
    r: R,
    w: W,
    store: impl Into<Arc<dyn StoreBackend>>,
    caller: Caller,
    config: FlywheelConfig,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(StoreSlot::with_store(store, caller, config)).serve_io(r, w).await
}

#[cfg(test)]
mod tests {
    use impromptu_store::Store;
    use super::*;
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_store::{in_memory_store, Caller};
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn ui_plugin_host_triage_rpc_propagates_human_auth_and_blocks_agent_spoof() {
        let tmp = tempfile::tempdir().unwrap();
        let store = in_memory_store();
        let item = SourceItem {
            source_name: "patch_queue".into(),
            source_item_id: "p-1".into(),
            dedup_key: "patch_queue:p-1".into(),
            item_kind: SourceItemKind::ChangeList,
            author: "alice".into(),
            trusted_author: true,
            title: "Patch 1".into(),
            body: "Clean".into(),
            url: None,
            labels: vec![],
            file_scopes: vec![],
            revision_fingerprint: "rev-1".into(),
            head_sha: None,
            snapshot_id: Some("snap-1".into()),
            priority: 1,
            created_at_ms: 1_797_900_000_000,
            updated_at_ms: 1_797_900_000_000,
            metadata: json!({}),
        };
        let triage_state =
            FlywheelTriage::evaluate_initial(&TriageMode::Manual, &item, item.created_at_ms);
        let binding = FlywheelBinding::from_source_item(&item, triage_state, None, item.created_at_ms);
        commit_binding_cas(store.as_hooked_backend().as_ref(), &Caller::new("flywheel"), &binding, None, None).unwrap();

        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "[plugins.flywheel]\nenabled = true\n[[plugins.flywheel.sources]]\nid = \"patch_queue\"\nkind = \"external\"\n",
        )
        .unwrap();

        let call_triage = |agent_id: &str,
                           host_principal: Option<&str>,
                           caller_principal: Option<&str>,
                           store_path: Option<&str>| {
            let store = store.clone();
            let binding_id = binding.binding_id.clone();
            let agent_id = agent_id.to_string();
            let host_principal = host_principal.map(str::to_string);
            let caller_principal = caller_principal.map(str::to_string);
            let store_path = store_path.map(str::to_string);
            let cfg_str = cfg_path.to_string_lossy().into_owned();
            async move {
                let slot = StoreSlot::default();
                lock_or_recover(&slot.inner).0 = Some(store.as_hooked_backend());
                let (cw, sr) = tokio::io::duplex(64 * 1024);
                let (sw, cr) = tokio::io::duplex(64 * 1024);
                let srv = tokio::spawn(build_plugin_from_slot(slot).serve_io(BufReader::new(sr), sw));
                let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
                peer.call(
                    "plugin/hello",
                    json!({
                        "rpc_version": CORE_PLUGIN_RPC_VERSION,
                        "agent_id": agent_id,
                        "host": { "config_path": cfg_str, "principal": host_principal },
                        "config": {},
                        "group_configs": {}
                    }),
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
                let res = peer
                    .call(
                        METHOD_FLYWHEEL_TRIAGE,
                        json!({
                            "action": "accept",
                            "binding_id": binding_id,
                            "expected_revision": "rev-1",
                            "caller_principal": caller_principal,
                            "store_path": store_path,
                            "detailed": true,
                        }),
                        Some(Duration::from_secs(5)),
                        None,
                    )
                    .await;
                peer.close();
                drop(peer);
                tokio::time::timeout(Duration::from_secs(5), srv)
                    .await
                    .expect("flywheel plugin server did not exit within 5s after peer.close()")
                    .expect("flywheel plugin server task panicked")
                    .expect("flywheel plugin server returned error");
                res
            }
        };

        // 1. Real agent OOP caller spoofing `agent_id = "ui-plugin-host"` + `caller_principal = "human:alice"` fails closed.
        let e1 = call_triage("ui-plugin-host", Some("agent:worker1"), Some("human:alice"), None)
            .await
            .unwrap_err();
        assert_eq!(e1.error_code(), Some(RpcErrorCode::Forbidden));

        // 2. Non-UI agent_id without principal fails closed even with `caller_principal = "human:alice"` or `store_path` override.
        let e2 = call_triage("worker1", None, Some("human:alice"), None).await.unwrap_err();
        assert_eq!(e2.error_code(), Some(RpcErrorCode::Forbidden));
        let e2b = call_triage("worker1", None, Some("human:alice"), Some("/tmp/foreign.db"))
            .await
            .unwrap_err();
        assert_eq!(e2b.error_code(), Some(RpcErrorCode::InvalidParams));

        // 3. `ui-plugin-host` without `caller_principal` or with `agent:*` `caller_principal` fails closed
        //    (both when `host.principal` is omitted and when set to `DEFAULT_HUMAN_PRINCIPAL`).
        let e3 = call_triage("ui-plugin-host", None, None, None).await.unwrap_err();
        assert_eq!(e3.error_code(), Some(RpcErrorCode::Forbidden));
        let e3b = call_triage(
            "ui-plugin-host",
            Some(impromptu_store::DEFAULT_HUMAN_PRINCIPAL),
            None,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(e3b.error_code(), Some(RpcErrorCode::Forbidden));
        let e4 = call_triage("ui-plugin-host", None, Some("agent:worker1"), None)
            .await
            .unwrap_err();
        assert_eq!(e4.error_code(), Some(RpcErrorCode::Forbidden));

        // 4. `ui-plugin-host` with `host.principal = DEFAULT_HUMAN_PRINCIPAL` and verified `human:alice`
        //    succeeds and populates `ui_payload` (and `host.principal = None` stays compatible).
        let ok = call_triage(
            "ui-plugin-host",
            Some(impromptu_store::DEFAULT_HUMAN_PRINCIPAL),
            Some("human:alice"),
            None,
        )
        .await
        .unwrap();
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(ok["ui_payload"]["item"]["triage_status"], json!("accepted"));
        assert_eq!(ok["ui_payload"]["item"]["triaged_by"], json!("human:alice"));

        let ok2 = call_triage("ui-plugin-host", None, Some("human:alice"), None).await.unwrap();
        assert_eq!(ok2["ok"], json!(true));
    }

    #[test]
    fn reaccept_before_dispatch_updates_executor_and_open_store_for_triage_caches_canonical() {
        let tmp = tempfile::tempdir().unwrap();
        let db_file = tmp.path().join("primary.db");
        let store = in_memory_store();
        let caller = Caller::human("alice").unwrap();
        let cfg: FlywheelConfig = serde_json::from_value(json!({
            "enabled": true,
            "executors": [{ "id": "ExternalRunner", "kind": "external" }],
            "sources": [{ "id": "patch_queue", "kind": "external" }]
        }))
        .unwrap();
        let item = SourceItem {
            source_name: "patch_queue".into(),
            source_item_id: "p-2".into(),
            dedup_key: "patch_queue:p-2".into(),
            item_kind: SourceItemKind::ChangeList,
            author: "alice".into(),
            trusted_author: true,
            title: "Patch 2".into(),
            body: "Body".into(),
            url: None,
            labels: vec![],
            file_scopes: vec![],
            revision_fingerprint: "rev-2".into(),
            head_sha: None,
            snapshot_id: Some("snap-2".into()),
            priority: 1,
            created_at_ms: 1_797_900_000_000,
            updated_at_ms: 1_797_900_000_000,
            metadata: json!({}),
        };
        let ts = FlywheelTriage::evaluate_initial(&TriageMode::Manual, &item, item.created_at_ms);
        let binding = FlywheelBinding::from_source_item(&item, ts, None, item.created_at_ms);
        commit_binding_cas(store.as_hooked_backend().as_ref(), &Caller::new("flywheel"), &binding, None, None).unwrap();

        // 1. Accept with `impromptu`, then re-accept before dispatch with `externalrunner` -> changed=true & canonical `ExternalRunner`.
        let r1 = handle_triage_rpc(
            store.as_hooked_backend().as_ref(),
            &caller,
            false,
            &cfg,
            &TriageReq {
                action: TriageAction::Accept,
                binding_id: Some(binding.binding_id.clone()),
                source_name: None,
                source_item_id: None,
                expected_revision: Some("rev-2".into()),
                executor: Some("impromptu".into()),
                reason: None,
                until_ms: None,
                status_filter: None,
                caller_principal: None,
            },
        )
        .unwrap();
        assert!(r1.changed);
        assert_eq!(r1.binding.as_ref().unwrap().executor_name.as_deref(), Some("impromptu"));

        let r2 = handle_triage_rpc(
            store.as_hooked_backend().as_ref(),
            &caller,
            false,
            &cfg,
            &TriageReq {
                action: TriageAction::Accept,
                binding_id: Some(binding.binding_id.clone()),
                source_name: None,
                source_item_id: None,
                expected_revision: Some("rev-2".into()),
                executor: Some("externalrunner".into()),
                reason: None,
                until_ms: None,
                status_filter: None,
                caller_principal: None,
            },
        )
        .unwrap();
        assert!(r2.changed, "changing executor on undispatched accepted binding must persist");
        assert_eq!(r2.binding.as_ref().unwrap().executor_name.as_deref(), Some("ExternalRunner"));

        // Re-accepting with same executor (`ExternalRunner`) returns changed=false.
        let r3 = handle_triage_rpc(
            store.as_hooked_backend().as_ref(),
            &caller,
            false,
            &cfg,
            &TriageReq {
                action: TriageAction::Accept,
                binding_id: Some(binding.binding_id.clone()),
                source_name: None,
                source_item_id: None,
                expected_revision: Some("rev-2".into()),
                executor: Some("ExternalRunner".into()),
                reason: None,
                until_ms: None,
                status_filter: None,
                caller_principal: None,
            },
        )
        .unwrap();
        assert!(!r3.changed);

        // 2. `open_store_for_triage`: canonical primary match reuses cached store; `:memory:` override blocked on Sqlite host.
        let slot = StoreSlot::default();
        {
            let mut g = lock_or_recover(&slot.inner);
            g.0 = Some(store.as_hooked_backend());
            g.1.is_ui_host = true;
            g.1.target = Some(StoreTarget::Sqlite(db_file.clone()));
        }
        assert!(slot.open_store_for_triage(Some(&db_file.to_string_lossy())).is_ok());
        let mem_err = slot.open_store_for_triage(Some(":memory:")).err().unwrap();
        assert!(mem_err.contains("in-memory store override"), "unexpected: {mem_err}");
    }

    type ReadReq = (
        impromptu_store::StoreRead,
        std::sync::mpsc::SyncSender<Result<impromptu_store::StoreReadResult, String>>,
    );

    /// Models `RpcStoreBackend` dialing back into the host Store daemon's Tokio runtime: every
    /// synchronous `read()` blocks until a task spawned on the host runtime replies.
    struct HostServedBackend {
        inner: Arc<impromptu_store::MemoryBackend>,
        tx: tokio::sync::mpsc::UnboundedSender<ReadReq>,
        threads: Arc<Mutex<std::collections::BTreeSet<String>>>,
        reads: Arc<std::sync::atomic::AtomicUsize>,
        timeouts: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl impromptu_store::StoreBackend for HostServedBackend {
        fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            pre: &[impromptu_store::Precondition],
            ops: &[impromptu_store::CommitOp],
        ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(
            &self,
            req: impromptu_store::StoreRead,
        ) -> Result<impromptu_store::StoreReadResult, String> {
            let name = std::thread::current().name().unwrap_or("<unnamed>").to_string();
            lock_or_recover(&self.threads).insert(name);
            let (rtx, rrx) = std::sync::mpsc::sync_channel(1);
            self.tx.send((req, rtx)).map_err(|_| "host server closed".to_string())?;
            match rrx.recv_timeout(Duration::from_secs(3)) {
                Ok(res) => {
                    self.reads.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    res
                }
                Err(e) => {
                    self.timeouts.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    Err(format!("host-served read stalled: {e}"))
                }
            }
        }
        fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
            self.inner.subscribe_all()
        }
        fn is_remote_rpc(&self) -> bool {
            true
        }
    }

    async fn assert_loops_isolated_from_host_runtime() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let inner = Arc::new(impromptu_store::MemoryBackend::new());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ReadReq>();
        let srv_inner = Arc::clone(&inner);
        let server = tokio::spawn(async move {
            while let Some((req, reply)) = rx.recv().await {
                let res = impromptu_store::StoreBackend::read(srv_inner.as_ref(), req);
                let _ = reply.send(res);
            }
        });
        let threads = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        let reads = Arc::new(AtomicUsize::new(0));
        let timeouts = Arc::new(AtomicUsize::new(0));
        let store = Store::from_backend(Arc::new(HostServedBackend {
            inner,
            tx,
            threads: Arc::clone(&threads),
            reads: Arc::clone(&reads),
            timeouts: Arc::clone(&timeouts),
        }));
        let cfg = Arc::new(RwLock::new(FlywheelConfig {
            enabled: true,
            landing: LandingConfig {
                submit_cmd: Some(vec!["true".into()]),
                ..LandingConfig::default()
            },
            promotion: PromotionConfig {
                poll_interval_ms: 50,
                ..PromotionConfig::default()
            },
            sources: vec![FlywheelSourceConfig {
                id: "fb".into(),
                kind: Some("store_channel".into()),
                channel: Some(FLYWHEEL_CHANNEL.into()),
                enabled: true,
                poll_interval_secs: 60,
                ..FlywheelSourceConfig::default()
            }],
            ..FlywheelConfig::default()
        }));

        let stop = tokio_util::sync::CancellationToken::new();
        let train = PromoteTrain::new(store.as_hooked_backend(), human_caller(), Arc::clone(&cfg));
        let train_handle = train.clone().spawn_loop(stop.clone());
        let pipe = FlywheelPipeline::new(store.as_hooked_backend(), human_caller(), Arc::clone(&cfg));
        pipe.spawn_loop(stop.clone());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        for i in 0..1000 {
            train.notify_wake();
            if i % 10 == 0 {
                let st = store.clone();
                let seq = tokio::time::timeout(
                    Duration::from_secs(2),
                    tokio::task::spawn_blocking(move || st.head_seq()),
                )
                .await
                .expect("head_seq must not stall")
                .unwrap()
                .unwrap();
                assert_eq!(seq, 0);
            }
            let seen = lock_or_recover(&threads).clone();
            if seen.contains("imp-fw-submit")
                && seen.contains("imp-fw-promote")
                && seen.contains("imp-fw-pipe")
                && reads.load(Ordering::Acquire) >= 20
                && i >= 30
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "loops did not run: {seen:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let seen = lock_or_recover(&threads).clone();
        for expected in ["imp-fw-submit", "imp-fw-promote", "imp-fw-pipe"] {
            assert!(seen.contains(expected), "missing isolated thread {expected} in {seen:?}");
        }
        assert_eq!(timeouts.load(Ordering::Acquire), 0, "host-served reads must never time out");

        stop.cancel();
        tokio::time::timeout(Duration::from_secs(3), train_handle)
            .await
            .expect("PromoteTrain::spawn_loop must exit on stop.cancel()")
            .unwrap();
        server.abort();
    }

    #[test]
    fn background_loops_do_not_deadlock_host_store_runtime() {
        let ct = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        ct.block_on(assert_loops_isolated_from_host_runtime());
        let mt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        mt.block_on(assert_loops_isolated_from_host_runtime());
    }

    #[tokio::test]
    async fn isolated_runtime_aborts_when_host_task_is_aborted() {
        struct SignalOnDrop(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for SignalOnDrop {
            fn drop(&mut self) {
                if let Some(tx) = self.0.take() {
                    let _ = tx.send(());
                }
            }
        }
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(run_on_isolated_runtime("imp-fw-test", async move {
            let _guard = SignalOnDrop(Some(dropped_tx));
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        }));
        tokio::time::timeout(Duration::from_secs(2), started_rx).await.unwrap().unwrap();
        handle.abort();
        tokio::time::timeout(Duration::from_secs(2), dropped_rx)
            .await
            .expect("aborting host task must cancel isolated runtime loop")
            .unwrap();
    }

    #[test]
    fn promote_train_wake_filter_skips_non_task_commits_and_fails_open() {
        for ignored in [
            json!({"kind": "table.put", "target": "plugins:fs", "payload": {}}),
            json!({"kind": "plugin.status", "target": "fs", "payload": {}}),
            json!({"kind": "quota.updated", "target": "q", "payload": {}}),
            json!({"kind": "edge.put", "target": "e", "payload": {}}),
            json!({"kind": "node.deleted", "target": "task-1", "payload": {}}),
            json!({"kind": "node.put", "target": "tool:wait", "payload": {"tags": ["tool"]}}),
            json!({"kind": "node.put", "target": "state:human:owner:flywheel.promote_train.state", "payload": {"tags": ["state", "flywheel"]}}),
            json!({"kind": "node.tags_added", "target": "tool:wait", "payload": {"tags": ["tool", "builtin"]}}),
            json!({"kind": "node.tags_removed", "target": "channel:main", "payload": {"tags": ["channel"]}}),
        ] {
            assert!(!should_wake_promote_train(&ignored), "should ignore {ignored}");
        }
        for woken in [
            json!({"kind": "node.put", "target": "task-1", "payload": {"tags": ["task", "status:approved"]}}),
            json!({"kind": "node.tags_added", "target": "task-1", "payload": {"tags": ["task", "status:approved"]}}),
            json!({"kind": "node.tags_removed", "target": "task-1", "payload": {"tags": ["task"]}}),
            json!({"kind": "node.put", "target": "task-1", "payload": {}}),
            json!({"kind": "task.approved", "target": "task-1", "payload": {}}),
            json!({}),
        ] {
            assert!(should_wake_promote_train(&woken), "should wake {woken}");
        }
    }

    #[test]
    fn m0_2_configure_from_hello_preserves_single_user_owner_and_gates_multi_user() {
        use impromptu_store::{DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR};

        let tmp = tempfile::tempdir().unwrap();
        let hello_for = |agent_id: &str, principal: Option<&str>, cfg_path: &std::path::Path| {
            HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: agent_id.to_string(),
                host: HostContext {
                    principal: principal.map(str::to_string),
                    config_path: Some(cfg_path.to_path_buf()),
                    ..Default::default()
                },
                ..Default::default()
            }
        };
        let resolve_cfg = |slot: &StoreSlot, params: &HelloParams| {
            let fallback_owner = slot.env_var("USER").or_else(|| slot.env_var("LOGNAME"));
            resolve_flywheel_config(
                params.host.config_path.as_deref(),
                None,
                fallback_owner.as_deref(),
                &params.host,
                &params.config,
                &params.group_configs,
            )
            .unwrap()
        };

        let alice_env = BTreeMap::from([
            ("USER".to_string(), "alice".to_string()),
            ("LOGNAME".to_string(), "alice".to_string()),
        ]);

        // 1. Unconfigured and explicit SingleUser Stores keep `human:owner` even when
        //    USER/LOGNAME and [ui].user_name resolve cfg.instance_owner to `human:alice`.
        let su_default = tmp.path().join("su_default.toml");
        std::fs::write(&su_default, "[ui]\nuser_name = \"alice\"\n").unwrap();
        let su_explicit = tmp.path().join("su_explicit.toml");
        std::fs::write(
            &su_explicit,
            "[ui]\nuser_name = \"alice\"\n[plugins.rbac.tenancy]\nmode = \"single_user\"\nowner = \"human:owner\"\n",
        )
        .unwrap();
        for cfg_path in [&su_default, &su_explicit] {
            for (agent_id, principal) in [
                ("store", Some(STORE_PRINCIPAL)),
                ("ui-plugin-host", None),
            ] {
                let slot = StoreSlot::with_env(&alice_env);
                let params = hello_for(agent_id, principal, cfg_path);
                let cfg = resolve_cfg(&slot, &params);
                assert_eq!(cfg.instance_owner.as_deref(), Some("human:alice"));
                slot.configure_from_hello(&params, cfg).unwrap();
                assert_eq!(
                    slot.current_config_and_caller().1.principal,
                    DEFAULT_HUMAN_PRINCIPAL,
                    "SingleUser ({agent_id}, {principal:?}) must stay human:owner"
                );
                // Opening a SingleUser Store preserves human:owner.
                lock_or_recover(&slot.inner).0 = Some(in_memory_store().as_hooked_backend());
                slot.get_or_open().unwrap();
                assert_eq!(
                    slot.current_config_and_caller().1.principal,
                    DEFAULT_HUMAN_PRINCIPAL
                );
            }
        }

        // 2. MultiUser config prefers [identity].principal ahead of [ui].user_name and USER/LOGNAME.
        let mu_ident = tmp.path().join("mu_ident.toml");
        std::fs::write(
            &mu_ident,
            "[identity]\nprincipal = \"human:carol\"\n[ui]\nuser_name = \"alice\"\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:carol\"]\n",
        )
        .unwrap();
        let slot = StoreSlot::with_env(&alice_env);
        let params = hello_for("store", Some(STORE_PRINCIPAL), &mu_ident);
        let cfg = resolve_cfg(&slot, &params);
        slot.configure_from_hello(&params, cfg).unwrap();
        assert_eq!(slot.current_config_and_caller().1.principal, "human:carol");

        // 3. MultiUser config without [identity].principal uses configured instance_owner, and
        //    fails closed to OMITTED_ACTOR (never human:owner) when absent (e.g. USER=root).
        let mu_bare = tmp.path().join("mu_bare.toml");
        std::fs::write(
            &mu_bare,
            "[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:alice\"]\n",
        )
        .unwrap();
        let slot_alice = StoreSlot::with_env(&alice_env);
        let params_alice = hello_for("store", Some(STORE_PRINCIPAL), &mu_bare);
        let cfg_alice = resolve_cfg(&slot_alice, &params_alice);
        slot_alice.configure_from_hello(&params_alice, cfg_alice).unwrap();
        assert_eq!(slot_alice.current_config_and_caller().1.principal, "human:alice");

        let root_env = BTreeMap::from([
            ("USER".to_string(), "root".to_string()),
            ("LOGNAME".to_string(), "nobody".to_string()),
        ]);
        for (agent_id, principal) in [("store", Some(STORE_PRINCIPAL)), ("ui-plugin-host", None)] {
            let slot_root = StoreSlot::with_env(&root_env);
            let params_root = hello_for(agent_id, principal, &mu_bare);
            let cfg_root = resolve_cfg(&slot_root, &params_root);
            assert!(cfg_root.instance_owner.is_none());
            slot_root.configure_from_hello(&params_root, cfg_root).unwrap();
            let caller = slot_root.current_config_and_caller().1;
            assert_eq!(caller.principal, OMITTED_ACTOR);
            assert!(!is_privileged_caller(&caller));
        }

        // 4. MultiUser config rejects invalid [identity].principal ("human:owner", "Human").
        for bad in [DEFAULT_HUMAN_PRINCIPAL, "Human"] {
            let mu_bad = tmp.path().join(format!("mu_bad_{}.toml", bad.replace(':', "_")));
            std::fs::write(
                &mu_bad,
                format!("[identity]\nprincipal = \"{bad}\"\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:alice\"]\n"),
            )
            .unwrap();
            let slot_bad = StoreSlot::with_env(&alice_env);
            let params_bad = hello_for("store", Some(STORE_PRINCIPAL), &mu_bad);
            let cfg_bad = resolve_cfg(&slot_bad, &params_bad);
            assert!(slot_bad.configure_from_hello(&params_bad, cfg_bad).is_err());
        }

        // 5. Explicit principal on ui-plugin-host keeps precedence.
        for explicit in [DEFAULT_HUMAN_PRINCIPAL, "human:ops"] {
            let slot_ui = StoreSlot::with_env(&root_env);
            let params_ui = hello_for("ui-plugin-host", Some(explicit), &mu_bare);
            let cfg_ui = resolve_cfg(&slot_ui, &params_ui);
            slot_ui.configure_from_hello(&params_ui, cfg_ui).unwrap();
            assert_eq!(slot_ui.current_config_and_caller().1.principal, explicit);
        }

        // 6. Store-level `store:meta` MultiUser (without MultiUser in config.toml) switches away
        //    from human:owner once opened (and never falls back to human:owner when owner is None).
        let empty_cfg = tmp.path().join("empty.toml");
        std::fs::write(&empty_cfg, "").unwrap();
        let mu_store = in_memory_store().with_multi_user(true).unwrap();
        let slot_lazy = StoreSlot::with_env(&root_env);
        let params_lazy = hello_for("store", Some(STORE_PRINCIPAL), &empty_cfg);
        let cfg_lazy = resolve_cfg(&slot_lazy, &params_lazy);
        slot_lazy.configure_from_hello(&params_lazy, cfg_lazy).unwrap();
        assert_eq!(slot_lazy.current_config_and_caller().1.principal, DEFAULT_HUMAN_PRINCIPAL);
        lock_or_recover(&slot_lazy.inner).0 = Some(mu_store.as_hooked_backend());
        slot_lazy.get_or_open().unwrap();
        assert_eq!(slot_lazy.current_config_and_caller().1.principal, OMITTED_ACTOR);

        let ident_only = tmp.path().join("ident_only.toml");
        std::fs::write(&ident_only, "[identity]\nprincipal = \"human:carol\"\n").unwrap();
        let slot_open = StoreSlot::with_env(&alice_env);
        lock_or_recover(&slot_open.inner).0 = Some(mu_store.as_hooked_backend());
        let params_open = hello_for("store", Some(STORE_PRINCIPAL), &ident_only);
        let cfg_open = resolve_cfg(&slot_open, &params_open);
        slot_open.configure_from_hello(&params_open, cfg_open).unwrap();
        assert_eq!(slot_open.current_config_and_caller().1.principal, "human:carol");
    }

    #[test]
    fn store_slot_uses_effective_tenancy_for_store_members_only_and_fails_closed() {
        use crate::control::tests::{
            ensure_store_members_table, put_store_member, GuardedNodeReadBackend,
        };
        use impromptu_store::{DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR};
        use std::sync::atomic::Ordering;

        let tmp = tempfile::tempdir().unwrap();
        let empty_cfg = tmp.path().join("empty.toml");
        std::fs::write(&empty_cfg, "").unwrap();
        let ident_only = tmp.path().join("ident_only.toml");
        std::fs::write(&ident_only, "[identity]\nprincipal = \"human:carol\"\n").unwrap();

        let hello_for = |agent_id: &str, principal: Option<&str>, cfg_path: &std::path::Path| {
            HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: agent_id.to_string(),
                host: HostContext {
                    principal: principal.map(str::to_string),
                    config_path: Some(cfg_path.to_path_buf()),
                    ..Default::default()
                },
                ..Default::default()
            }
        };
        let resolve_cfg = |slot: &StoreSlot, params: &HelloParams| {
            let fallback_owner = slot.env_var("USER").or_else(|| slot.env_var("LOGNAME"));
            resolve_flywheel_config(
                params.host.config_path.as_deref(),
                None,
                fallback_owner.as_deref(),
                &params.host,
                &params.config,
                &params.group_configs,
            )
            .unwrap()
        };

        let alice_env = BTreeMap::from([
            ("USER".to_string(), "alice".to_string()),
            ("LOGNAME".to_string(), "alice".to_string()),
            ("IMP_PRINCIPAL".to_string(), String::new()),
        ]);
        let root_env = BTreeMap::from([
            ("USER".to_string(), "root".to_string()),
            ("LOGNAME".to_string(), "nobody".to_string()),
            ("IMP_PRINCIPAL".to_string(), String::new()),
        ]);

        // 1. Precedence `[identity].principal` > `instance_owner` > `OMITTED_ACTOR` across
        //    pre-attached `configure_from_hello`, lazy `get_or_open`, and live-flip
        //    `config_and_caller_for_store` when `store:meta` is unset and `store_members` is set.
        for (cfg_path, env, expected) in [
            (&ident_only, &alice_env, "human:carol"),
            (&empty_cfg, &alice_env, "human:alice"),
            (&empty_cfg, &root_env, OMITTED_ACTOR),
        ] {
            for (agent_id, principal) in
                [("store", Some(STORE_PRINCIPAL)), ("ui-plugin-host", None)]
            {
                let members_store = in_memory_store();
                put_store_member(&members_store, "human:alice", "owner", "active");
                assert_eq!(members_store.is_multi_user(), Ok(false));

                // Pre-attached `configure_from_hello`.
                let slot_pre = StoreSlot::with_env(env);
                lock_or_recover(&slot_pre.inner).0 = Some(members_store.as_hooked_backend());
                let params = hello_for(agent_id, principal, cfg_path);
                let cfg = resolve_cfg(&slot_pre, &params);
                slot_pre.configure_from_hello(&params, cfg).unwrap();
                let pre_caller = slot_pre.current_config_and_caller().1;
                assert_eq!(pre_caller.principal, expected, "pre-attached ({agent_id})");
                assert_eq!(is_privileged_caller(&pre_caller), expected != OMITTED_ACTOR);
                assert_eq!(lock_or_recover(&slot_pre.inner).1.store_multi_user, Some(true));

                // Lazy `get_or_open`.
                let slot_lazy = StoreSlot::with_env(env);
                let cfg_lazy = resolve_cfg(&slot_lazy, &params);
                slot_lazy.configure_from_hello(&params, cfg_lazy).unwrap();
                assert_eq!(
                    slot_lazy.current_config_and_caller().1.principal,
                    DEFAULT_HUMAN_PRINCIPAL
                );
                lock_or_recover(&slot_lazy.inner).0 = Some(members_store.as_hooked_backend());
                slot_lazy.get_or_open().unwrap();
                assert_eq!(
                    slot_lazy.current_config_and_caller().1.principal,
                    expected,
                    "lazy ({agent_id})"
                );
                assert_eq!(lock_or_recover(&slot_lazy.inner).1.store_multi_user, Some(true));

                // SingleUser parity (absent & empty `store_members`, 0 DDL) -> live flip.
                let backing = in_memory_store();
                let (tracked, counts, _) =
                    GuardedNodeReadBackend::wrap_tracked(&backing, true, &[], false, false);
                let slot_flip = StoreSlot::with_env(env);
                let cfg_flip = resolve_cfg(&slot_flip, &params);
                slot_flip.configure_from_hello(&params, cfg_flip).unwrap();
                lock_or_recover(&slot_flip.inner).0 = Some(tracked.as_hooked_backend());
                slot_flip.get_or_open().unwrap();
                assert_eq!(lock_or_recover(&slot_flip.inner).1.store_multi_user, Some(false));
                assert_eq!(
                    slot_flip.config_and_caller_for_store(tracked.as_hooked_backend().as_ref()).unwrap().1.principal,
                    DEFAULT_HUMAN_PRINCIPAL
                );
                assert_eq!(counts.ddl_calls.load(Ordering::SeqCst), 0);

                ensure_store_members_table(&backing);
                assert_eq!(
                    slot_flip.config_and_caller_for_store(tracked.as_hooked_backend().as_ref()).unwrap().1.principal,
                    DEFAULT_HUMAN_PRINCIPAL
                );
                assert_eq!(counts.ddl_calls.load(Ordering::SeqCst), 0);

                put_store_member(&backing, "human:alice", "owner", "active");
                assert_eq!(backing.is_multi_user(), Ok(false));
                let flipped = slot_flip.config_and_caller_for_store(tracked.as_hooked_backend().as_ref()).unwrap().1;
                assert_eq!(flipped.principal, expected, "live flip ({agent_id})");
                assert_eq!(is_privileged_caller(&flipped), expected != OMITTED_ACTOR);
                assert_eq!(counts.ddl_calls.load(Ordering::SeqCst), 0);
            }
        }

        // 2. Explicit `ui-plugin-host` principal keeps precedence on `store_members`-only Stores.
        let members_store = in_memory_store();
        put_store_member(&members_store, "human:alice", "owner", "active");
        for explicit in [DEFAULT_HUMAN_PRINCIPAL, "human:ops"] {
            let slot_ui = StoreSlot::with_env(&root_env);
            lock_or_recover(&slot_ui.inner).0 = Some(members_store.as_hooked_backend());
            let params_ui = hello_for("ui-plugin-host", Some(explicit), &empty_cfg);
            let cfg_ui = resolve_cfg(&slot_ui, &params_ui);
            slot_ui.configure_from_hello(&params_ui, cfg_ui).unwrap();
            assert_eq!(slot_ui.current_config_and_caller().1.principal, explicit);
            slot_ui.get_or_open().unwrap();
            assert_eq!(
                slot_ui.config_and_caller_for_store(members_store.as_hooked_backend().as_ref()).unwrap().1.principal,
                explicit
            );
        }

        // 3. Read-restricted `store_members` fails closed when `store:meta` is unset, and
        //    short-circuits to `Ok(true)` once `store:meta` sets `multi_user = true`.
        let restricted_backing = in_memory_store();
        let (restricted, counts, deny_query) =
            GuardedNodeReadBackend::wrap_tracked(&restricted_backing, true, &[], true, false);
        let params = hello_for("store", Some(STORE_PRINCIPAL), &empty_cfg);

        let slot_pre_err = StoreSlot::with_env(&root_env);
        lock_or_recover(&slot_pre_err.inner).0 = Some(restricted.as_hooked_backend());
        let cfg_pre_err = resolve_cfg(&slot_pre_err, &params);
        let err_pre = slot_pre_err.configure_from_hello(&params, cfg_pre_err).unwrap_err();
        assert!(err_pre.contains("E_PERMISSION_DENIED"), "{err_pre}");

        let slot_lazy_err = StoreSlot::with_env(&root_env);
        let cfg_lazy_err = resolve_cfg(&slot_lazy_err, &params);
        slot_lazy_err.configure_from_hello(&params, cfg_lazy_err).unwrap();
        lock_or_recover(&slot_lazy_err.inner).0 = Some(restricted.as_hooked_backend());
        let err_lazy = slot_lazy_err.get_or_open().err().unwrap();
        assert!(err_lazy.contains("E_PERMISSION_DENIED"), "{err_lazy}");
        assert_eq!(lock_or_recover(&slot_lazy_err.inner).1.store_multi_user, None);

        deny_query.store(false, Ordering::SeqCst);
        let slot_for_err = StoreSlot::with_env(&root_env);
        let cfg_for_err = resolve_cfg(&slot_for_err, &params);
        slot_for_err.configure_from_hello(&params, cfg_for_err).unwrap();
        lock_or_recover(&slot_for_err.inner).0 = Some(restricted.as_hooked_backend());
        slot_for_err.get_or_open().unwrap();
        assert_eq!(lock_or_recover(&slot_for_err.inner).1.store_multi_user, Some(false));
        deny_query.store(true, Ordering::SeqCst);
        let err_for = slot_for_err.config_and_caller_for_store(restricted.as_hooked_backend().as_ref()).unwrap_err();
        assert!(err_for.contains("E_PERMISSION_DENIED"), "{err_for}");

        restricted_backing.set_multi_user(true).unwrap();
        counts.reset();
        let cfg_pre_ok = resolve_cfg(&slot_pre_err, &params);
        slot_pre_err.configure_from_hello(&params, cfg_pre_ok).unwrap();
        assert_eq!(slot_pre_err.current_config_and_caller().1.principal, OMITTED_ACTOR);
        slot_lazy_err.get_or_open().unwrap();
        assert_eq!(slot_lazy_err.current_config_and_caller().1.principal, OMITTED_ACTOR);
        assert_eq!(
            slot_for_err.config_and_caller_for_store(restricted.as_hooked_backend().as_ref()).unwrap().1.principal,
            OMITTED_ACTOR
        );
        assert_eq!(counts.members_queries.load(Ordering::SeqCst), 0);
        assert_eq!(counts.ddl_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn pure_store_gates_background_loops_while_legacy_autostarts_and_keeps_owner() {
        use impromptu_store::DEFAULT_HUMAN_PRINCIPAL;

        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("flywheel.toml");
        std::fs::write(&cfg_path, "").unwrap();
        let base_cfg = FlywheelConfig::from_value(&json!({
            "landing": { "submit_cmd": ["/bin/true"] },
            "promotion": { "poll_interval_ms": 60000 },
            "sources": [{
                "id": "self-src",
                "kind": "self",
                "enabled": true,
                "poll_interval_secs": 3600
            }],
            "media": {
                "enabled": true,
                "sink": "dry_run",
                "feeds": [{
                    "id": "feed-1",
                    "kind": "rss_atom",
                    "enabled": true,
                    "url": "https://example.com/feed.xml",
                    "poll_interval_secs": 3600
                }]
            }
        }))
        .expect("valid base flywheel config");
        assert!(!base_cfg.pure_store, "pure_store must default to false");
        assert!(base_cfg.has_promote_train_commands());
        assert!(base_cfg.has_source_pipeline_configs());

        let hello = HelloParams {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            agent_id: "store".into(),
            host: HostContext {
                principal: Some(STORE_PRINCIPAL.into()),
                config_path: Some(cfg_path),
                ..Default::default()
            },
            ..Default::default()
        };
        let flags = GroupFlags::default();
        let peer = PluginPeerSlot::new();

        // 1. Pure-store mode (via IMP_FLYWHEEL_PURE_STORE=1) preserves SingleUser human:owner
        //    caller and starts zero background loops.
        let mut pure_cfg = base_cfg.clone();
        let env = BTreeMap::from([(ENV_FLYWHEEL_PURE_STORE.to_string(), "1".to_string())]);
        let pure_slot = StoreSlot::with_env(&env);
        apply_pure_store_env(
            &mut pure_cfg,
            pure_slot.env_var(ENV_FLYWHEEL_PURE_STORE).as_deref(),
        )
        .unwrap();
        assert!(pure_cfg.pure_store);
        pure_slot.configure_from_hello(&hello, pure_cfg.clone()).unwrap();
        assert!(pure_slot.is_store_host());
        assert_eq!(
            pure_slot.current_config_and_caller().1.principal,
            DEFAULT_HUMAN_PRINCIPAL
        );
        lock_or_recover(&pure_slot.inner).0 = Some(in_memory_store().as_hooked_backend());
        let pure_cfg_slot = Arc::new(RwLock::new(pure_cfg.clone()));
        let train_slot = Arc::new(Mutex::new(None));
        let train_booting = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pipe_slot = Arc::new(Mutex::new(None));
        let pipe_booting = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let media_stop = Arc::new(Mutex::new(None));

        sync_promote_train_lifecycle(&train_slot, &train_booting, &pure_slot, &pure_cfg_slot, flags);
        sync_source_pipeline_lifecycle(
            &pipe_slot,
            &pipe_booting,
            &pure_slot,
            &pure_cfg_slot,
            &peer,
            flags,
        );
        sync_media_poller_lifecycle(&media_stop, &pure_slot, &peer, flags, false);
        assert!(lock_or_recover(&train_slot).is_none());
        assert!(lock_or_recover(&pipe_slot).is_none());
        assert!(lock_or_recover(&media_stop).is_none());
        assert!(!train_booting.load(std::sync::atomic::Ordering::Acquire));
        assert!(!pipe_booting.load(std::sync::atomic::Ordering::Acquire));

        // 2. Default legacy mode auto-starts PromoteTrain, source pipeline, and media poller
        //    with SingleUser human:owner caller, and flipping to pure_store stops all three.
        let legacy_slot = StoreSlot::with_env(&BTreeMap::new());
        legacy_slot.configure_from_hello(&hello, base_cfg.clone()).unwrap();
        assert!(legacy_slot.is_store_host());
        assert_eq!(
            legacy_slot.current_config_and_caller().1.principal,
            DEFAULT_HUMAN_PRINCIPAL
        );
        lock_or_recover(&legacy_slot.inner).0 = Some(in_memory_store().as_hooked_backend());
        let legacy_cfg_slot = Arc::new(RwLock::new(base_cfg));

        sync_promote_train_lifecycle(
            &train_slot,
            &train_booting,
            &legacy_slot,
            &legacy_cfg_slot,
            flags,
        );
        sync_source_pipeline_lifecycle(
            &pipe_slot,
            &pipe_booting,
            &legacy_slot,
            &legacy_cfg_slot,
            &peer,
            flags,
        );
        sync_media_poller_lifecycle(&media_stop, &legacy_slot, &peer, flags, false);
        assert!(lock_or_recover(&train_slot).is_some());
        assert!(lock_or_recover(&pipe_slot).is_some());
        assert!(lock_or_recover(&media_stop).is_some());

        legacy_slot.update_config(pure_cfg.clone()).unwrap();
        *legacy_cfg_slot.write().unwrap() = pure_cfg;
        sync_promote_train_lifecycle(
            &train_slot,
            &train_booting,
            &legacy_slot,
            &legacy_cfg_slot,
            flags,
        );
        sync_source_pipeline_lifecycle(
            &pipe_slot,
            &pipe_booting,
            &legacy_slot,
            &legacy_cfg_slot,
            &peer,
            flags,
        );
        sync_media_poller_lifecycle(&media_stop, &legacy_slot, &peer, flags, true);
        assert!(lock_or_recover(&train_slot).is_none());
        assert!(lock_or_recover(&pipe_slot).is_none());
        assert!(lock_or_recover(&media_stop).is_none());
    }

    #[test]
    fn store_host_shared_socket_enforces_backend_match_and_sqlite_fallthrough() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("flywheel.toml");
        std::fs::write(&cfg_path, "").unwrap();
        let db_path = tmp.path().join("demo.db");
        std::fs::write(&db_path, b"").unwrap();
        let pg_sock = tmp.path().join("pg.sock");
        std::fs::write(&pg_sock, b"").unwrap();
        let sqlite_target = StoreTarget::Sqlite(db_path.clone());
        let pg_target = StoreTarget::Uri("postgres://127.0.0.1:5432/impromptu".into());
        let postgresql_target = StoreTarget::Uri("postgresql://127.0.0.1:5432/impromptu".into());
        let noop_target = StoreTarget::Uri("noop://ignored".into());

        let hello_for = |target: &str| HelloParams {
            rpc_version: CORE_PLUGIN_RPC_VERSION,
            agent_id: "store".into(),
            host: HostContext {
                principal: Some(STORE_PRINCIPAL.into()),
                config_path: Some(cfg_path.clone()),
                store_target: Some(target.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };

        // 1. Mismatched backend (postgres socket vs SQLite target, no per-DB SQLite socket):
        //    must return None / false and fail closed in get_or_open_inner(true).
        let pg_env = BTreeMap::from([
            (STORE_SOCKET_ENV.to_string(), pg_sock.to_string_lossy().into_owned()),
            (
                impromptu_store::STORE_SOCKET_BACKEND_ENV.to_string(),
                "postgres".to_string(),
            ),
        ]);
        let host: Arc<dyn PluginStoreHost> =
            Arc::new(impromptu_store::tools::DefaultPluginStoreHost);
        let slot_mismatch = StoreSlot::with_env_and_host(&pg_env, Some(Arc::clone(&host)));
        slot_mismatch
            .configure_from_hello(
                &hello_for(&db_path.to_string_lossy()),
                FlywheelConfig::default(),
            )
            .unwrap();
        assert_eq!(slot_mismatch.existing_shared_socket(&sqlite_target), None);
        assert!(!slot_mismatch.can_backfill_on_hello());
        let err = slot_mismatch
            .get_or_open_inner(true)
            .err().expect("store-host backfill must fail closed on mismatched backend socket");
        assert!(
            err.contains("no active shared Store socket for store-host backfill"),
            "unexpected error: {err}"
        );

        // 2. Matching backend (postgres / postgresql URIs with postgres socket) returns Some / true,
        //    and non-existent socket returns None / false.
        assert_eq!(slot_mismatch.existing_shared_socket(&pg_target), Some(pg_sock.clone()));
        assert_eq!(
            slot_mismatch.existing_shared_socket(&postgresql_target),
            Some(pg_sock.clone())
        );
        assert_eq!(slot_mismatch.existing_shared_socket(&noop_target), None);
        slot_mismatch
            .configure_from_hello(
                &hello_for("postgres://127.0.0.1:5432/impromptu"),
                FlywheelConfig::default(),
            )
            .unwrap();
        assert!(slot_mismatch.can_backfill_on_hello());

        let missing_sock = tmp.path().join("missing-pg.sock");
        let missing_env = BTreeMap::from([
            (STORE_SOCKET_ENV.to_string(), missing_sock.to_string_lossy().into_owned()),
            (
                impromptu_store::STORE_SOCKET_BACKEND_ENV.to_string(),
                "postgres".to_string(),
            ),
        ]);
        let slot_missing = StoreSlot::with_env_and_host(&missing_env, Some(Arc::clone(&host)));
        slot_missing
            .configure_from_hello(
                &hello_for("postgres://127.0.0.1:5432/impromptu"),
                FlywheelConfig::default(),
            )
            .unwrap();
        assert_eq!(slot_missing.existing_shared_socket(&pg_target), None);
        assert!(!slot_missing.can_backfill_on_hello());

        // 3. Unset/blank IMP_STORE_SOCKET_BACKEND defaults to SQLite only.
        let unset_backend_env = BTreeMap::from([
            (STORE_SOCKET_ENV.to_string(), pg_sock.to_string_lossy().into_owned()),
            (
                impromptu_store::STORE_SOCKET_BACKEND_ENV.to_string(),
                String::new(),
            ),
        ]);
        let slot_unset = StoreSlot::with_env_and_host(&unset_backend_env, Some(Arc::clone(&host)));
        slot_unset
            .configure_from_hello(
                &hello_for(&db_path.to_string_lossy()),
                FlywheelConfig::default(),
            )
            .unwrap();
        assert_eq!(
            slot_unset.existing_shared_socket(&sqlite_target),
            Some(pg_sock.clone())
        );
        assert!(slot_unset.can_backfill_on_hello());
        assert_eq!(slot_unset.existing_shared_socket(&pg_target), None);
        slot_unset
            .configure_from_hello(
                &hello_for("postgres://127.0.0.1:5432/impromptu"),
                FlywheelConfig::default(),
            )
            .unwrap();
        assert!(!slot_unset.can_backfill_on_hello());

        // 4. Per-DB SQLite socket fallthrough when env socket has a mismatched backend.
        let db_sock = resolve_shared_store_socket_path(&db_path);
        if let Some(parent) = db_sock.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&db_sock, b"").unwrap();
        let slot_fallthrough = StoreSlot::with_env_and_host(&pg_env, Some(host));
        slot_fallthrough
            .configure_from_hello(
                &hello_for(&db_path.to_string_lossy()),
                FlywheelConfig::default(),
            )
            .unwrap();
        assert_eq!(
            slot_fallthrough.existing_shared_socket(&sqlite_target),
            Some(db_sock)
        );
        assert!(slot_fallthrough.can_backfill_on_hello());

        // 5. Without a host-injected `PluginStoreHost` (standalone OOP), store-host backfill stays off.
        let slot_standalone = StoreSlot::with_env(&pg_env);
        slot_standalone
            .configure_from_hello(
                &hello_for(&db_path.to_string_lossy()),
                FlywheelConfig::default(),
            )
            .unwrap();
        assert!(!slot_standalone.can_backfill_on_hello());
    }
}
