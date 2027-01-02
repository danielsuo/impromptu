//! `impromptu_swarm`: Store-free agent spawning (`Spawn`, `SpawnLimits`, `HostPlacement`,
//! `process`; `default = []`) plus opt-in `store`-feature symmetric Store-registered multi-agent
//! coordination (`ActorBridge`, `ActorLiveness`, `PathLocks`, `ReviewGate`, `WakeRouter`,
//! `AttentionCap`, and the `Swarm` bundle + OOP `impromptu-swarm` runner).

#![forbid(unsafe_code)]

pub mod agent_bundle;
pub mod agent_types;
pub mod checkpoint;
pub mod host_placement;
pub mod limits;
pub(crate) mod local_io;
pub mod process;
pub mod spawn;

#[cfg(feature = "store")]
pub mod activity;
#[cfg(feature = "store")]
pub mod actor_bridge;
#[cfg(feature = "store")]
pub mod actors;
#[cfg(feature = "store")]
pub mod attention_cap;
#[cfg(feature = "store")]
pub mod brief_policy;
#[cfg(feature = "store")]
mod channel_consolidate;
#[cfg(feature = "store")]
pub mod channel_policy;
#[cfg(feature = "store")]
pub mod chat_digest;
#[cfg(feature = "store")]
pub mod command_handlers;
#[cfg(feature = "store")]
pub mod commit_policy;
#[cfg(feature = "store")]
pub mod conversation;
#[cfg(feature = "store")]
pub mod dag_reconcile;
#[cfg(feature = "store")]
pub mod dedup;
#[cfg(feature = "store")]
pub mod edges;
#[cfg(feature = "store")]
pub mod fast_track;
#[cfg(feature = "store")]
pub mod task_shepherd;
#[cfg(feature = "store")]
pub mod migrate;
#[cfg(feature = "store")]
pub mod path_locks;
#[cfg(feature = "store")]
pub mod reactions;
#[cfg(feature = "store")]
pub mod read_markers;
#[cfg(feature = "store")]
mod mention_mask;
#[cfg(feature = "store")]
mod reply_summary;
#[cfg(feature = "store")]
pub mod review_gate;
#[cfg(feature = "store")]
pub mod role_fork;
#[cfg(feature = "store")]
pub mod role_pool;
#[cfg(feature = "store")]
pub mod schema;
#[cfg(feature = "store")]
pub mod spare_quota;
#[cfg(feature = "store")]
pub mod store_config;
#[cfg(feature = "store")]
pub mod store_host;
#[cfg(feature = "store")]
mod store_rules;
#[cfg(all(test, feature = "store"))]
pub(crate) mod test_store_host;
#[cfg(feature = "store")]
pub mod task_checks;
#[cfg(feature = "store")]
pub mod task_dispatch;
#[cfg(feature = "store")]
mod tool_access_wait;
#[cfg(feature = "store")]
pub mod tools;
#[cfg(feature = "store")]
pub mod waiting;
#[cfg(feature = "store")]
mod waiting_sync;
#[cfg(feature = "store")]
pub mod wake_router;
#[cfg(feature = "store")]
mod wake_router_mode;

/// Canonical manifest name of the `swarm` plugin bundle.
pub const PLUGIN_NAME: &str = "swarm";

/// Embedded manifest (`packages/swarm/plugin.toml`) for standalone and in-process hosts.
pub const SWARM_PLUGIN_TOML: &str = include_str!("../plugin.toml");

pub use agent_bundle::{
    narrow_tool_policy_value, read_agent_prompt_file, resolve_bundle_path, strip_yaml_frontmatter,
    tool_pattern_subsumes, validate_tool_policy_table, BundleResolveOptions, ResolvedAgentType,
    ResolvedDeployment,
};
pub use agent_types::{
    config_root_with_agent_role_overlay, format_deploy_target, normalize_peer_channel_scope,
    normalize_peer_handle, normalize_peer_principal, parse_deploy_target_scheme,
    parse_peer_deploy, peer_runtime_of_agent_value, resolve_agent_and_swarm_models,
    resolve_effective_agent_config, resolve_role_spawn_bounds, validate_deploy_name, AgentCatalog,
    AgentCatalogEntry, AgentEntryOrigin, AgentRuntime, AgentRuntimeKind, AgentTypeConfig,
    AgentTypeId, AllowParentTypes, DeployConfig, DeployStoreBinding, DeployWorkspace,
    EndpointAgentSpec, ExecAgentSpec, ExecProtocol, ExtendsSpec, ImpAgentSpec, LegacyPoolOverrides,
    PeerDeploySpec, PoolBinding, PoolScope, RestartPolicy, RestartPolicyKind, RoleLifecycle,
    RoleSpawnBounds, ScopeResolveError, StoreAccessMode, WorkspaceMode,
    DEFAULT_AGENT_TYPE_UI_ORDER, DEFAULT_RESTART_MAX_BACKOFF_MS, DEFAULT_RESTART_MIN_BACKOFF_MS,
    MAX_AGENT_EXTENDS_DEPTH, MAX_AGENT_TYPE_DEPTH, MAX_AGENT_TYPE_ID_LEN,
    MAX_AGENT_TYPE_SEGMENT_LEN, NATIVE_AGENT_RUNTIMES, RESERVED_AGENT_TYPE_IDS, TAG_PREFIX_ROLE,
    TAG_PREFIX_TYPE,
};
pub use host_placement::{
    validate_host_uri, HostAffinity, HostPlacement, HostPlacementConfig, HostPlacementState,
    HostSpec, PlacementDecision, PlacementError, PlacementRequest, PreferredUnavailablePolicy,
    DEFAULT_MAX_ACTIVE_PER_HOST, HOST_PLACEMENT_NAME, HOST_PLACEMENT_PRIORITY,
    STATE_HOST_PLACEMENT,
};
pub use limits::{
    SpawnCountsState, SpawnLimits, SpawnRestartState, EVENT_TRACE_SPAWN_CIRCUIT_OPEN,
    SPAWN_LIMITS_NAME, STATE_SPAWN_COUNTS, STATE_SPAWN_RESTART_PREFIX,
};
pub use process::{
    depth_from_env, describe_exit, environ_is_detached_fork_child, environ_is_detached_pool_child,
    environ_value, now_epoch_ms, opt_trimmed, parent_from_env, read_log_tail, reap_process_groups,
    spawn_process_group, terminate_process_group, validate_child_id, ProcessChild, ProcessSpec,
    TerminateOutcome, DEFAULT_RELOAD_DRAIN_TIMEOUT_SECS, DEFAULT_STOP_GRACE_MS,
    ENV_PARENT_AGENT_ID, ENV_SPAWN_DEPTH, ENV_STORE_ADMIN_TOKEN, ENV_STORE_AUTH_TOKEN,
    MAX_CHILDREN_PER_PARENT, MAX_RELOAD_DRAIN_TIMEOUT_SECS, MAX_SPAWN_DEPTH,
};
pub use spawn::{
    clamp_opt_effort, intersect_opt_peers, is_peer_allowed, is_peer_allowed_roles,
    normalize_allowed_peers_list, normalize_opt_allowed_peers, parse_agent_uri, parse_target_uri,
    read_trusted_allowed_peers, read_trusted_effort, validate_default_scheme,
    validate_endpoint_uri, AfterExitReport, AgentListArgs, AgentReloadArgs, AgentReloadReport,
    AgentSendArgs, AgentSpawnArgs, AgentStartArgs, AgentStopArgs, BeforeSpawnPatch, ChildExitInfo,
    ChildSpec, ChildStatus, EscalationAction, InprocChildAuthorizer, InprocForkMode,
    InprocLifetime, InprocOptions, InprocStateMode, InprocWorkspaceMode, ParsedTargetUri,
    ProvisionedWorkspace, ReloadAgentOutcome, ReloadItemStatus, RemoteHandle, RemoteTransport,
    Spawn, SpawnConfig, SpawnExtension, SpawnFileConfig, SpawnHandle, SpawnWorkspace,
    SupervisorCapabilities, SupervisorConfig, AGENT_SCHEME, DEFAULT_SPAWN_SCHEME,
    DEFAULT_SUPERVISOR_CONTROL_HANDLE, EVENT_AGENT_EXIT, EVENT_AGENT_MESSAGE, EVENT_AGENT_REPLY,
    EVENT_LOOP_BREAKER_ESCALATE, EVENT_SPAWN_BEFORE, EVENT_SPAWN_EXITED, EVENT_SPAWN_RELOADED,
    EVENT_SPAWN_STARTED, EVENT_TRACE_ESCALATION, EVENT_TURN_ERROR, INPROC_SCHEME, PROC_SCHEME,
    SPAWN_NAME, STATE_SPAWN_CWD_PREFIX, STATE_SPAWN_ENV_PREFIX, STATE_SPAWN_TARGET_PREFIX,
    STDIO_SCHEME, STOP_REASON_SUPERVISOR_CONTROL, TOOL_WORKSPACE_CREATE, UNIX_SCHEME,
};

