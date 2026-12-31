//! Opt-in Chief of Staff (`packages/cos`, `protocol:cos@1`) package contracts,
//! pure `cos.toml` sidecar parser, reducible-graph dominator validator,
//! unified trigger envelope, zero-LLM ingress pipeline, catalog reconciler,
//! and managed-trigger pause sweep.
//!
//! Depends strictly on `impromptu_core` among workspace crates (zero sibling
//! package dependencies; Store access is injected via `StoreBackend`).

pub mod catalog;
pub mod contributor;
pub mod control;
pub mod event;
pub mod graph;
pub mod ingress;
pub mod loop_sm;
pub mod manifest;
pub mod projection;
pub mod pump;
pub mod reactions;
pub mod tables;

use impromptu_core::pkg::MAX_PACKAGE_MANIFEST_BYTES;
use impromptu_core::state::{
    EdgeKind, EdgeSchema, NodeKind, NodeSchema, DEFAULT_LEASE_TTL_MS, OP_DEDUPE_MAX_ROWS,
    OP_DEDUPE_TTL_MS,
};
use serde::{Deserialize, Serialize};
use std::fmt;

pub use catalog::{
    approve_manifest_upgrade, compute_manifest_upgrade_diff, cos_scope_policy_node_id,
    is_cos_scope_paused, read_cos_scope_policy, reconcile_catalog,
    reconcile_catalog_with_discovery, sweep_managed_triggers, ApproveManifestUpgradeReport,
    ApproveManifestUpgradeReq, CatalogStatus, ContributorSource, CosManagedTriggerMeta,
    CosManifestUpgradeDiff, CosScopePolicy, CosScopePolicySnapshot, CosSweepState,
    ReconcileDiagnostic, ReconcileReport, SweepReport, TriggerSleepReason, UpgradeBlockReason,
};
pub use contributor::{
    cos_contributor_methods, discover_contributor_via_rpc, discover_contributors_with,
    is_allowed_contributor_slot, probe_contributor_via_rpc, validate_dynamic_contributor_source,
    validate_dynamic_list_defs_response, validate_probe_request, validate_probe_response,
    ContributorDiscoveryReport, CosContributorListDefsReq, CosContributorListDefsResp,
    CosContributorProbeReq, CosContributorProbeResp, DiscoveredContributor,
    DynamicContributorSource, COS_CONTRIBUTOR_CAPABILITY, COS_CONTRIBUTOR_CONTRACT,
    COS_CONTRIBUTOR_CONTRACT_VERSION, DEFAULT_CONTRIBUTOR_RPC_TIMEOUT_MS,
    MAX_CONTRIBUTOR_PROBE_BYTES, MAX_CONTRIBUTOR_RPC_TIMEOUT_MS,
    METHOD_COS_CONTRIBUTOR_LIST_DEFS, METHOD_COS_CONTRIBUTOR_PROBE,
};
pub use control::{
    handle_cos_commitment_update, handle_cos_commitment_update_with_wait_tag_filter,
    handle_cos_control, handle_cos_control_with_wait_tag_filter, register_cos_command_handlers,
    register_cos_command_handlers_with_wait_tag_filter, CosCommitmentUpdateCommandHandler,
    CosCommitmentUpdateReq, CosControlAction, CosControlCommandHandler, CosControlReq,
    CosControlResp, ProofReceipt, UndoHint, WaitTagPredicate,
};
pub use event::{
    derive_client_op_id, derive_coalesce_pk, derive_dedupe_hash, derive_dedupe_pk,
    derive_reaction_pk, derive_watermark_pk, normalize_store_event, resolve_scope_from_node,
    CausationMeta, CosTriggerEnvelope, NormalizeContext, TriggerTier,
};
pub use graph::{validate_loop_graph, EdgeClass, ValidatedLoopGraph};
pub use ingress::{
    evaluate_pre_filter, AttentionCapConfig, BufferReason, CoalescedWake, CosIngress,
    CosIngressConfig, CosPreFilter, DeferredBucket, DropReason, FlagDecision, FlagRequest,
    FlushOpts, FlushReport, IngressOutcome, IngressRoute,
};
pub use loop_sm::{
    build_draft_command_params, derive_draft_client_op_id, derive_draft_command_id,
    derive_draft_id, derive_draft_inbox_id, derive_timer_id, evaluate_edge_step,
    evaluate_transition, loop_run_id, pump_lease_id, reserve_agent_child_budget, run_lease_id,
    settle_agent_child_budget, validate_agent_step_tools, ChildBudgetRequest, CosAgentToolPolicy,
    CosDraft, CosLoopRun, DraftDecision, EventMatcher, HumanPreviewSpec, LoopOutcome,
    LoopRunStatus, LoopTransition, PendingHuman, PendingWait, RunRuntimeState, StagedDraftPlan,
    StepError, StepFailureKind, StepOutput, StepUsage, TransitionContext, TransitionDecision,
    TransitionRejection,
};
pub use manifest::{
    discovery_status_for_ring, is_valid_cos_id, parse_and_validate_cos_manifest,
    parse_cos_manifest_str, read_and_validate_cos_manifest, validate_cos_manifest, ActingMode,
    ActuateDraftStep, AgentContextMode, AgentStep, CosManifest, DiscoveryStatus, ListenerKind,
    LoopBudget, LoopCardinality, LoopDef, LoopStep, PredicateScalar, ProbeStep, StagePolicy,
    TriggerDef, ValidatedCosManifest, WaitStep,
};
pub use projection::{
    project_cockpit, resolve_node_envelope_scope, AttentionReason, CockpitAttentionItem,
    CockpitBindingItem, CockpitCommitmentItem, CockpitDraftItem, CockpitLoopDefItem,
    CockpitLoopRunItem, CockpitQueryOpts, CockpitScopeStatus, CockpitTriggerItem,
    CosCockpitProjection, CosCommitment,
};
pub use pump::{
    is_maintenance_draining, ActuateDraftRequest, ActuateOutput, AgentStepRequest,
    ClaimedLease, ClaimedStep, CosLoopEngine, CosProtocol, CosProtocolConfig, CosPumpConfig,
    CosPumpHandle, CosPumpWaker, CosStepExecutor, DeferredStepExecutor, ProbeStepRequest,
    PumpTickReport, ScopeSyncReport, StartRunRequest, StepCommitOutcome, WakeDeliveryOutcome,
};
pub use reactions::{
    derive_preference_proposal_id, endorse_preference_proposal, list_proposed_preferences,
    record_reaction, reject_preference_proposal, stage_preference_proposal, EndorsePreferenceReq,
    PreferenceDecisionOutcome, PreferenceProposal, PreferenceProposalStatus, ReactionKind,
    ReactionOrigin, ReactionOutcome, RecordReactionReq, RejectPreferenceReq, StagePreferenceReq,
    FORBIDDEN_STAGED_PREFERENCE_TAGS,
};
pub use tables::{
    cos_budget_ledger_spec, cos_coalesce_spec, cos_dedupe_spec, cos_reactions_spec,
    cos_table_specs, cos_timers_spec, cos_watermarks_spec, ensure_cos_tables, CoalescedItem,
    CosBudgetLedgerRow, CosTimer, CosTimerSpec, CosTimerStore, CosWatermark, TimerKind,
    TimerStatus,
};

