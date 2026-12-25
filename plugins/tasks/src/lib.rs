//! Self-contained, Store-backed Tasks plugin (`tasks`, `task_dag`, `task_organize`,
//! `task_freshness`, plus `badge` evaluator) and `impromptu-tasks` OOP binary
//! (`specs/tasks.md`).

pub mod badge;
pub mod blocker;
pub mod config;
pub mod dag;
pub mod engine;
pub mod migrate;
pub mod organize;
pub mod projection;
pub mod pulse;
pub mod query;
pub mod review;
pub mod schema;
pub mod tools;
pub mod types;

/// Compile-time embedded `/plugin-assets/tasks/<sha16>/*` bundle for standalone `imp` binaries.
pub const EMBEDDED_UI_ASSETS: &[(&str, &[u8])] = &[
    ("plugin.toml", include_bytes!("../plugin.toml")),
    ("ui/dist/index.js", include_bytes!("../ui/dist/index.js")),
    ("ui/dist/tasks_model.js", include_bytes!("../ui/dist/tasks_model.js")),
    ("ui/dist/tasks_offline.js", include_bytes!("../ui/dist/tasks_offline.js")),
    ("ui/dist/tasks_pipeline.js", include_bytes!("../ui/dist/tasks_pipeline.js")),
    ("ui/dist/tasks_views.js", include_bytes!("../ui/dist/tasks_views.js")),
    ("ui/dist/tasks_board.js", include_bytes!("../ui/dist/tasks_board.js")),
    ("ui/dist/tasks_detail.js", include_bytes!("../ui/dist/tasks_detail.js")),
    ("ui/tasks.css", include_bytes!("../ui/tasks.css")),
];

/// Returns compile-time embedded v2 UI assets for `plugins/tasks`.
pub const fn embedded_ui_assets() -> &'static [(&'static str, &'static [u8])] {
    EMBEDDED_UI_ASSETS
}