#[cfg(feature = "store")]
pub use activity::{
    build_delivered_wake_put_op, clear_active_turn_meta, clear_active_turn_patch,
    clear_steered_active_thread, collect_activity_snapshot, collect_thread_activity,
    delivered_wake_node_id, delivered_wake_state_key, extract_store_trigger_seq,
    is_human_message_wake_payload, is_lead_actor, is_reviewer_actor, normalize_node_ref,
    promote_turn_activity, promote_turn_thinking, record_fork_consumed_wake, record_turn_end,
    record_turn_start, record_turn_steered_nodes, record_turn_tool_call, resolve_thread_root_id,
    sanitize_active_tool_name, ActivityPhase, ActivitySnapshot, DeliveredWake, DeliveredWakeState,
    QueuedWakeSeed, ThreadActivity, ThreadActivityOpts, ThreadWaiting, ACTIVE_TURN_META_KEYS,
    DEFAULT_PENDING_WAKE_TTL_MS, EVENT_WORKER_ERROR, MAX_DELIVERED_WAKES_PER_ACTOR,
    META_ACTIVE_NODE, META_ACTIVE_NODES, META_ACTIVE_PHASE, META_ACTIVE_SINCE_MS,
    META_ACTIVE_THREAD, META_ACTIVE_TOOL, META_ACTIVE_TURN, META_ACTIVE_TURN_STARTED_MS,
    META_ACTIVE_WAKE_SEQ, META_CONSUMED_WAKE_SEQ, META_FORK_CONSUMED_SEQS, META_LAST_TURN_DONE_MS,
    TAG_SWARM_WAKE,
};
#[cfg(feature = "store")]
pub use actor_bridge::{
    attach_error_escalation, format_pre_promote_resume_brief, install_pre_promote_handler,
    is_ephemeral_agent, load_pending_in_review_cards, load_pre_promote_checkpoint,
    load_unconsumed_pre_promote_checkpoint, mark_pre_promote_checkpoint_consumed,
    pre_promote_checkpoint_node_id, prune_agent_state_nodes, register_agent_spec,
    register_agent_tools, wire_store_agent_lifecycle, ActorBridge, ActorBridgeConfig,
    ActorLiveness, CapacitySweepReport, CapacityWatchdogConfig, ControlAuthorizer, ErrorRelay,
    InReviewReconcileConfig, InReviewReconciler, NudgeAction, NudgeKind, PendingReviewCard,
    PrePromoteAckEvent, PrePromoteAckStatus, PrePromoteCheckpoint, PrePromoteConfig,
    PrePromoteEvent, PrePromoteHandle, PrePromoteHandleOutcome, PrePromoteKey, StoreAgentSpec,
    StoreWireResult, StoreWiringOpts, SwarmCapacityWatchdog, WiredStore, ACTOR_BRIDGE_NAME,
    ACTOR_LIVENESS_NAME, DEFAULT_ACTOR_TTL_MS, DEFAULT_IN_REVIEW_COOLDOWN_MS,
    DEFAULT_IN_REVIEW_POLL_INTERVAL_MS, DEFAULT_IN_REVIEW_STARTUP_DELAY_MS, EVENT_AGENT_RETIRED,
    EVENT_PRE_PROMOTE, EVENT_PRE_PROMOTE_ACK, EVENT_TRACE_ACTOR_OFFLINE,
    EVENT_WAKE_RETRY_EXHAUSTED, HUMAN_SCHEME, IN_REVIEW_RECONCILE_PREFIX, PRE_PROMOTE_ACK_NODE,
    PRE_PROMOTE_DRAIN_NODE, PRE_PROMOTE_RESUME_PREFIX, PRE_PROMOTE_SCHEMA_VERSION,
    PRE_PROMOTE_TARGET_PREFIX, STATE_PRE_PROMOTE_CHECKPOINT, TARGET_PRE_PROMOTE_ACK,
    TARGET_PRE_PROMOTE_DRAIN,
    IN_REVIEW_RECONCILE_SOURCE, LEAD_AUTONOMY_PROMPT, MAX_WAKE_CRASH_ATTEMPTS,
    REPLY_BOUNDARY_PROMPT,
    TAG_STATUS_STARTING,
};
#[cfg(feature = "store")]
pub use actors::{
    actor_active_node_ids, actor_create_agent, actor_cursor_get, actor_cursor_set, actor_delete,
    actor_delete_with_report, actor_get, actor_handles_for, actor_list, actor_merge_meta,
    actor_patch_meta, actor_patch_spec, actor_to_ui_json, actor_update_config, actor_upsert,
    actor_upsert_host_spawn, agent_list, canonical_actor_id, classify_actor_lifecycle,
    collect_registered_agent_types, default_ui_order_for_type, eval_actor_liveness, human_list,
    is_ephemeral_actor, is_peer_runtime_actor, is_protected_standing_actor, is_retired_actor,
    is_roster_visible_actor, is_task_dispatch_worker_id, mark_actor_offline,
    mark_actor_offline_as, mark_actor_retired_as, next_agent_principal, next_worker_principal,
    roster_agent_list, set_working_on, strip_actor_prefix, strip_agent_prefix, strip_human_prefix,
    touch_actor_heartbeat, touch_actor_heartbeat_online_if, validate_custom_agent_tags,
    validate_new_agent_id, Actor, ActorBody, ActorDeleteReport, ActorLifecycle, ActorUpsertReq,
    AgentCreateSpec, AgentCrudError, AgentUpdatePatch, RegisteredAgentType, MANAGED_BY_AGENTS,
    META_LIFECYCLE, META_MANAGED_BY, META_MANUALLY_STOPPED, META_RETIRED, META_RETIRED_AT_MS,
    META_RETIRED_REASON, RESERVED_AGENT_IDS, TAG_ACTOR, TAG_AGENT, TAG_EPHEMERAL, TAG_HUMAN,
    TAG_OFFLINE, TAG_PREFIX_EPHEMERAL_FOR, TAG_PREFIX_HOST, TAG_PREFIX_MODEL, TAG_PREFIX_RUNTIME,
    TAG_PREFIX_SPAWNED_BY, TAG_RETIRED, TAG_SERVICE, TAG_STANDING, TAG_USER_CREATED,
};
#[cfg(feature = "store")]
pub use attention_cap::{
    AttentionCap, PendingWakeBucket, ATTENTION_CAP_NAME, EVENT_TRACE_WAKE_COALESCED,
    EVENT_WAKE_DELIVER,
};
#[cfg(feature = "store")]
pub use channel_policy::{
    ChannelPolicy, ChannelPolicyError, CHANNEL_POLICY_NAME, TAG_CHANNEL, TAG_CHANNEL_PREFIX,
};
#[cfg(feature = "store")]
pub use chat_digest::{
    advance_agent_chat_watermark, build_human_side_chat_digest,
    build_human_side_chat_digest_with_metadata, ensure_agent_chat_watermarks_table,
    escape_xml, is_people_only_message, is_people_only_tag, is_people_only_value,
    node_message_audience, normalize_audience_tags, validate_message_audience_before_commit_async,
    validate_people_only_handles, validate_people_only_to_value, validate_watermark_pk_parts,
    watermark_pk, AgentChatWatermark, BuildDigestReq, DigestMemberRole, DigestProvenance,
    MessageAudience, SideChatDigest, SideChatDigestEntry, DEFAULT_FIRST_JOIN_LOOKBACK_MS,
    LEGACY_TAG_AUDIENCE_HUMANS, LEGACY_TAG_SIDE_CHAT, MAX_DIGEST_BYTES, MAX_DIGEST_MESSAGES,
    TABLE_AGENT_CHAT_WATERMARKS, TAG_AUDIENCE_AGENT, TAG_AUDIENCE_PEOPLE, WATERMARK_PK_PREFIX,
};
#[cfg(feature = "store")]
pub use conversation::{
    branch_lineage, collect_tree_branches_json, fork_conversation, fork_node, is_chat_message_node,
    is_diff_review_entity_node, is_excluded_chat_post_node, is_isolated_branch_node,
    is_side_question_branch, is_side_question_branch_id, is_valid_source_view,
    list_child_branches_json, load_node_thread_json, query_conversation, reply_in_store,
    source_view_from_tags, source_view_tag, summarize_branch_node_json,
    validate_message_view_before_commit_async, validate_message_view_tags, validate_source_view,
    BranchHop, BranchLineage, BranchLineageQuery, BranchSummary, ConversationMessage,
    ConversationQuery, ForkOutcome, ForkReq, ReplyAttachment, ReplyOutcome, ReplyReq, BRANCH_TAG,
    DIFF_COMMENT_TAG, DIFF_REVIEW_TAG, EDGE_KIND_FORKED_FROM, EXCLUDED_CHAT_POST_TAGS,
    MAX_SOURCE_VIEW_LEN, MESSAGE_TAG, THREAD_FORKED_EVENT, VIEW_TAG_PREFIX,
};
#[cfg(feature = "store")]
pub use dag_reconcile::{
    collect_residual_bottlenecks, compute_bottleneck_fingerprint, is_resource_exhaustion_error,
    parse_mem_available_bytes, BottleneckKind, DagBottleneck, DagReconcileConfig,
    DagReconcileSummary, DagReconcileReason, ResourceProbe, ResourceSnapshot,
    SystemResourceProbe, DAG_RECONCILE_PREFIX, DAG_RECONCILE_SOURCE,
    DEFAULT_DAG_RECONCILE_INTERVAL_SECS, DEFAULT_DAG_RECONCILE_WAKE_COOLDOWN_SECS,
    DEFAULT_MIN_FREE_DISK_MIB, DEFAULT_MIN_FREE_MEM_MIB, EVENT_DAG_RECONCILE,
    MAX_DAG_RECONCILE_INTERVAL_SECS, MAX_DAG_RECONCILE_WAKE_COOLDOWN_SECS, MAX_RESOURCE_FLOOR_MIB,
};
#[cfg(feature = "store")]
pub use dedup::{
    find_similar_tags_and_nodes, merge_tags, node_merge, node_tag_jaccard, tag_similarity_score,
    MergeTagsReq, MergeTagsResult, NodeMergeReq, SimilarNode, SimilarTag, SimilarityReport,
    EVENT_NODES_MERGED, EVENT_TAGS_MERGED, TAG_SUPERSEDED,
};
#[cfg(feature = "store")]
pub use brief_policy::{
    brief_overlay_commit_validator, parse_brief_state_node_id, validate_brief_overlay_body,
    BriefDismissEntry, BriefOverlayState, BriefOverlayValidator, BriefPriorWatermark,
    BriefSnoozeEntry, BRIEF_OVERLAY_VALIDATOR_NAME, BRIEF_SCHEMA_VERSION,
    MAX_BRIEF_DISMISSED_ITEMS, MAX_BRIEF_ITEM_ID_LEN, MAX_BRIEF_REVISION_LEN,
    MAX_BRIEF_SNOOZED_ITEMS, MAX_BRIEF_SNOOZE_HORIZON_MS,
};
#[cfg(feature = "store")]
pub use command_handlers::{register_swarm_command_handlers, SWARM_COMMAND_OPS};
#[cfg(feature = "store")]
pub use commit_policy::{
    message_view_commit_validator, reaction_commit_normalizer, reaction_commit_validator,
    read_marker_commit_normalizer, read_marker_commit_validator, register_swarm_commit_pipeline,
    swarm_commit_normalizers, swarm_commit_validators, waiting_commit_validator,
    MessageViewValidator, ReactionNormalizer, ReactionValidator, ReadMarkerNormalizer,
    ReadMarkerValidator, WaitingValidator, MESSAGE_VIEW_VALIDATOR_NAME, REACTION_NORMALIZER_NAME,
    REACTION_VALIDATOR_NAME, READ_MARKER_NORMALIZER_NAME, READ_MARKER_VALIDATOR_NAME,
    WAITING_VALIDATOR_NAME,
};
#[cfg(feature = "store")]
pub use edges::{
    apply_swarm_mutable_tag_prefixes, blocking_deps, blocking_deps_with, configure_swarm_backend,
    configure_swarm_hooks,
    canonical_channel_for_store, channel_create, channel_delete,
    channel_update, channel_usage_counts, configure_swarm_store, consolidate_main_channel,
    dependency_edges_for, dependency_pair, dependent_edges_for,
    derived_work_for_message, derived_work_for_messages,
    is_actor_subject_edge_kind, is_authorized_supervisor_caller, is_dependency_edge_kind,
    is_node_ready, is_node_resolved_default, is_non_post_node, is_non_post_tag,
    is_swarm_control_event, is_task_prereq_resolved, is_task_prereq_verified_submitted,
    is_urgent_event, is_urgent_event_for, is_valid_channel_ident,
    is_valid_channel_name, is_valid_origin_message, is_valid_plugin_channel_name,
    is_valid_user_channel_name,
    list_registered_plugin_channels, list_registered_user_channels, node_readiness,
    origin_message_ids, origin_messages_for, parse_channel_name, parse_plugin_channel_node,
    parse_user_channel_name, parse_user_channel_node, requires_promoted_prereqs,
    resolve_about_tag_plugin_channel,
    resolve_node_channel, resolve_node_plugin_channel, resolve_origin_message, steer_in_store,
    swarm_protected_writes_rules, swarm_watcher_hooks, watcher_cursor_get, watcher_cursor_set,
    with_swarm_watch_defaults, with_swarm_watcher_defaults, BlockingDep, BlockingDepState,
    ChannelCreateReq, ChannelCrudError, ChannelDeleteOutcome, ChannelUpdateOutcome,
    ChannelUpdateReq, ChannelUsageCounts, ConsolidateMainChannelReport, DerivedWorkKind,
    DerivedWorkRef, NodeReadiness, OriginMessageRef,
    RegisteredPluginChannel, RegisteredUserChannel, SteerOutcome, SteerReq, SwarmWatcherHooks,
    WatcherCursor, ACTOR_SUBJECT_EDGE_KINDS,
    DEFAULT_STALE_AFTER_SECS,
    EDGE_KIND_ABOUT, EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_BLOCKS,
    EDGE_KIND_CHILD_OF, EDGE_KIND_CITES, EDGE_KIND_CLAIMS, EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_DISMISSES, EDGE_KIND_LEADS, EDGE_KIND_MENTIONS,
    EDGE_KIND_PROPOSES, EDGE_KIND_RELATES_TO, EDGE_KIND_REPLIES_TO, EDGE_KIND_REQUESTS_CHANGES,
    EDGE_KIND_REVIEW_BY, EDGE_KIND_SUBSCRIBES, EDGE_KIND_SUPERSEDED_BY, EDGE_KIND_WORKING_ON, EVENT_CHANNEL_CREATED, EVENT_CHANNEL_DELETED,
    EVENT_CHANNEL_RENAMED, EVENT_CHANNEL_UPDATED, EVENT_KIND_MESSAGE, EVENT_KIND_SHUTDOWN,
    EVENT_KIND_STEER, EVENT_TASK_UNBLOCKED,
    MAIN_CHANNEL, MAIN_CHANNEL_TAG, MAX_CHANNEL_DESCRIPTION_CHARS, NON_POST_NODE_TAGS, NOTE_TAG,
    PLUGIN_CHANNEL_PREFIX, STATUS_DONE, STATUS_TODO, SWARM_CONTROL_KINDS,
    SWARM_MUTABLE_TAG_PREFIXES, SWARM_URGENT_FIELDS,
    SWARM_URGENT_KINDS, TAG_PLUGIN_CHANNEL, TAG_REQUIRES_PROMOTED, TAG_TASK,
    TAG_USER_CHANNEL,
};
#[cfg(feature = "store")]
pub use fast_track::{
    calibrate_fast_track_config, commit_fast_track_state_receipt, evaluate_fast_track,
    extract_change_value_token, extract_pending_change_id, extract_submitted_change_id,
    fast_track_receipt_state_id, format_fast_track_summary,
    inspect_and_evaluate, is_fast_track_invalidated_for, is_fast_track_receipt_state_id,
    measure_review_calibration, measure_review_calibration_from_store, normalize_change_id,
    validate_snapshot_hash, CalibratedFastTrackPolicy, CmdDiffStatProvider, DiffFileStat,
    DiffInspectRequest, DiffStatProvider, DiffStatReport, FastTrackCalibrationConfig,
    FastTrackDecision, FastTrackReceipt, FastTrackStateCheck, FastTrackStateReceipt,
    OptionalDiffProvider, ReviewCalibrationReport, ReviewFastTrackConfig, ScopeCalibrationStats,
    BODY_FAST_TRACK_APPROVAL, BODY_FAST_TRACK_INVALIDATED, DEFAULT_CALIBRATION_MAX_ESCAPE_PCT,
    DEFAULT_CALIBRATION_MIN_R1_PASS_PCT, DEFAULT_CALIBRATION_MIN_SAMPLES,
    DEFAULT_CALIBRATION_WIDENED_NON_TEST_LINES, DEFAULT_CALIBRATION_WIDENED_TOTAL_LINES,
    DEFAULT_CALIBRATION_WINDOW_MS, DEFAULT_FAST_TRACK_MAX_NON_TEST_LINES,
    DEFAULT_FAST_TRACK_MAX_TOTAL_LINES, DEFAULT_FAST_TRACK_TIMEOUT_SECS,
    ENV_FAST_TRACK_SNAPSHOT_HASH, EVENT_REVIEW_FAST_TRACK_APPROVED,
    EVENT_REVIEW_FAST_TRACK_INVALIDATED, FAST_TRACK_STATE_RECEIPT_VERSION,
    STATE_FAST_TRACK_RECEIPT_KEY_PREFIX,
};
#[cfg(feature = "store")]
pub use task_shepherd::{
    classify_pm_actor_state, format_active_pm_tasks_index, task_declared_pm_owner,
    task_origin_thread_id, is_shepherd_terminal_node, is_shepherd_terminal_status, is_lead_actor_node,
    is_lead_target_state, is_lead_target_str, is_lead_target_sync, is_pm_instance_principal,
    is_pm_shepherd_actor_node, is_scoped_pm_shepherd_actor,
    is_scoped_pm_shepherd_node, is_wakeable_pm_shepherd_node, list_active_pm_tasks,
    resolve_active_pm_for_actor_state, resolve_active_pm_for_actor_sync,
    resolve_active_pm_for_node_state, resolve_active_pm_for_node_sync,
    resolve_active_pm_for_task_state, resolve_active_pm_for_task_sync,
    resolve_escalation_target_for_node, task_pm_actor_id, task_pm_principal,
    ActivePmTaskIndexEntry, TaskShepherd, TaskShepherdState, ACTIVE_PM_TASKS_INDEX_TAG,
    EVENT_TASK_PM_RECEIPT, MAX_ACTIVE_PM_TASKS_INDEX_ENTRIES, META_SHEPHERD_SCOPE_ID, META_ORIGIN_THREAD_ID,
    PM_PRINCIPAL_PREFIX, PM_TASK_PRINCIPAL_PREFIX, ROLE_PM, TAG_ROLE_PM,
};
#[cfg(feature = "store")]
pub use edges::{EDGE_KIND_STEP_OF, TAG_GOAL};
#[cfg(feature = "store")]
pub use path_locks::{
    patterns_overlap, LockIndex, LockLease, LockMode, PathLocks, EVENT_CRON_TICK,
    EVENT_TRACE_LOCK_EXPIRED, EVENT_TRACE_LOCK_RELEASED, PATH_LOCKS_NAME, STATE_LOCKS_INDEX,
};
#[cfg(feature = "store")]
pub use reactions::{
    apply_reaction, apply_reaction_as_actor, catalog_row_pk, ensure_reaction_tables,
    is_valid_unicode_emoji, list_reaction_catalog, ops_touch_reactions, parse_reaction_row_pk,
    reaction_row_pk,
    reactions_for_messages, reconcile_external_message_reactions,
    replace_provider_reaction_catalog, sanitize_reaction_image_url, sanitize_reaction_label,
    summarize_reaction_rows, validate_and_normalize_reaction_commit_ops, validate_provider_id,
    validate_reaction_before_commit, validate_reaction_key, ExternalReactionInput, MessageReaction,
    ReactOutcome, ReactReq, ReactionAction, ReactionCatalogEntry, ReactionCatalogRow,
    ReactionCatalogView, ReactionKind, ReactionSummary, DEFAULT_CATALOG_PROVIDER,
    DEFAULT_QUICK_REACTIONS, MAX_CATALOG_ITEMS_PER_PROVIDER, MAX_QUICK_REACTIONS,
    MAX_REACTION_TABLE_QUERY_LIMIT, REACTION_KIND_CUSTOM, REACTION_KIND_UNICODE,
    REACTION_SOURCE_LOCAL, TABLE_MESSAGE_REACTIONS, TABLE_REACTION_CATALOG,
};
#[cfg(feature = "store")]
pub use read_markers::{
    commit_with_monotonic_read_markers, ensure_read_marker_table, ops_touch_read_markers,
    parse_read_marker_row_pk, read_marker_row_pk, read_markers_for_principal,
    validate_and_normalize_read_marker_commit_ops, validate_read_marker_before_commit,
    validate_read_marker_scope_key, UiReadMarker, MAX_READ_MARKERS_PER_FEED,
    MAX_READ_MARKER_SCOPE_KEY_BYTES, TABLE_UI_READ_MARKERS,
};
#[cfg(feature = "store")]
pub use reply_summary::{
    enrich_reply_summaries, EnrichedReplySummary, ReplySummaryEnrichOpts, ReplySummaryEntry,
    MAX_REPLY_SUMMARY_ENTRIES, MAX_REPLY_SUMMARY_PAGE_NODES,
};
#[cfg(feature = "store")]
pub use review_gate::{
    check_not_self_approver, ReviewGate, DEFAULT_REQUIRED_APPROVALS, EDGE_APPROVES,
    EDGE_ASSIGNED_TO, EDGE_REQUESTS_CHANGES, EDGE_REVIEW_BY,
    EDGE_WORKING_ON, EVENT_REVIEW_CHANGES_REQUESTED, EVENT_TASK_APPROVED, REVIEW_GATE_NAME,
};
#[cfg(feature = "store")]
pub use role_fork::{
    derive_state_home_from_tape_path, fork_of_tag, fork_parent_of_actor, fork_parent_of_spec,
    check_side_question_tool_call, fork_parent_of_tags, fork_prefix_snapshot_path,
    format_fork_wake_prompt, format_side_question_boundary, is_fork_actor, is_fork_actor_retired,
    is_fork_node, is_fork_process_env, is_fork_spec, load_fork_prefix_snapshot,
    next_fork_principal, record_actor_turn_checkpoint, retire_fork_actor,
    write_fork_prefix_snapshot, ForkExitPlan, ForkPrefixSnapshot, ForkSkipReason, RoleForkConfig,
    RoleForkCoordinator, RoleForkPolicy, TurnCheckpoint, WakeForkDecision, ENV_FORK_OF,
    ENV_FORK_ORIGIN_THREAD, ENV_FORK_PREFIX_PATH, ENV_FORK_PRINCIPAL, ENV_FORK_READ_ONLY,
    ENV_FORK_TURN_ID, ENV_SWARM_AGENT, FORK_FOLLOWUP_SOURCE, FORK_PREFIX_SNAPSHOT_VERSION,
    FORK_RECOVERY_SOURCE, FORK_WAKE_PREFIX, FRESH_FORK_TURN_ID, MAX_FORK_PREFIX_SNAPSHOT_BYTES,
    MAX_FORK_PRINCIPAL_LEN,
    META_FORKED_FROM_TURN_ID, META_FORK_OF, META_FORK_ORIGIN_THREAD, META_FORK_READ_ONLY,
    META_LAST_COMMITTED_PREFIX_PATH, META_LAST_COMMITTED_SESSION_ID, META_LAST_COMMITTED_TAPE_PATH,
    META_LAST_COMMITTED_TURN_ID, META_LAST_TURN_STATUS, SIDE_QUESTION_BOUNDARY_TAG,
    META_SESSION_ID, TAG_PREFIX_FORK_OF,
};
#[cfg(feature = "store")]
pub use role_pool::{
    build_pool_child_spec, delete_role_pool, delete_role_pool_in_store, discover_principal_tape,
    emit_role_slot_dispatched, finalize_role_slot_run, is_context_overflow_error,
    is_live_detached_pool_child_pid, is_live_non_zombie_pid, is_live_pool_child_pid,
    is_role_pool_suppressed, is_scope_terminal_status, load_role_pool_control_state,
    normalize_pool_role, parse_role_pools_from_root, pool_principal_for_scope,
    publish_role_pools, read_role_pools_snapshot, resolve_resume_target, resolve_role_pools, role_pool_resume_warning,
    role_pools_snapshot_json, role_slot_key, set_role_pool_model, set_role_pool_stopped,
    terminate_pool_child_pid, ModelTagTier, PoolSpawnRequest, ResolvedRolePool, RoleDispatchEntry,
    RolePoolConfig, RolePoolConfigError, RolePoolControlState, RolePoolDeleteUpdate,
    RolePoolModelUpdate, RolePoolSnapshot, RolePoolStopEntry, RolePoolStopReq, RolePoolStopUpdate,
    RolePoolsSnapshot, RoleRunReceipt, RoleSlotExit, RoleSlotState, RoleSlotTerminalEvent,
    RunOutcome, ScopeDispatchRecord, DEFAULT_POOL_MAX_CONCURRENT, EVENT_ROLE_COMPLETED,
    EVENT_ROLE_DISPATCHED, EVENT_ROLE_ESCALATED, EVENT_ROLE_FAILED, EVENT_ROLE_POOL_RESUMED,
    EVENT_ROLE_POOL_STOPPED, MAX_ROLE_RUN_RECEIPTS, STATE_ROLE_POOL_STOPPED_NODE_ID,
    TAG_MODEL_ROUTE_REWORK,
};
#[cfg(feature = "store")]
pub use spare_quota::{
    classify_admission_class, classify_admission_class_with_state, classify_scope_node_admission,
    evaluate_bucket_scale, is_interactive_role_name, is_quota_scale_enabled_in_config_root,
    load_quota_scale_state, parse_virtual_model_aliases_from_root, quota_scale_query_for_node,
    quota_scale_state_from_nodes, read_quota_scale_state, BucketScaleEntry, BucketScaleInput,
    BucketScaleTransition, DreamWatermarkState, EffectiveQuotaCap, QuotaAdmissionClass,
    QuotaHeadroomSignal, QuotaScaleConfig, QuotaScalePhase, QuotaScaleQuery, QuotaScaleState,
    ScaleHold, SpareDispatchRecord, SpareQuota, SpareQuotaModelRow, SpareQuotaProfileRow,
    SpareQuotaState, DEFAULT_DREAM_COOLDOWN_MS, DEFAULT_DREAM_MAX_INDEX_BYTES,
    DEFAULT_DREAM_MAX_OBSERVATIONS, DEFAULT_DREAM_MIN_EVIDENCE_SESSIONS,
    DEFAULT_QUOTA_BUCKET_STALE_AFTER_MS, DEFAULT_QUOTA_SCALE_COOLDOWN_MS,
    DEFAULT_QUOTA_SCALE_FLOOR_PCT, DEFAULT_QUOTA_SCALE_HYSTERESIS_PCT,
    DEFAULT_QUOTA_SCALE_MIN_CONCURRENT, DEFAULT_QUOTA_SCALE_START_PCT, DEFAULT_QUOTA_SCALE_STEPS,
    DEFAULT_SPARE_HIGH_PRIORITY_MAX, DEFAULT_SPARE_MAX_DISPATCH_PER_TICK,
    DEFAULT_SPARE_MIN_BACKLOG_PRIORITY, DEFAULT_SPARE_MIN_REMAINING_PCT,
    DEFAULT_SPARE_RESET_HORIZON_MS, DEFAULT_SPARE_WAKE_ROLE_TAG, EVENT_TRACE_QUOTA_SCALE_CHANGED,
    EVENT_TRACE_SPARE_QUOTA_DISPATCH, EVENT_TRACE_SPARE_QUOTA_DREAM, FULL_SCALE_BPS,
    OP_KNOWLEDGE_DREAM_CONSOLIDATE, QUOTA_SCALE_P0_RESERVE_SLOTS, SPARE_QUOTA_NAME,
    STATE_SPARE_QUOTA_DISPATCHED, STATE_SPARE_QUOTA_DREAM, STATE_SPARE_QUOTA_DREAM_PENDING,
    STATE_SPARE_QUOTA_SCALE, STATE_SPARE_QUOTA_SCALE_NODE_ID,
};
#[cfg(feature = "store")]
pub use migrate::{
    default_audit_registry, is_migration_client_op_id, is_quiet_migration_edge_event,
    migrate_store_graph, migrate_store_graph_with_registry, run_store_migrate_cli,
    run_store_migrate_cli_with_host,
    NodeAnomalyCounts, RewrittenEdgeTimestamp, StoreAuditSnapshot, StoreMigrateActions,
    StoreMigratePreconditions, StoreMigrateReq, StoreMigrateResp, StoreViolation,
    MIGRATION_CLIENT_OP_PREFIX,
};
#[cfg(feature = "store")]
pub use schema::{
    backfill_typed_graph, branch_node_kind, brief_note_node_kind, canonicalize_write_edge_kind,
    default_swarm_edge_backfill_rules, goal_node_kind, message_node_kind, note_node_kind,
    register_legacy_goal_graph_schema, register_swarm_graph_schemas,
    register_swarm_schemas_on_store,
    require_canonical_write_edge_kind, AboutEdge, BlocksEdge, BranchGraphNode, BriefNoteGraphNode,
    ChildOfEdge, CitesEdge, ClaimsEdge, DerivedFromEdge, DismissesEdge, ForkedFromEdge,
    GoalGraphNode, GraphBackfillReport, LeadsEdge, MentionsEdge, MessageGraphNode, NoteGraphNode,
    ProposesEdge, RelatesToEdge, RepliesToEdge, StepOfEdge, SubscribesEdge, SupersededByEdge,
    SwarmSchemaProvider, BRIEF_NOTE_NODE_KIND, CHANNEL_NODE_KIND, GOAL_ALLOWED_STATUS_TAGS,
    LEGACY_FORK_RECEIPT_NODE_KIND, LOCK_NODE_KIND, STATE_BRIEF_PREFIX,
};
#[cfg(feature = "store")]
pub use store_util::status_of;
#[cfg(feature = "store")]
pub use task_dispatch::{
    external_pause_state_ids, extract_task_file_scopes, is_diff_amend_exemption_change,
    is_task_user_stopped, load_dispatch_ledger_from_node, load_dispatch_parked_tasks,
    lock_node_id_for_task, plan_dispatch_cycle, preflight_worker_lifecycle, task_has_hold_pending,
    task_is_diff_amend_fix, task_is_diff_amend_mode, task_pending_cl,
    validate_diff_amend_closeout, DeferredScopeConflict, DispatchLedger, DispatchPauseNotice,
    DispatchPlan, DispatchSweepReport, PlannedDispatch, ScopeHoldPolicy, StaleWorkerFailure,
    TaskDispatchConfig, TaskDispatchRecord, TaskDispatcher, WorkerLifecycleAction,
    WorkerLifecycleError, WorkerLifecycleOutcome, WorkerLifecyclePreflight,
    WorkerLifecyclePreflightReq, DEFAULT_LOCK_TTL_MS, DEFAULT_MAX_CONCURRENT_TASKS,
    DEFAULT_MAX_CONSECUTIVE_FAILURES, DEFAULT_MAX_ORPHAN_REVIEW_REWAKES,
    DEFAULT_ORPHAN_REVIEW_GRACE_MS, DEFAULT_POLL_INTERVAL_SECS,
    DEFAULT_STAGE_CLEANUP_TIMEOUT_SECS, DIFF_MODE_AMEND, EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT,
    EVENT_TASK_CIRCUIT_OPEN,
    EVENT_TASK_DISPATCHED, EVENT_TASK_DISPATCH_FAILED, EVENT_TASK_DISPATCH_PAUSE,
    EVENT_TASK_DISPATCH_RESUME, EVENT_TASK_PROMOTED, MAX_DISPATCH_SCOPE_RECORDS,
    MAX_DISPATCH_STATE_NODE_BYTES, MAX_DISPATCH_TASK_RECORDS, PARKED_STAGE_CANARY,
    PARKED_STAGE_STOPPED, RESOLUTION_ALREADY_SHIPPED, RESOLUTION_DUPLICATE, RESOLUTION_SUPERSEDED,
    STATE_TASK_DISPATCH_PAUSE, STATE_TASK_DISPATCH_STATE, TABLE_TASK_DISPATCH_ENTRIES,
    TAG_CIRCUIT_OPEN, TAG_HOLD_PENDING, TAG_PARKED, TAG_STATUS_APPROVED, TAG_STATUS_IN_REVIEW,
    TASK_DISPATCH_NAME, TERMINAL_DONE_RESOLUTIONS,
};
#[cfg(feature = "store")]
pub use store_config::{
    resolve_default_store_db_path, resolve_shared_store_socket_path, EphemeralStoreDir,
    EphemeralStoreMode, SwarmResolvedTarget, SwarmStoreAttachment, SwarmStoreConfig,
    SwarmWatcherConfig, SwarmWatcherHooks as SwarmWatcherHooksTrait,
};
#[cfg(feature = "store")]
pub use store_host::{
    ctx_swarm_store_host, BindInprocChildStoreReq, InprocChildStoreReq,
    IntoTurnStoreResolver, NodeVisibilityReq, SpawnSwarmWatcherReq, StoreError, SwarmBackendRouter,
    SwarmBackendSlot, SwarmHookTarget, SwarmHookRegistrar, SwarmStoreHost,
    WireAttachmentOpenReq, WiredAttachmentSpec, SWARM_STORE_BRIDGE_TIMEOUT,
};
#[cfg(feature = "store")]
pub use tools::{
    attach_oop_swarm_domain_tools, attach_oop_swarm_domain_tools_with_host,
    register_swarm_domain_tools,
    swarm_domain_tool_door, MergeTagsToolArgs, NodeMergeToolArgs, SimilarTagsToolArgs,
    SWARM_DOMAIN_TOOL_NAMES,
};
#[cfg(feature = "store")]
pub use waiting::{
    apply_diff_wait_event, apply_policy_grant_follow_up, classify_human_attention,
    classify_human_attention_for, collect_wait_targets,
    collect_waiting_tags, infer_default_human_attention,
    is_attention_tag, is_human_wait_tag, is_human_wait_tag_for,
    is_matching_protected_root_wait_tag, is_notice_dismissed, is_terminal_wait_status,
    is_waiting_tag, list_active_waits, load_waiting_tag_sources, node_is_stalled,
    node_should_clear_waits, node_supports_awaits_edge, node_wait_requester, parse_waiting_tags,
    plan_waiting_tag_ops_async,
    project_wait_targets, project_waiting_on, project_waiting_on_with_entries,
    reconcile_waiting_after_commit, reconcile_waiting_after_commit_with_meta,
    register_waiting_graph_schemas, set_waiting_on,
    set_waiting_on_typed, target_from_waiting_tag, task_has_human_reviewer,
    validate_linked_decision_wait_clear_async, validate_notice_snooze_dismiss,
    validate_wait_reason,
    validate_waiting_before_commit, validate_waiting_before_commit_async, validate_waiting_tag,
    validate_waiting_tags, wait_tag_to_actor_handle, wait_target_for_actor,
    waiting_human_tags_for_handles, ActiveWaitNode, ActiveWaitNodeKind, ActiveWaitsSnapshot,
    AttentionReason, AwaitsEdge, SetWaitingOnReq, SetWaitingOnResult, WaitEventCtx, WaitTagDelta,
    WaitTarget, WaitTargetKind, WaitTargetView, WaitingError, WaitingGraphSchemas,
    ATTENTION_TAG_PREFIX, EDGE_KIND_AWAITS, EVENT_DIFF_COMMENT_ADDRESSED,
    EVENT_DIFF_COMMENT_DISPATCHED, EVENT_DIFF_COMMENT_PUBLISHED, EVENT_DIFF_COMMENT_REOPENED,
    EVENT_DIFF_COMMENT_REPLIED, EVENT_DIFF_COMMENT_RESOLVED, EVENT_DIFF_REVIEW_SYNCED,
    EVENT_WAIT_OPENED, EVENT_WAIT_RESOLVED, LINKED_DECISION_CONFLICT_PREFIX,
    MAX_WAIT_REASON_LEN, MAX_WAIT_TARGETS_PER_NODE,
    TERMINAL_WAIT_STATUSES, WAITING_TAG_PREFIX, WAIT_REASON_CHANGES_REQUESTED,
    WAIT_REASON_CLEARED, WAIT_REASON_CLOSED, WAIT_REASON_DECIDED, WAIT_REASON_REPLACED,
    WAIT_REASON_REPLIED, WAIT_REASON_REVIEWED, WAIT_REASON_REVIEW_REQUESTED,
};
#[cfg(feature = "store")]
pub use waiting_sync::{
    is_projected_untagged_waiting_goal, is_pure_goal_node, legacy_goal_status,
    load_waiting_legacy_goals_as_tasks, looks_like_human_decision_ask, matches_wait_filter,
    parse_patch_wait_req, patch_legacy_goal, project_legacy_goal_as_task_node,
    projected_legacy_goal_origin, resolve_human_reply_waits_in_store,
    transition_legacy_goal_status, validate_reply_decision, LegacyGoalPatch, LegacyGoalStatus,
    ReplyDecision, ReplyPolicyGrant, ReplyProtectedRoot, WaitingMessageAsks,
    INBOX_SUBJECT_NODE_KINDS, MAX_HUMAN_WAIT_REPLY_CHARS,
    MAX_REPLY_DECISION_OPTIONS,
    MAX_REPLY_DECISION_OPTION_CHARS, MAX_REPLY_DECISION_TEXT_CHARS, WAIT_REASON_GOAL_WAITING,
    WAIT_REASON_THREAD_ASK,
};
#[cfg(feature = "store")]
pub use wake_router::{
    extract_mentions_and_roles, WakeCursorState, WakeRouter, EDGE_SUBSCRIBES,
    EVENT_TRACE_FEEDBACK_PROMOTED, EVENT_WAKE_DISPATCH, WAKE_REASON_FEEDBACK_PROMOTED,
    WAKE_REASON_TOOL_ACCESS_RESOLVED, WAKE_ROUTER_NAME,
};