/// Canonical package namespace for `packages/cos`.
pub const COS_NAMESPACE: &str = "cos";
/// Canonical sidecar filename placed beside a contributor's `package.toml` or `plugin.toml`.
pub const COS_MANIFEST_FILE: &str = "cos.toml";
/// Supported `cos.toml` `schema_version`.
pub const COS_MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Maximum raw byte size of a `cos.toml` sidecar (64 KiB, matching `package.toml`).
pub const MAX_COS_MANIFEST_BYTES: usize = MAX_PACKAGE_MANIFEST_BYTES;
/// Fail-closed error code returned for `TrustRing::Ring3b` or symlinked `cos.toml` sidecars.
pub const E_TAINT_BLOCKED: &str = "E_TAINT_BLOCKED";

/// Dotted Store `NodeKind` identifiers owned by `packages/cos`.
pub const NODE_KIND_LOOP_DEF: &str = "cos.loop_def";
pub const NODE_KIND_TRIGGER_DEF: &str = "cos.trigger_def";
pub const NODE_KIND_LOOP_BINDING: &str = "cos.loop_binding";
pub const NODE_KIND_LOOP_RUN: &str = "cos.loop_run";
pub const NODE_KIND_COMMITMENT: &str = "cos.commitment";
pub const NODE_KIND_DRAFT: &str = "cos.draft";