pub use badge::{
    badge_aria_label, evaluate_badge, evaluate_badge_from_nodes, evaluate_summary,
    evaluate_summary_with_cap, format_nav_badge_count, load_active_tasks, load_all_tasks,
    load_nodes_by_tag_bounded, load_nodes_by_tag_paginated, load_nodes_by_tag_paginated_with_limit,
    load_pending_proposals, snapshot_nodes_map,
    TaskBadgeSummary, TaskSummary, ACTIVE_TASK_EXCLUDE_TAGS, DEFAULT_SUMMARY_SCAN_CAP,
    NODE_TAG_PAGE_LIMIT,
};
pub use blocker::{
    collect_unresolved_dep_refs, format_blocked_by_tasks, format_tasks_blocked,
    resolve_blocker_for_node, resolve_blocker_for_view, resolve_task_blocker,
    strip_raw_blocker_errors, summarize_error_line, BlockerCategory, BlockerDepRef, BlockerInput,
    BlockerWaitRef, TaskBlocker, MAX_BLOCKER_DETAIL_CHARS, MAX_BLOCKER_SUMMARY_CHARS,
};
pub use pulse::{
    build_pulse_signal_event, collect_tasks_for_pulse, decision_pulse_signal_for_node,
    proposal_pulse_signal, stale_pulse_signal_for_node, DEFAULT_PULSE_STALE_AFTER_MS,
};
pub use config::{
    resolve_group_flags, BadgePreset, BadgeScope, BadgeTone, TaskBadgeConfig, TaskDefaultTab,
    TaskFreshnessConfig, TaskOrganizeConfig, TaskSlaConfig, TasksConfig, TasksGroupFlags,
    OrganizeMode, DEFAULT_SLA_APPROVED_MS, DEFAULT_SLA_DEFER_MS, DEFAULT_SLA_EXTERNAL_MS,
    DEFAULT_SLA_IN_PROGRESS_MS, DEFAULT_SLA_IN_REVIEW_MS, DEFAULT_SLA_PEEL_THRESHOLD,
};
pub use projection::{
    build_origin_entry, build_prereq_entry, build_proposal_row, classify_auto_handling,
    classify_task_attention, completed_at_ms_of, count_done_windows, deferred_until_ms_of,
    extract_task_areas, file_scopes_of, is_cancelled_task, is_parked_task, is_snoozed,
    last_progress_ms_of, partition_auto_handled_tasks, project_task_change, project_task_review,
    project_workstreams, snippet_chars, stage_entered_ms_of,
    AttentionInput, AttentionReason, AutoHandlingKind, ChildOfEdge, CriticalBlockerView,
    MergeTrainBatch, MergeTrainSummary, NeedsYouCounts, StageCounts, StallActorState, StallKind,
    TaskAttention, TaskAutoHandling, TaskAutomationState, TaskChangeView, TaskDiffStat,
    TaskEdgeGraph, TaskEdgesView, TaskReviewView, TaskStallInfo, TaskTriageContext,
    TaskTriageFinding, TaskTriageItem, TaskTriageLink, TaskTriageRelatedTask, TaskWaitSignals,
    WorkstreamKind, WorkstreamOriginThread, WorkstreamView, DEFAULT_MAX_RETRY_FAILURES,
    DONE_WINDOW_24H_MS, DONE_WINDOW_30M_MS,
};
pub use dag::{
    compute_container_status, compute_task_readiness, format_commit_err,
    validate_added_depends_on_in_store, TaskDag,
};
pub use review::{
    check_not_self_approver, defect_rollup_node_id, review_defect_rollup, review_task_in_store,
    DefectClass, DefectRollup, DefectRollupQuery, TaskReviewReq, TaskReviewResp,
    DEFAULT_REQUIRED_APPROVALS,
    DEFAULT_SHIFT_LEFT_THRESHOLD, DEFAULT_SHIFT_LEFT_WINDOW_MS, DEFECT_ROLLUP_NODE_PREFIX,
    EVENT_REVIEW_DEFECT_RECORDED, EVENT_REVIEW_SHIFT_LEFT, MAX_REVIEW_COMMENT_CHARS,
    TAG_DEFECT_ROLLUP, TAG_PREFIX_DEFECT,
};
pub use schema::{
    canonical_staffing_actor, configure_tasks_store, register_tasks_graph_schemas,
    register_tasks_schemas_on_store, resolve_task_actor_handle, review_node_kind, task_node_kind,
    task_proposal_node_kind, AboutEdge, ApprovesEdge, AssignedToEdge, BlocksEdge, ClaimsEdge,
    DependsOnEdge, DerivedFromEdge, RelatesToEdge, RequestsChangesEdge, ReviewByEdge,
    ReviewGraphNode, ReviewVerdict, SubtaskOfEdge, SupersededByEdge, TaskGraphNode,
    TaskProposalGraphNode, TasksSchemaProvider, WorkingOnEdge,
};
pub use engine::{
    allocate_task_id_and_seq_op_in_store, bind_discussion_thread_in_store,
    bind_reply_discussion_thread_in_store, bootstrap_legacy_seq_max_in_store, create_task_in_store,
    decide_task_in_store, get_live_task_node_in_store, hydrate_superseded_by_in_store,
    link_task_in_store, node_to_task, now_unix_ms, plan_create_in_store, plan_update_in_store,
    prepare_task_nudge_in_store, record_task_nudge_in_store, update_task_in_store,
    upsert_task_seq_if_higher_op_in_store, RecordTaskNudge, TaskEngine, TaskFreshness,
    TaskNudgeError, TaskNudgePreflight, TaskNudgeReady, TaskUpdatePlan,
};
pub use migrate::TaskMigrator;
pub use organize::{
    TaskOrganize, TaskOrganizeApplier, TaskOrganizePlanner, TaskOrganizeResp, OrganizeCluster,
    OrganizePlan,
};
pub use tools::{
    build_plugin_from_slot, build_task_tools, find_tasks_bin, plugin_builder, run_migrate_cli,
    run_plugin_io, run_plugin_io_with_env, run_stdio_plugin, tasks_plugin_methods, TaskStoreSlot,
    Tasks, TasksTools,
};
pub use types::{
    blocked_kind_of, build_dag_epoch_bump, build_seq_put_op, clean_multiline, clean_single_line,
    dependency_pair, extract_task_id_refs, has_open_decision, has_tag, is_container_node,
    is_dependency_edge_kind, is_managed_task_tag, is_sibling_node_kind_tag, is_task_node,
    model_to_wl_tag, parse_node_handle,
    parse_task_seq, read_dag_epoch_state, read_seq_state, set_opt_json, status_of_node,
    status_of_raw, status_tags_in, strip_managed_caller_tags, validate_acceptance,
    validate_priority, validate_reason_task_deps, validate_steps, validate_task_id, BlockedKind,
    BlockingDep,
    BlockingDepState, DecisionKind, FrontierSummary, TaskCreateReq, TaskCreateResp,
    TaskDecideAction, TaskDecideReq, TaskDecideResp, TaskDecision, TaskDecisionRecord, TaskGetReq,
    TaskGetResp, TaskGrouping, TaskLinkReq, TaskLinkResp, TaskListReq, TaskListResp, TaskListView,
    TaskMigrateConflict, TaskMigrateReq, TaskMigrateResp, TaskOrganizeAction, TaskOrganizeReq,
    TaskReadiness, TaskReadinessReq, TaskResolution, TaskRollup, TaskStatus, TaskUpdateReq,
    TaskUpdateResp, TaskView, ParentLock,
    EDGE_KIND_ABOUT, EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_BLOCKS,
    EDGE_KIND_CHILD_OF, EDGE_KIND_CLAIMS, EDGE_KIND_DEPENDS_ON, EDGE_KIND_DERIVED_FROM,
    EDGE_KIND_RELATES_TO, EDGE_KIND_REPLIES_TO, EDGE_KIND_REQUESTS_CHANGES, EDGE_KIND_REVIEW_BY,
    EDGE_KIND_STEP_OF, EDGE_KIND_SUBTASK_OF, EDGE_KIND_SUPERSEDED_BY, EDGE_KIND_WORKING_ON,
    EVENT_CRON_TICK, EVENT_TASK_APPROVED, EVENT_TASK_CREATED, EVENT_TASK_DECIDED, EVENT_TASK_DONE,
    EVENT_TASK_FORCE_OVERRIDE, EVENT_TASK_GROUPED, EVENT_TASK_NEEDS_DECISION,
    EVENT_TASK_PROPOSAL_CREATED,
    EVENT_TASK_REOPENED, EVENT_TASK_REVIEWED, EVENT_TASK_UNBLOCKED, EVENT_TASK_UPDATED,
    EVENT_TRACE_TASK_NUDGE,
    EVENT_PULSE_COLLECTED, EVENT_PULSE_SIGNAL, METHOD_TASKS_MIGRATE, PULSE_COLLECT_TASKS,
    TASKS_BIN_NAME, TASKS_DAG_EPOCH_NODE_ID, TASKS_MIGRATION_V1_NODE_ID, TASKS_PLUGIN_TOML,
    TASKS_SEQ_NODE_ID, TASK_DAG_NAME, TASK_FRESHNESS_NAME, TASK_ORGANIZE_NAME, TASK_PULSE_NAME,
    MAX_ACTIVE_FORM_CHARS, MAX_DECISION_HISTORY,
    MAX_FRONTIER_ITEMS, MAX_TASK_DEPTH, MAX_TASK_STEPS, MAX_TASK_STEP_CHARS,
    MAX_TASK_SUMMARY_CHARS, MAX_TASK_TITLE_CHARS, MAX_GROUPING_EXCLUSIONS, MAX_NODE_ID_BYTES,
    PLUGIN_NAME, PLUGIN_VERSION, SELF_CLAIM_GRACE_MS, STALLED_OWNER_STEAL_MS, TAG_AUTO_GROUPED,
    TAG_BRANCH, TAG_CANCELLED,
    TAG_CIRCUIT_OPEN, TAG_TASK, TAG_TASK_ACTIVITY, TAG_TASK_CONTAINER, TAG_TASK_PROPOSAL,
    TAG_MANUAL, TAG_MESSAGE, TAG_PARKED, TAG_PREFIX_AREA, TAG_PREFIX_CHANNEL, TAG_PREFIX_GOAL,
    TAG_PREFIX_PRIORITY, TAG_PREFIX_STATUS, TAG_PREFIX_WL, TAG_PREFIX_WL_MODEL,
    TAG_REVIEW, TAG_STATE, TAG_SUPERSEDED, TAG_TRIAGE,
};