#[cfg(feature = "store")]
pub const SWARM_NAME: &str = "swarm";

/// All Store-scoped coordination group names packaged in [`Swarm`].
#[cfg(feature = "store")]
pub const SWARM_STORE_GROUPS: &[&str] = &[
    ACTOR_LIVENESS_NAME,
    PATH_LOCKS_NAME,
    REVIEW_GATE_NAME,
    WAKE_ROUTER_NAME,
    ATTENTION_CAP_NAME,
    SPARE_QUOTA_NAME,
    CHANNEL_POLICY_NAME,
];

/// Store-scoped convenience bundle registering the OSS multi-agent coordination plugins
/// onto a Store hook `Context` (`name() == "swarm"`), each individually disableable as an atomic
/// `core::Plugin` group (`packages/tasks` is the sole owner of `TaskDag`; `path_locks` is opt-in).
#[cfg(feature = "store")]
#[derive(
    Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct Swarm {
    #[serde(default)]
    pub disabled: Vec<String>,
    #[serde(default)]
    pub actor_liveness: ActorLiveness,
    #[serde(default)]
    pub path_locks: PathLocks,
    #[serde(default)]
    pub review_gate: ReviewGate,
    #[serde(default)]
    pub wake_router: WakeRouter,
    #[serde(default)]
    pub attention_cap: AttentionCap,
    #[serde(default)]
    pub spare_quota: SpareQuota,
    #[serde(default)]
    pub channel_policy: ChannelPolicy,
}