/// Canonical Store node ID prefixes matching `protocol/policy.overlay.json`.
pub const ID_PREFIX_LOOP_DEF: &str = "cos:loop_def:";
pub const ID_PREFIX_TRIGGER_DEF: &str = "cos:trigger_def:";
pub const ID_PREFIX_LOOP_BINDING: &str = "cos:binding:";
pub const ID_PREFIX_LOOP_RUN: &str = "cos:run:";
pub const ID_PREFIX_COMMITMENT: &str = "cos:commit:";
pub const ID_PREFIX_DRAFT: &str = "cos:draft:";

/// All `(node_kind, id_prefix)` pairs pinned by `protocol/policy.overlay.json`.
pub const COS_NODE_KINDS: &[(&str, &str)] = &[
    (NODE_KIND_LOOP_DEF, ID_PREFIX_LOOP_DEF),
    (NODE_KIND_TRIGGER_DEF, ID_PREFIX_TRIGGER_DEF),
    (NODE_KIND_LOOP_BINDING, ID_PREFIX_LOOP_BINDING),
    (NODE_KIND_LOOP_RUN, ID_PREFIX_LOOP_RUN),
    (NODE_KIND_COMMITMENT, ID_PREFIX_COMMITMENT),
    (NODE_KIND_DRAFT, ID_PREFIX_DRAFT),
];

/// Dotted Store `EdgeKind` identifiers owned by `packages/cos`.
pub const EDGE_KIND_BINDS_LOOP: &str = "cos.binds_loop";
pub const EDGE_KIND_USES_TRIGGER: &str = "cos.uses_trigger";
pub const EDGE_KIND_OWNS_TRIGGER: &str = "cos.owns_trigger";
pub const EDGE_KIND_TRACKS_COMMITMENT: &str = "cos.tracks_commitment";
pub const EDGE_KIND_STAGED_DRAFT: &str = "cos.staged_draft";
pub const EDGE_KIND_INSTANCE_OF: &str = "cos.instance_of";

/// All dotted `cos.*` edge kinds registered by `protocol/policy.overlay.json`.
pub const COS_EDGE_KINDS: &[&str] = &[
    EDGE_KIND_BINDS_LOOP,
    EDGE_KIND_USES_TRIGGER,
    EDGE_KIND_OWNS_TRIGGER,
    EDGE_KIND_TRACKS_COMMITMENT,
    EDGE_KIND_STAGED_DRAFT,
    EDGE_KIND_INSTANCE_OF,
];

/// Allowed `status:` tag values on `cos.loop_run`.
pub const LOOP_RUN_STATUSES: &[&str] = &[
    "ready",
    "running",
    "sleeping",
    "waiting_event",
    "paused_human",
    "paused",
    "circuit_open",
    "done",
];

/// Pure terminal structured-output tool used by `agent` steps.
pub const COS_STEP_RETURN_TOOL: &str = "cos_step_return";

/// Tools unconditionally forbidden inside unattended `agent` step `allowed_tools`.
pub const DENIED_AGENT_STEP_TOOLS: &[&str] = &[
    "run_shell_command",
    "cron_trigger_upsert",
    "edit_file",
    "node_delete",
    "edge_delete",
];

/// Maximum number of `[[triggers]]` entries in one `cos.toml`.
pub const MAX_TRIGGERS_PER_MANIFEST: usize = 64;
/// Maximum number of `[[loops]]` entries in one `cos.toml`.
pub const MAX_LOOPS_PER_MANIFEST: usize = 32;
/// Maximum number of `[[loops.steps]]` entries in one loop (`1..=16`).
pub const MAX_STEPS_PER_LOOP: usize = 16;
/// Maximum natural-loop nesting depth in a reducible loop graph.
pub const MAX_LOOP_NESTING_DEPTH: usize = 2;
/// Maximum byte length of a `cos` trigger, loop, or step identifier (`^[a-z][a-z0-9_]{0,31}$`).
pub const MAX_ID_LEN: usize = 32;
/// Hard cap on `max_iterations` (`1..=1000`).
pub const MAX_ITERATIONS_CAP: u32 = 1_000;
/// Hard cap on standing `max_iterations_per_burst` (`1..=100`).
pub const MAX_ITERATIONS_PER_BURST_CAP: u32 = 100;
/// Hard cap on standing rolling-window `max_iterations_per_24h` (`1..=1440`).
pub const MAX_ITERATIONS_PER_24H_CAP: u32 = 1_440;
/// Default `max_steps_per_iter`.
pub const DEFAULT_MAX_STEPS_PER_ITER: u32 = 8;
/// Hard cap on `max_steps_per_iter` (`1..=64`).
pub const MAX_STEPS_PER_ITER_CAP: u32 = 64;
/// Minimum allowed back-edge cooldown floor (10 s).
pub const MIN_COOLDOWN_FLOOR_MS: u64 = 10_000;
/// Default back-edge cooldown (60 s).
pub const DEFAULT_MIN_COOLDOWN_MS: u64 = 60_000;
/// Minimum cooldown required for a standing loop without `allow_done` or a `wait` step (60 s).
pub const STANDING_MIN_COOLDOWN_MS: u64 = 60_000;
/// Maximum duration (365 days in milliseconds) for timeouts, cooldowns, and budget TTLs.
pub const MAX_DURATION_MS: u64 = 365 * 24 * 3_600_000;
/// Maximum `LoopBudget.ttl_ms` (365 days in milliseconds).
pub const MAX_BUDGET_TTL_MS: i64 = MAX_DURATION_MS as i64;
/// Maximum `LoopBudget.max_depth`.
pub const MAX_BUDGET_DEPTH: i64 = 8;
/// Default and hard-cap causal `max_event_hops` (`1..=4`).
pub const DEFAULT_MAX_EVENT_HOPS: u8 = 4;
pub const MAX_EVENT_HOPS_CAP: u8 = 4;
/// Default `max_active_runs_per_scope` for `per_subject_key` loops.
pub const DEFAULT_MAX_ACTIVE_RUNS_PER_SCOPE: u32 = 32;
/// Hard cap on `max_active_runs_per_scope` (`1..=256`).
pub const MAX_ACTIVE_RUNS_PER_SCOPE_CAP: u32 = 256;
/// Default trigger coalescing window (120 s).
pub const DEFAULT_COALESCE_WINDOW_MS: u64 = 120_000;
/// Maximum trigger coalescing window (24 h).
pub const MAX_COALESCE_WINDOW_MS: u64 = 24 * 3_600_000;
/// Default `max_coalesce_items`.
pub const DEFAULT_MAX_COALESCE_ITEMS: u32 = 20;
/// Hard cap on `max_coalesce_items` (`1..=256`).
pub const MAX_COALESCE_ITEMS_CAP: u32 = 256;
/// Default `quiet_streak_pause_after`.
pub const DEFAULT_QUIET_STREAK_PAUSE_AFTER: u32 = 3;
/// Hard cap on `quiet_streak_pause_after`.
pub const MAX_QUIET_STREAK_PAUSE_AFTER: u32 = 100;
/// Default `inactivity_pause_days`.
pub const DEFAULT_INACTIVITY_PAUSE_DAYS: u32 = 7;
/// Hard cap on `inactivity_pause_days`.
pub const MAX_INACTIVITY_PAUSE_DAYS: u32 = 365;
/// Maximum `event_kinds` entries on one trigger.
pub const MAX_EVENT_KINDS_PER_TRIGGER: usize = 32;
/// Maximum `start_triggers` entries on one loop.
pub const MAX_START_TRIGGERS_PER_LOOP: usize = 16;
/// Maximum `allowed_tools` entries on one `agent` step.
pub const MAX_ALLOWED_TOOLS_PER_STEP: usize = 32;
/// Maximum flat predicate entries in `urgent_when_json`.
pub const MAX_URGENT_PREDICATES: usize = 16;
/// Maximum byte length of an opaque `schedule` expression (parsed by `packages/automations`).
pub const MAX_SCHEDULE_BYTES: usize = 128;
/// Maximum byte length of short text fields (titles, templates, predicate strings).
pub const MAX_TEXT_BYTES: usize = 256;
/// Maximum byte length of a loop `description`.
pub const MAX_DESCRIPTION_BYTES: usize = 1_024;

/// Standard `cron_trigger` node kind referenced by `cos:managed` triggers and
/// `cos.owns_trigger` edges (without depending on `impromptu_automations`).
pub const NODE_KIND_CRON_TRIGGER: &str = "cron_trigger";
/// Key under `cron_trigger` `body.spec.source_config` storing [`CosManagedTriggerMeta`].
pub const COS_MANAGED_CONFIG_KEY: &str = "cos_managed";