#[cfg(feature = "store")]
impl impromptu_core::state::GraphSchemaProvider for Swarm {
    fn register_graph_schemas(
        &self,
        registry: &mut dyn impromptu_core::state::GraphSchemaSink,
    ) -> Result<(), String> {
        schema::register_swarm_graph_schemas(registry)?;
        waiting::register_waiting_graph_schemas(registry)
    }
}

#[cfg(feature = "store")]
impl Swarm {
    /// Parses `[plugins.swarm]` configuration strictly, rejecting unknown keys or group names.
    pub fn from_config_value(val: &serde_json::Value) -> Result<Self, String> {
        let cfg: Self = if val.is_null() {
            Self::default()
        } else {
            serde_json::from_value(val.clone())
                .map_err(|e| format!("invalid [plugins.swarm] config: {e}"))?
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// Parses `[plugins.swarm]` configuration and binds validated host runtime context (such as
    /// `host.config_path` so [`WakeRouter`] respects `[swarm.task_dispatch].enabled`).
    pub fn from_config_and_host(
        val: &serde_json::Value,
        host: &impromptu_core::plugin::HostContext,
    ) -> Result<Self, String> {
        let mut cfg = Self::from_config_value(val)?;
        cfg.wake_router = cfg.wake_router.with_config_path(host.config_path.clone())?;
        cfg.review_gate = cfg.review_gate.with_config_path(host.config_path.clone())?;
        cfg.spare_quota = cfg.spare_quota.with_config_path(host.config_path.clone())?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        for raw in &self.disabled {
            let name = raw.trim();
            if !SWARM_STORE_GROUPS.contains(&name) {
                return Err(format!(
                    "unknown swarm group '{name}' in disabled list (expected one of: {})",
                    SWARM_STORE_GROUPS.join(", ")
                ));
            }
        }
        self.spare_quota.validate()?;
        Ok(())
    }

    pub fn is_group_enabled(&self, group: &str) -> bool {
        !self.disabled.iter().any(|d| d.trim() == group)
    }
}

/// Standalone `store.commit.after` hook plugin that registers only `swarm.waiting_reconcile`
/// (for local non-distributed Store writers such as a supervised SQLite standing `lead` that do
/// not host `WakeRouter` in-process).
#[cfg(feature = "store")]
#[derive(Debug, Clone, Copy, Default)]
pub struct WaitingReconcile;

#[cfg(feature = "store")]
impl impromptu_core::Plugin for WaitingReconcile {
    fn name(&self) -> &str {
        "waiting_reconcile"
    }

    fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
        use impromptu_core::FuncContractExt as _;
        let waiting_reconcile = impromptu_core::annotate_contract(
            impromptu_core::Func::on(
                "swarm.waiting_reconcile",
                [impromptu_core::state::EVENT_STORE_COMMIT_AFTER],
                |inp: impromptu_core::Input, state: Option<impromptu_core::StateFn>| async move {
                    let Some(sf) = state else {
                        return Ok(impromptu_core::Output::default());
                    };
                    tool_access_wait::append_waiting_reconcile_events(
                        &inp.event.payload,
                        &inp.event.meta,
                        &sf,
                        impromptu_core::Output::default(),
                    )
                    .await
                },
            ),
            "Reconcile waiting:* tags from services request/resolve events, human thread replies, and terminal closes when wake_router is disabled.",
            &[],
            &[
                "node:*",
                "edges?*",
                "tag_entries:*",
                commit_policy::STATE_STORE_MEMBERS_GLOB,
                tool_access_wait::STATE_WAITING_AOD_GLOB,
            ],
            &[tool_access_wait::STATE_WAITING_AOD_GLOB],
            &["store"],
        );
        // Human thread-reply auto-clear also queries active waiting and legacy goal nodes.
        ctx.func(waiting_reconcile.with_contract("", &[], &["nodes?*"], &[], &[]));
        Ok(())
    }
}

#[cfg(feature = "store")]
impl impromptu_core::Plugin for Swarm {
    fn name(&self) -> &str {
        SWARM_NAME
    }

    fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
        self.validate()?;
        let guard = std::sync::Arc::new(edges::swarm_protected_writes_rules());
        ctx.func(
            impromptu_core::annotate_contract(
                impromptu_core::Func::on(
                    SWARM_NAME,
                    [impromptu_core::state::EVENT_STORE_COMMIT_BEFORE],
                    move |inp: impromptu_core::Input, state: Option<impromptu_core::StateFn>| {
                        let guard = std::sync::Arc::clone(&guard);
                        async move {
                            let (caller, ops) =
                                store_util::parse_before_commit(&inp.event.payload)?;
                            let preconditions: Vec<impromptu_core::state::Precondition> =
                                match inp.event.payload.get("preconditions") {
                                    Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                                        format!("invalid store.commit.before preconditions: {e}")
                                    })?,
                                    None => Vec::new(),
                                };
                            store_rules::validate_swarm_protected_writes_async(
                                &guard,
                                &caller,
                                &preconditions,
                                &ops,
                                &inp.event.meta,
                                &state,
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                            for op in &ops {
                                if let impromptu_core::state::CommitOp::PutEdge { kind, .. } = op {
                                    schema::require_canonical_write_edge_kind(kind.as_deref())?;
                                }
                            }
                            reactions::validate_reaction_before_commit(&caller, &ops)
                                .map_err(|e| e.to_string())?;
                            read_markers::validate_read_marker_before_commit(&caller, &ops)
                                .map_err(|e| e.to_string())?;
                            waiting::validate_waiting_before_commit_async(&caller, &ops, &state)
                                .await?;
                            waiting::validate_linked_decision_wait_clear_async(
                                &caller, &ops, &state,
                            )
                            .await
                            .map_err(|e| e.to_string())?;
                            conversation::validate_message_view_before_commit_async(&ops, &state)
                                .await?;
                            chat_digest::validate_message_audience_before_commit_async(
                                &caller,
                                &ops,
                                &state,
                            )
                            .await?;
                            Ok(impromptu_core::Output::default())
                        }
                    },
                )
                .with_priority(impromptu_core::state::PROTECTED_WRITES_PRIORITY),
                "Enforce swarm actor-subject edge, supervisor control-event, and canonical waiting:* tag invariants.",
                &[],
                &["node:*", "tag_entries:*", commit_policy::STATE_STORE_MEMBERS_GLOB],
                &[],
                &["store"],
            )
            .with_meta_field(
                "isolated_edge_kinds",
                serde_json::json!([
                    conversation::EDGE_KIND_FORKED_FROM,
                    edges::EDGE_KIND_CLAIMS,
                    edges::EDGE_KIND_DERIVED_FROM,
                ]),
            ),
        );
        if !(self.is_group_enabled(WAKE_ROUTER_NAME) && self.wake_router.enabled) {
            WaitingReconcile.register(ctx)?;
        }
        let groups: [&dyn impromptu_core::Plugin; 7] = [
            &self.actor_liveness,
            &self.path_locks,
            &self.review_gate,
            &self.wake_router,
            &self.attention_cap,
            &self.spare_quota,
            &self.channel_policy,
        ];
        for g in groups {
            if self.is_group_enabled(g.name()) {
                ctx.install(g)?;
            }
        }
        Ok(())
    }
}