/// Canonical `cos:*` and `status:` tag constants.
pub const TAG_COS_MANAGED: &str = "cos:managed";
pub const TAG_PREFIX_COS_PKG: &str = "cos:pkg:";
pub const TAG_PREFIX_COS_SCOPE: &str = "cos:scope:";
pub const TAG_PREFIX_COS_RING: &str = "cos:ring:";
pub const TAG_PREFIX_COS_CARDINALITY: &str = "cos:cardinality:";
pub const TAG_PREFIX_STATUS: &str = "status:";
pub const TAG_STATUS_PAUSED: &str = "status:paused";
pub const STATUS_PAUSED: &str = "paused";

/// Canonical versioned `cos_*` Store table names (`silent: true` capable).
pub const TABLE_COS_TIMERS: &str = "cos_timers";
pub const TABLE_COS_DEDUPE: &str = "cos_dedupe";
pub const TABLE_COS_WATERMARKS: &str = "cos_watermarks";
pub const TABLE_COS_COALESCE: &str = "cos_coalesce";
pub const TABLE_COS_REACTIONS: &str = "cos_reactions";
pub const TABLE_COS_BUDGET_LEDGER: &str = "cos_budget_ledger";

/// Canonical `cos.*` event kinds and target/idempotency prefixes.
pub const EVENT_TRIGGER_FIRED: &str = "cos.trigger.fired";
pub const EVENT_TIMER_DUE: &str = "cos.timer.due";
pub const EVENT_TRACE_COALESCED: &str = "cos.trace.coalesced";
pub const EVENT_LOOP_TRANSITION: &str = "cos.loop.transition";
pub const EVENT_LOOP_CONTROL: &str = "cos.loop.control";
pub const EVENT_DRAFT_STAGED: &str = "cos.draft.staged";
pub const EVENT_DRAFT_RESOLVED: &str = "cos.draft.resolved";
pub const EVENT_SCOPE_PAUSED: &str = "cos.scope.paused";
pub const EVENT_STEP_SPAWN: &str = "cos.step.spawn";
/// Prefix on diagnostic coalescing event targets so watchers never spuriously wake idle agents.
pub const TRACE_TARGET_PREFIX: &str = "trace:";
/// Prefix on deterministic 52-byte CoS `client_op_id` values (`cos:<sha256[..48]>`).
pub const CLIENT_OP_ID_PREFIX: &str = "cos:";
/// Prefix for owner-protected per-Scope CoS policy nodes (`policy:scope:<scope_id>:cos`).
pub const SCOPE_POLICY_PREFIX: &str = "policy:scope:";
/// Canonical fenced lease prefixes owned by `packages/cos`.
pub const LEASE_PREFIX_COS_PUMP: &str = "lease:cos:pump:";
pub const LEASE_PREFIX_COS_RUN: &str = "lease:cos:run:";
/// Canonical `cos/control` endpoint, tool name, and `agent_command` operations.
pub const COS_CONTROL_ENDPOINT: &str = "cos/control";
pub const COS_LOOP_CONTROL_TOOL: &str = "cos_loop_control";
pub const CMD_COS_CONTROL: &str = "cos.control";
pub const CMD_COS_COMMITMENT_UPDATE: &str = "cos.commitment.update";
pub const CMD_COS_DRAFT_EXECUTE: &str = "cos.draft_execute";
/// Standard `inbox` node kind and shared lifecycle edge kinds (no sibling crate dep).
pub const NODE_KIND_INBOX: &str = "inbox";
pub const EDGE_KIND_INBOX_FOR: &str = "inbox_for";
pub const EDGE_KIND_AWAITS: &str = "awaits";
pub const EDGE_KIND_RESOLVES: &str = "resolves";
/// Maximum canonical `snoozed_until_ms` horizon ahead of `now_ms` (365 days, matching
/// `packages/swarm::MAX_BRIEF_SNOOZE_HORIZON_MS`).
pub const MAX_COS_SNOOZE_HORIZON_MS: i64 = 365 * 24 * 3_600_000;
/// Standard `artifact` node kind and tags used for owner-gated `kb:proposed`
/// preference proposals staged from `cos_reactions` (no sibling crate dep).
pub const NODE_KIND_ARTIFACT: &str = "artifact";
pub const TAG_KB_PROPOSED: &str = "kb:proposed";
pub const TAG_KB_ENDORSED: &str = "kb:endorsed";
pub const TAG_COS_PREFERENCE_PROPOSAL: &str = "cos:preference_proposal";
pub const TAG_VISIBILITY_OWNER_ONLY: &str = "visibility:owner_only";
pub const TAG_PREFIX_OWNER_APPROVED: &str = "provenance:owner-approved:";
pub const TAG_PREFIX_SCOPE_ID: &str = "scope_id:";
/// Preference-proposal lifecycle events emitted within `cos.*`.
pub const EVENT_PREFERENCE_PROPOSED: &str = "cos.preference.proposed";
pub const EVENT_PREFERENCE_ENDORSED: &str = "cos.preference.endorsed";
pub const EVENT_PREFERENCE_REJECTED: &str = "cos.preference.rejected";
/// Category dismissal count required before staging a `kb:proposed` mute/quiet
/// preference proposal (matches the 2nd+ dismissal suppression rule).
pub const DEFAULT_PROPOSE_DISMISS_THRESHOLD: u64 = 2;
/// Provisional 30-day TTL for unendorsed `kb:proposed` preference proposals.
pub const DEFAULT_PREFERENCE_TTL_MS: i64 = 30 * 24 * 3_600_000;
/// Hard per-kind read cap for bounded direct-Store CoS Cockpit projections.
pub const MAX_COCKPIT_QUERY_LIMIT: usize = 200;
/// Canonical pause reasons stamped on `cos.loop_run.pause_reason`.
pub const PAUSE_REASON_SCOPE_PAUSED: &str = "scope_paused";
pub const PAUSE_REASON_INACTIVITY: &str = "inactivity_paused";
pub const PAUSE_REASON_MANUAL: &str = "manual_pause";
/// Canonical thread name for the single multiplexed CoS pump.
pub const COS_PUMP_THREAD_NAME: &str = "imp-cos-pump";
/// Default consecutive step errors before flipping a run to `circuit_open`.
pub const DEFAULT_MAX_CONSECUTIVE_ERRORS: u32 = 3;
/// Widened cooldown floor (5 min) after `quiet_streak >= quiet_streak_pause_after`.
pub const QUIET_STREAK_BACKOFF_MS: u64 = 5 * 60_000;
/// Maximum failure-retry backoff (15 min).
pub const MAX_FAIL_BACKOFF_MS: u64 = 15 * 60_000;
/// Rolling 24-hour window duration in milliseconds.
pub const ROLLING_24H_WINDOW_MS: i64 = 24 * 3_600_000;
/// Default lease TTL for `lease:cos:pump:*` and `lease:cos:run:*` (60 s).
pub const DEFAULT_COS_LEASE_TTL_MS: i64 = DEFAULT_LEASE_TTL_MS;
/// Default maximum steps executed per single multiplexed pump tick.
pub const DEFAULT_MAX_STEPS_PER_TICK: usize = 32;
/// Default maximum serialized bytes of a staged `cos.draft` payload (32 KiB).
pub const MAX_DRAFT_PAYLOAD_BYTES: usize = 32 * 1024;

/// Maximum serialized byte size of `CosTriggerEnvelope.payload` (16 KiB).
pub const MAX_ENVELOPE_PAYLOAD_BYTES: usize = 16 * 1024;
/// Maximum byte length of a `scope_id`, `subject_key`, `trigger_id`, or `dedupe_key`.
pub const MAX_KEY_BYTES: usize = 512;
/// Default maximum serialized bytes buffered inside one `cos_coalesce` bucket (8 KiB).
pub const DEFAULT_MAX_COALESCE_BYTES: usize = 8 * 1024;
/// Minimum allowed `max_coalesce_bytes`.
pub const MIN_MAX_COALESCE_BYTES: usize = 256;
/// Hard cap on `max_coalesce_bytes` (64 KiB).
pub const MAX_COALESCE_BYTES_CAP: usize = 64 * 1024;
/// Minimum replay-overlap cursor window (1 hour in milliseconds).
pub const MIN_DEDUPE_OVERLAP_MS: i64 = 3_600_000;
/// Default `cos_dedupe` entry TTL (7 days, matching `OP_DEDUPE_TTL_MS`).
pub const DEFAULT_DEDUPE_TTL_MS: i64 = OP_DEDUPE_TTL_MS;
/// Default bounded row cap for `cos_dedupe`.
pub const DEFAULT_MAX_DEDUPE_ROWS: usize = 4_096;
/// Hard cap on `cos_dedupe` rows (matching `OP_DEDUPE_MAX_ROWS`).
pub const MAX_DEDUPE_ROWS_CAP: usize = OP_DEDUPE_MAX_ROWS;
/// Default bounded row cap for `cos_coalesce` buckets.
pub const DEFAULT_MAX_COALESCE_BUCKETS: usize = 1_024;
/// Default bounded row cap for `cos_watermarks`.
pub const DEFAULT_MAX_WATERMARK_ROWS: usize = 4_096;
/// Default bounded row cap for `cos_timers`.
pub const DEFAULT_MAX_TIMER_ROWS: usize = 4_096;
/// Default bounded row cap for `cos_reactions`.
pub const DEFAULT_MAX_REACTION_ROWS: usize = 4_096;
/// Default `AttentionCap` agent-wake window (30 s).
pub const DEFAULT_ATTENTION_WINDOW_MS: i64 = 30_000;
/// Default maximum wakes emitted per `(scope_id, loop_id)` within one `AttentionCap` window.
pub const DEFAULT_MAX_WAKES_PER_WINDOW: u32 = 1;
/// Default human-attention cap on flags emitted per loop run.
pub const DEFAULT_MAX_FLAGS_PER_RUN: u32 = 5;
/// Default human-attention cap on simultaneously open flags per Scope.
pub const DEFAULT_MAX_OPEN_FLAGS_PER_SCOPE: u32 = 10;
/// Default optimistic-concurrency CAS retry budget on `PreconditionFailed`.
pub const DEFAULT_CAS_RETRIES: usize = 8;