/// Shared typed Store-hook state query & batch projection utilities for downstream store plugins.
#[cfg(feature = "store")]
pub mod store_util {
    use impromptu_core::plugin::{
        CallbackDecl, CallbackMode, EmitMsg, EventParams, HelloParams, PluginPeerSlot, StateView,
    };
    use impromptu_core::rpc::{RpcError, RpcErrorCode};
    use impromptu_core::{
        lock_or_recover, matches_event, BoxFut, Context, Event, Func, Input, Plugin, StateFn,
    };
    use impromptu_core::state::{
        normalize_tags, CommitOp, Edge, Node, StoreEvent, EVENT_STORE_COMMIT_BEFORE,
    };
    use impromptu_core::plugin::{EventHandleResult, PluginBuilder};
    use serde::de::DeserializeOwned;
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, RwLock};

    #[derive(Clone, Debug)]
    pub struct ProjectedNode {
        pub id: String,
        /// `true` when produced by `PutNode { id: None }` (or blank id); rules maintaining exact
        /// node-ID holder sets must reject anonymous nodes instead of recording synthetic keys.
        pub anonymous: bool,
        pub existed: bool,
        pub deleted: bool,
        pub prev_tags: Vec<String>,
        pub tags: Vec<String>,
        pub prev_body: Value,
        pub body: Value,
        pub owner: String,
    }

    impl ProjectedNode {
        pub fn status(&self) -> Option<String> {
            (!self.deleted).then(|| status_of(&self.tags, &self.body)).flatten()
        }

        pub fn prev_status(&self) -> Option<String> {
            self.existed.then(|| status_of(&self.prev_tags, &self.prev_body)).flatten()
        }

        pub fn statuses(&self) -> std::collections::BTreeSet<String> {
            if self.deleted {
                std::collections::BTreeSet::new()
            } else {
                statuses_of(&self.tags, &self.body)
            }
        }

        pub fn prev_statuses(&self) -> std::collections::BTreeSet<String> {
            if self.existed {
                statuses_of(&self.prev_tags, &self.prev_body)
            } else {
                std::collections::BTreeSet::new()
            }
        }

        /// Rejects a commit that leaves more than one distinct `status:*` tag on this node.
        pub fn validate_single_status(&self) -> Result<(), String> {
            if self.deleted {
                return Ok(());
            }
            let sts = status_tags(&self.tags);
            if sts.len() > 1 {
                let joined: Vec<String> = sts.into_iter().map(|s| format!("status:{s}")).collect();
                return Err(format!(
                    "node '{}' cannot carry multiple conflicting status tags [{}]",
                    self.id,
                    joined.join(", ")
                ));
            }
            Ok(())
        }
    }

    pub fn has_tag(tags: &[String], want: &str) -> bool {
        tags.iter().any(|t| t.eq_ignore_ascii_case(want))
    }

    /// Returns all distinct normalized `status:*` tag values on `tags` (without the `"status:"` prefix).
    pub fn status_tags(tags: &[String]) -> std::collections::BTreeSet<String> {
        tags.iter()
            .filter_map(|t| {
                let rest = if t.len() > 7 && t[..7].eq_ignore_ascii_case("status:") {
                    &t[7..]
                } else {
                    return None;
                };
                let clean = rest.trim().to_ascii_lowercase();
                (!clean.is_empty()).then_some(clean)
            })
            .collect()
    }

    /// Returns all effective normalized statuses on `(tags, body)`: all `status:*` tags when any
    /// are present, otherwise `body.status` if non-empty.
    pub fn statuses_of(tags: &[String], body: &Value) -> std::collections::BTreeSet<String> {
        let mut out = status_tags(tags);
        if out.is_empty() {
            if let Some(s) = body
                .get("status")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                out.insert(s);
            }
        }
        out
    }

    /// Resolves normalized status name (without `"status:"` prefix) from node tags or `body.status`.
    pub fn status_of(tags: &[String], body: &Value) -> Option<String> {
        statuses_of(tags, body).into_iter().next()
    }

    /// Injectively encodes `raw` (trimmed) into the valid state-key alphabet `[a-z0-9_-]`:
    /// `[a-z0-9-]` pass through verbatim, every other UTF-8 byte (including `_`, `:`, `.`, `/`,
    /// `+`, and uppercase ASCII) encodes as `_XX` (two uppercase hex digits), and empty encodes as
    /// `"_"` (disjoint from every `_XX` sequence). Distinct inputs never collide.
    pub fn sanitize_state_segment(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return "_".into();
        }
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = String::with_capacity(trimmed.len() + 4);
        for &b in trimmed.as_bytes() {
            if b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' {
                out.push(b as char);
            } else {
                out.push('_');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
        out
    }

    pub fn parse_before_commit(payload: &Value) -> Result<(String, Vec<CommitOp>), String> {
        let caller = payload.get("caller").and_then(Value::as_str).unwrap_or("").to_string();
        let ops: Vec<CommitOp> = match payload.get("ops") {
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid store.commit.before ops: {e}"))?,
            None => Vec::new(),
        };
        Ok((caller, ops))
    }

    pub fn parse_after_event(payload: &Value) -> Option<StoreEvent> {
        serde_json::from_value::<StoreEvent>(payload.clone()).ok()
    }

    pub async fn read_node(sf: &StateFn, id: &str) -> Result<Option<Node>, String> {
        match sf(format!("node:{}", id.trim())).await? {
            None | Some(Value::Null) => Ok(None),
            Some(v) => serde_json::from_value::<Node>(v).map(Some).map_err(|e| e.to_string()),
        }
    }

    pub async fn read_nodes(sf: &StateFn, query: &str) -> Result<Vec<Node>, String> {
        match sf(query.to_string()).await? {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(v) => serde_json::from_value::<Vec<Node>>(v).map_err(|e| e.to_string()),
        }
    }

    pub async fn read_edges(sf: &StateFn, query: &str) -> Result<Vec<Edge>, String> {
        match sf(query.to_string()).await? {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(v) => serde_json::from_value::<Vec<Edge>>(v).map_err(|e| e.to_string()),
        }
    }

    pub async fn read_state_typed<T: DeserializeOwned>(
        sf: &StateFn,
        key: &str,
    ) -> Result<Option<T>, String> {
        match sf(key.to_string()).await? {
            None | Some(Value::Null) => Ok(None),
            Some(v) => serde_json::from_value::<T>(v).map(Some).map_err(|e| e.to_string()),
        }
    }

    /// Projects the pre- and post-batch state of every Node mutated by `ops`.
    pub async fn project_batch_nodes(
        ops: &[CommitOp],
        sf: &StateFn,
    ) -> Result<BTreeMap<String, ProjectedNode>, String> {
        let mut map: BTreeMap<String, ProjectedNode> = BTreeMap::new();
        let mut created_in_batch: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for (idx, op) in ops.iter().enumerate() {
            match op {
                CommitOp::PutNode { id, tags, owner, body } => {
                    let norm = canonicalize_tags(tags);
                    let (key, anonymous) =
                        match id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            Some(eid) => (eid.to_string(), false),
                            None => (format!("__anon_put_{idx}"), true),
                        };
                    let was_created = created_in_batch.contains(&key);
                    let entry = ensure_projected(&mut map, &key, !anonymous, anonymous, sf).await?;
                    let fresh_or_tombstoned = entry.deleted || (!entry.existed && !was_created);
                    entry.deleted = false;
                    entry.tags = norm;
                    entry.body = body.clone();
                    if (fresh_or_tombstoned || entry.owner.is_empty())
                        && owner != impromptu_core::state::OMITTED_ACTOR
                    {
                        entry.owner = owner.clone();
                    }
                    if !entry.existed {
                        created_in_batch.insert(key);
                    }
                }
                CommitOp::PatchNode { id, patch, actor } => {
                    let key = id.trim();
                    if key.is_empty() {
                        continue;
                    }
                    let was_created = created_in_batch.contains(key);
                    let entry = ensure_projected(&mut map, key, true, false, sf).await?;
                    if entry.deleted || (!entry.existed && !was_created) {
                        entry.deleted = false;
                        entry.tags.clear();
                        entry.body = serde_json::json!({});
                        if !actor.is_empty() && actor != impromptu_core::state::OMITTED_ACTOR {
                            entry.owner = actor.clone();
                        }
                        if !entry.existed {
                            created_in_batch.insert(key.to_string());
                        }
                    }
                    let _ = impromptu_core::state::apply_json_merge_patch(&mut entry.body, patch);
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let key = id.trim();
                    if key.is_empty() {
                        continue;
                    }
                    let norm = canonicalize_tags(tags);
                    let entry = ensure_projected(&mut map, key, true, false, sf).await?;
                    if !entry.deleted {
                        entry.tags.extend(norm);
                        entry.tags.sort();
                        entry.tags.dedup();
                    }
                }
                CommitOp::RemoveTags { id, tags, .. } => {
                    let key = id.trim();
                    if key.is_empty() {
                        continue;
                    }
                    let norm = canonicalize_tags(tags);
                    let entry = ensure_projected(&mut map, key, true, false, sf).await?;
                    if !entry.deleted {
                        entry.tags.retain(|t| !norm.contains(t));
                    }
                }
                CommitOp::DeleteNode { id, .. } => {
                    let key = id.trim();
                    if key.is_empty() {
                        continue;
                    }
                    created_in_batch.remove(key);
                    let entry = ensure_projected(&mut map, key, true, false, sf).await?;
                    entry.deleted = true;
                    entry.tags.clear();
                }
                _ => {}
            }
        }
        Ok(map)
    }

    fn canonicalize_tags(tags: &[String]) -> Vec<String> {
        let mut out = normalize_tags(tags).unwrap_or_else(|_| {
            tags.iter().map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()).collect()
        });
        out.sort();
        out.dedup();
        out
    }

    async fn ensure_projected<'a>(
        map: &'a mut BTreeMap<String, ProjectedNode>,
        id: &str,
        fetch: bool,
        anonymous: bool,
        sf: &StateFn,
    ) -> Result<&'a mut ProjectedNode, String> {
        if !map.contains_key(id) {
            let existing =
                if fetch { read_node(sf, id).await?.filter(|n| !n.deleted) } else { None };
            let proj = match existing {
                Some(n) => {
                    let prev_tags = canonicalize_tags(&n.tags);
                    ProjectedNode {
                        id: id.to_string(),
                        anonymous: false,
                        existed: true,
                        deleted: false,
                        tags: prev_tags.clone(),
                        prev_tags,
                        prev_body: n.body.clone(),
                        body: n.body,
                        owner: n.owner,
                    }
                }
                None => ProjectedNode {
                    id: id.to_string(),
                    anonymous,
                    existed: false,
                    deleted: false,
                    prev_tags: Vec::new(),
                    tags: Vec::new(),
                    prev_body: Value::Null,
                    body: Value::Null,
                    owner: String::new(),
                },
            };
            map.insert(id.to_string(), proj);
        }
        Ok(map.get_mut(id).expect("inserted"))
    }

    /// Builds a JSON-RPC OOP store-scope [`PluginBuilder`] hosting any `core::Plugin` assembled
    /// from the validated `HelloParams::config` payload (with zero direct database access).
    fn merge_store_group_configs(
        base: &Value,
        group_configs: &std::collections::BTreeMap<
            String,
            impromptu_core::plugin::GroupConfigEntry,
        >,
    ) -> Value {
        if group_configs.is_empty() {
            return base.clone();
        }
        let mut obj = base.as_object().cloned().unwrap_or_default();
        let mut disabled: Vec<String> = obj
            .get("disabled")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        for (group, entry) in group_configs {
            if entry.enabled {
                disabled.retain(|d| !d.trim().eq_ignore_ascii_case(group));
                if group.eq_ignore_ascii_case(crate::PATH_LOCKS_NAME) {
                    let mut group_obj = entry.config.as_object().cloned().unwrap_or_default();
                    group_obj.entry("enabled").or_insert(Value::Bool(true));
                    obj.insert(group.clone(), Value::Object(group_obj));
                } else if !entry.config.is_null()
                    && !entry.config.as_object().is_some_and(serde_json::Map::is_empty)
                {
                    obj.insert(group.clone(), entry.config.clone());
                }
            } else {
                if !disabled.iter().any(|d| d.trim().eq_ignore_ascii_case(group)) {
                    disabled.push(group.clone());
                }
                if !entry.config.is_null()
                    && !entry.config.as_object().is_some_and(serde_json::Map::is_empty)
                {
                    obj.insert(group.clone(), entry.config.clone());
                }
            }
        }
        obj.insert(
            "disabled".to_string(),
            Value::Array(disabled.into_iter().map(Value::String).collect()),
        );
        Value::Object(obj)
    }

    pub fn build_oop_store_plugin<P, F>(
        name: &'static str,
        version: &'static str,
        consumed_events: &[&str],
        from_config: F,
    ) -> PluginBuilder
    where
        P: Plugin + 'static,
        F: Fn(&Value) -> Result<P, String> + Send + Sync + 'static,
    {
        build_oop_store_plugin_with_host(name, version, consumed_events, move |cfg, _host| {
            from_config(cfg)
        })
    }

    pub fn build_oop_store_plugin_with_host<P, F>(
        name: &'static str,
        version: &'static str,
        consumed_events: &[&str],
        from_config: F,
    ) -> PluginBuilder
    where
        P: Plugin + 'static,
        F: Fn(&Value, &impromptu_core::plugin::HostContext) -> Result<P, String>
            + Send
            + Sync
            + 'static,
    {
        let from_config = Arc::new(from_config);
        let funcs: Arc<RwLock<Vec<Arc<Func>>>> = Arc::new(RwLock::new(Vec::new()));
        let host_state: Arc<RwLock<impromptu_core::plugin::HostContext>> =
            Arc::new(RwLock::new(impromptu_core::plugin::HostContext::default()));
        let slot = PluginPeerSlot::new();
        let funcs_hello = Arc::clone(&funcs);
        let funcs_reload = Arc::clone(&funcs);
        let funcs_ev = Arc::clone(&funcs);
        let host_hello = Arc::clone(&host_state);
        let host_reload = Arc::clone(&host_state);
        let from_hello = Arc::clone(&from_config);
        let from_reload = Arc::clone(&from_config);
        let slot_ev = slot.clone();
        let cbs: Vec<CallbackDecl> = consumed_events
            .iter()
            .map(|pat| CallbackDecl {
                pattern: (*pat).to_string(),
                mode: CallbackMode::Blocking,
                state: StateView::Full,
                include_state: true,
                ..CallbackDecl::default()
            })
            .collect();
        let cbs_reload = cbs.clone();

        let rebuild_funcs = |merged: &Value,
                             host: &impromptu_core::plugin::HostContext,
                             factory: &Arc<F>,
                             target: &Arc<RwLock<Vec<Arc<Func>>>>|
         -> Result<Vec<String>, RpcError> {
            let plugin =
                factory(merged, host).map_err(|m| RpcError::new(RpcErrorCode::InvalidParams, m))?;
            let mut ctx = Context::new();
            plugin.register(&mut ctx).map_err(|m| RpcError::new(RpcErrorCode::InvalidParams, m))?;
            let active_groups: Vec<String> = ctx.funcs.iter().map(|f| f.name.clone()).collect();
            let mut ordered: Vec<(i32, usize, Arc<Func>)> = ctx
                .funcs
                .into_iter()
                .enumerate()
                .map(|(i, f)| (f.priority, i, Arc::new(f)))
                .collect();
            ordered.sort_by_key(|(p, i, _)| (*p, *i));
            *target.write().unwrap_or_else(|e| e.into_inner()) =
                ordered.into_iter().map(|(_, _, f)| f).collect();
            Ok(active_groups)
        };

        PluginBuilder::new(name)
            .version(version)
            .with_slot(slot)
            .callbacks(cbs)
            .on_hello(move |hello: HelloParams, _reply, _slot| {
                let merged = merge_store_group_configs(&hello.config, &hello.group_configs);
                let _ = rebuild_funcs(&merged, &hello.host, &from_hello, &funcs_hello)?;
                *host_hello.write().unwrap_or_else(|e| e.into_inner()) = hello.host;
                Ok(())
            })
            .on_config_reload(move |params: impromptu_core::plugin::ConfigReloadParams| {
                let funcs_reload = Arc::clone(&funcs_reload);
                let host_reload = Arc::clone(&host_reload);
                let from_reload = Arc::clone(&from_reload);
                let cbs_reload = cbs_reload.clone();
                async move {
                    let merged = merge_store_group_configs(&params.config, &params.group_configs);
                    let host = host_reload.read().unwrap_or_else(|e| e.into_inner()).clone();
                    let active_groups = rebuild_funcs(&merged, &host, &from_reload, &funcs_reload)?;
                    let events = if active_groups.is_empty() { Vec::new() } else { cbs_reload };
                    Ok(impromptu_core::plugin::ConfigReloadResult {
                        ok: true,
                        active_groups,
                        tools: Vec::new(),
                        events,
                    })
                }
            })
            .on_event_handle(move |params: EventParams| {
                let funcs = Arc::clone(&funcs_ev);
                let peer = slot_ev.clone();
                async move { handle_oop_store_event(funcs, peer, params).await }
            })
    }

    async fn handle_oop_store_event(
        funcs: Arc<RwLock<Vec<Arc<Func>>>>,
        peer: PluginPeerSlot,
        params: EventParams,
    ) -> Result<EventHandleResult, RpcError> {
        let matched: Vec<Arc<Func>> = funcs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|f| matches_event(&f.on, &params.kind))
            .cloned()
            .collect();
        if matched.is_empty() {
            return Ok(EventHandleResult::default());
        }
        let overlay: Arc<Mutex<BTreeMap<String, Option<Value>>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let overlay_sf = Arc::clone(&overlay);
        let state_fn: StateFn =
            Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
                if let Some(staged) = lock_or_recover(&overlay_sf).get(&key).cloned() {
                    return Box::pin(async move { Ok(staged) });
                }
                let peer = peer.clone();
                Box::pin(async move { peer.state_get(&key).await.map_err(|e| e.to_string()) })
            });

        let mut merged_patch: BTreeMap<String, Option<Value>> = BTreeMap::new();
        let mut merged_emit: Vec<EmitMsg> = Vec::new();
        let forwarded_meta = if params.kind == EVENT_STORE_COMMIT_BEFORE {
            params.payload.get("meta").cloned()
        } else {
            None
        };
        let mut ev = Event::new(params.kind, params.payload);
        if let Some(meta) = forwarded_meta {
            ev = ev.with_meta(meta);
        }
        for f in matched {
            let out = f
                .invoke(Input::new(&f.name, ev.clone(), params.turn), Some(state_fn.clone()))
                .await
                .map_err(|m| RpcError::new(RpcErrorCode::InvalidRequest, m))?;
            if !out.state_patch.is_empty() {
                let mut ov = lock_or_recover(&overlay);
                for (k, v) in out.state_patch {
                    ov.insert(k.clone(), v.clone());
                    merged_patch.insert(k, v);
                }
            }
            for em in out.emit {
                let targets: Vec<String> = em
                    .meta
                    .get("targets")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                merged_emit.push(EmitMsg {
                    kind: em.kind,
                    payload: em.payload,
                    parts: Vec::new(),
                    priority: em.priority,
                    targets,
                });
            }
        }
        Ok(EventHandleResult { state_patch: merged_patch, emit: merged_emit, ..Default::default() })
    }
}