/// Returns the `packages/cos` `NodeSchema` and `EdgeSchema` definitions matching
/// `protocol/policy.overlay.json` without depending on `impromptu_store`.
pub fn cos_graph_schemas() -> Result<(Vec<NodeSchema>, Vec<EdgeSchema>), String> {
    let mut nodes = Vec::with_capacity(COS_NODE_KINDS.len());
    for &(kind, _) in COS_NODE_KINDS {
        nodes.push(NodeSchema::new(NodeKind::new(kind)?));
    }
    let edges = vec![
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_BINDS_LOOP)?,
            [NodeKind::new(NODE_KIND_LOOP_BINDING)?],
            [NodeKind::new(NODE_KIND_LOOP_DEF)?],
        ),
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_USES_TRIGGER)?,
            [
                NodeKind::new(NODE_KIND_LOOP_DEF)?,
                NodeKind::new(NODE_KIND_LOOP_BINDING)?,
            ],
            [NodeKind::new(NODE_KIND_TRIGGER_DEF)?],
        ),
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_OWNS_TRIGGER)?,
            [NodeKind::new(NODE_KIND_LOOP_BINDING)?],
            [NodeKind::new(NODE_KIND_CRON_TRIGGER)?],
        ),
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_TRACKS_COMMITMENT)?,
            [NodeKind::new(NODE_KIND_LOOP_RUN)?],
            [NodeKind::new(NODE_KIND_COMMITMENT)?],
        ),
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_STAGED_DRAFT)?,
            [NodeKind::new(NODE_KIND_LOOP_RUN)?],
            [NodeKind::new(NODE_KIND_DRAFT)?],
        ),
        EdgeSchema::new(
            EdgeKind::new(EDGE_KIND_INSTANCE_OF)?,
            [NodeKind::new(NODE_KIND_LOOP_RUN)?],
            [
                NodeKind::new(NODE_KIND_LOOP_BINDING)?,
                NodeKind::new(NODE_KIND_LOOP_DEF)?,
            ],
        ),
    ];
    Ok((nodes, edges))
}

/// Stable machine-readable error code emitted by `packages/cos`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CosErrorCode {
    #[serde(rename = "E_TAINT_BLOCKED")]
    TaintBlocked,
    #[serde(rename = "E_COS_INVALID_TRUST_RING")]
    InvalidTrustRing,
    #[serde(rename = "E_COS_UNSAFE_PATH")]
    UnsafePath,
    #[serde(rename = "E_COS_IO")]
    Io,
    #[serde(rename = "E_COS_MANIFEST_TOO_LARGE")]
    ManifestTooLarge,
    #[serde(rename = "E_COS_PARSE_ERROR")]
    ParseError,
    #[serde(rename = "E_COS_UNSUPPORTED_VERSION")]
    UnsupportedVersion,
    #[serde(rename = "E_COS_PROVIDER_MISMATCH")]
    ProviderMismatch,
    #[serde(rename = "E_COS_INVALID_FIELD")]
    InvalidField,
    #[serde(rename = "E_COS_OUT_OF_BOUNDS")]
    OutOfBounds,
    #[serde(rename = "E_COS_DUPLICATE_ID")]
    DuplicateId,
    #[serde(rename = "E_COS_DANGLING_REF")]
    DanglingRef,
    #[serde(rename = "E_COS_UNREACHABLE_STEP")]
    UnreachableStep,
    #[serde(rename = "E_COS_NO_EXIT")]
    NoExit,
    #[serde(rename = "E_COS_IRREDUCIBLE_GRAPH")]
    IrreducibleGraph,
    #[serde(rename = "E_COS_INVALID_BACK_EDGE")]
    InvalidBackEdge,
    #[serde(rename = "E_COS_NESTING_DEPTH_EXCEEDED")]
    NestingDepthExceeded,
    #[serde(rename = "E_COS_POLICY_VIOLATION")]
    PolicyViolation,
    #[serde(rename = "E_COS_STORE_ERROR")]
    StoreError,
    #[serde(rename = "E_COS_CAS_CONFLICT")]
    CasConflict,
    #[serde(rename = "E_COS_CAPACITY_EXCEEDED")]
    CapacityExceeded,
    #[serde(rename = "E_COS_IFC_VIOLATION")]
    IfcViolation,
    #[serde(rename = "E_COS_SEAL_MISMATCH")]
    SealMismatch,
    #[serde(rename = "E_COS_NOT_FOUND")]
    NotFound,
    #[serde(rename = "E_COS_INVALID_STATE")]
    InvalidState,
    #[serde(rename = "E_COS_APPROVAL_REQUIRED")]
    ApprovalRequired,
    #[serde(rename = "E_COS_BUDGET_EXHAUSTED")]
    BudgetExhausted,
    #[serde(rename = "E_COS_EXECUTION_UNKNOWN")]
    ExecutionUnknown,
}

impl CosErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TaintBlocked => E_TAINT_BLOCKED,
            Self::InvalidTrustRing => "E_COS_INVALID_TRUST_RING",
            Self::UnsafePath => "E_COS_UNSAFE_PATH",
            Self::Io => "E_COS_IO",
            Self::ManifestTooLarge => "E_COS_MANIFEST_TOO_LARGE",
            Self::ParseError => "E_COS_PARSE_ERROR",
            Self::UnsupportedVersion => "E_COS_UNSUPPORTED_VERSION",
            Self::ProviderMismatch => "E_COS_PROVIDER_MISMATCH",
            Self::InvalidField => "E_COS_INVALID_FIELD",
            Self::OutOfBounds => "E_COS_OUT_OF_BOUNDS",
            Self::DuplicateId => "E_COS_DUPLICATE_ID",
            Self::DanglingRef => "E_COS_DANGLING_REF",
            Self::UnreachableStep => "E_COS_UNREACHABLE_STEP",
            Self::NoExit => "E_COS_NO_EXIT",
            Self::IrreducibleGraph => "E_COS_IRREDUCIBLE_GRAPH",
            Self::InvalidBackEdge => "E_COS_INVALID_BACK_EDGE",
            Self::NestingDepthExceeded => "E_COS_NESTING_DEPTH_EXCEEDED",
            Self::PolicyViolation => "E_COS_POLICY_VIOLATION",
            Self::StoreError => "E_COS_STORE_ERROR",
            Self::CasConflict => "E_COS_CAS_CONFLICT",
            Self::CapacityExceeded => "E_COS_CAPACITY_EXCEEDED",
            Self::IfcViolation => "E_COS_IFC_VIOLATION",
            Self::SealMismatch => "E_COS_SEAL_MISMATCH",
            Self::NotFound => "E_COS_NOT_FOUND",
            Self::InvalidState => "E_COS_INVALID_STATE",
            Self::ApprovalRequired => "E_COS_APPROVAL_REQUIRED",
            Self::BudgetExhausted => "E_COS_BUDGET_EXHAUSTED",
            Self::ExecutionUnknown => "E_COS_EXECUTION_UNKNOWN",
        }
    }
}

/// Structured boundary error for `cos.toml` loading, parsing, and validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CosError {
    pub code: CosErrorCode,
    pub field: String,
    pub message: String,
}

impl CosError {
    pub fn at(code: CosErrorCode, field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            field: field.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for CosError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} [{}]: {}",
            self.code.as_str(),
            self.field,
            self.message
        )
    }
}

impl std::error::Error for CosError {}
