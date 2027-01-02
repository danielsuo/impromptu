//! Shared headless startup services ([`services`]), Store-backed OOP plugin bridge
//! ([`plugin_bridge`]), shared `Inbox` wait helpers ([`inbox`]), `GetInput` bridge
//! ([`input_bridge`]), mid-turn input ([`input`]), programmatic [`ToolPolicy`] ([`policy`]),
//! [`ContractGraph`] ([`contracts`]), and read-only plugin inspection ([`inspect`]).

#![forbid(unsafe_code)]

pub mod auto_update;
pub mod blobs;
pub mod blocks;
mod command_handlers;
pub mod computer_approval;
pub mod contracts;
pub mod decision;
pub mod elevations;
pub mod inbox;
pub mod input;
pub mod input_bridge;
pub mod inspect;
mod local_io;
pub mod plugin_bridge;
pub mod plugin_config;
pub mod plugin_host;
pub mod plugin_setup;
pub mod policy;
pub mod provider_quota;
pub mod rbac;
pub mod rpc {
    //! Canonical `ui/prompt` RPC contract types owned by `packages/services`.
    pub use crate::input_bridge::{
        ui_prompt_method_spec, UiPromptRequest, UiPromptResponse, METHOD_UI_PROMPT,
    };
}
pub mod secrets;
pub mod services;
pub mod settings;
pub mod settings_patch;
pub mod shortcuts;
pub mod tool_access;
pub mod wait_race;

pub use command_handlers::{
    register_services_command_handlers, PluginCommandRuntime, PluginDeleteHandler,
    PluginGroupConfigHandler, PluginGroupToggleHandler, PluginRestartHandler,
    PluginSetupAuthCancelHandler, PluginSetupAuthHandler, PluginSetupInstallHandler,
    PluginSetupUninstallHandler, PluginSetupVerifyHandler, PluginToggleHandler,
    SetupAuthCallbackSealedHandler, SetupAuthStatusHandler, SetupListHandler, SetupModelsHandler,
    SetupSecretDeleteHandler, SetupSecretSetSealedHandler, SetupTogglePluginHandler,
    OP_PLUGIN_DELETE, OP_PLUGIN_GROUP_CONFIG, OP_PLUGIN_GROUP_TOGGLE, OP_PLUGIN_RESTART,
    OP_PLUGIN_SETUP_AUTH, OP_PLUGIN_SETUP_AUTH_CANCEL, OP_PLUGIN_SETUP_INSTALL,
    OP_PLUGIN_SETUP_UNINSTALL, OP_PLUGIN_SETUP_VERIFY, OP_PLUGIN_TOGGLE, OP_SETUP_AUTH_STATUS,
    OP_SETUP_LIST, OP_SETUP_MODELS, OP_SETUP_SECRET_DELETE, OP_SETUP_TOGGLE_PLUGIN,
};
pub use plugin_setup::{
    plugin_setup_node_id, sync_plugin_setup_node, OP_SETUP_AUTH_CALLBACK_SEALED,
    OP_SETUP_SECRET_SET_SEALED, PLUGIN_SETUP_NODE_TAG,
};
pub use contracts::*;
pub use input::*;
pub use inspect::*;
pub use policy::*;

pub use elevations::{
    approve_elevation, consume_one_shot_elevation, drop_elevation, effective_self_serve_groups,
    elevation_inbox_node_id, ensure_elevations_table, has_active_elevation, has_active_one_shot_elevation,
    is_human_owner_directive, list_elevations, rbac_runtime_allow, request_elevation,
    set_self_serve_groups, submit_elevation_request, sweep_expired_elevations, AodElevationRequest,
    Elevation, ElevationClock, ElevationRequest, ElevationStatus, Elevations, ElevationsConfig,
    OneShotDelegation, PowerGroup, DEFAULT_ELEVATION_TTL_MS, DEFAULT_ONE_SHOT_ELEVATION_TTL_MS,
    DEFAULT_ONE_SHOT_POWER_GROUP, ELEVATIONS_NAME, ELEVATIONS_POLICY_NODE_ID, ELEVATIONS_TABLE,
    ELEVATION_APPROVED_EVENT, ELEVATION_CONSUMED_EVENT, ELEVATION_DROPPED_EVENT,
    ELEVATION_DROP_TOOL, ELEVATION_EXPIRED_EVENT, ELEVATION_LIST_TOOL,
    ELEVATION_POLICY_UPDATED_EVENT, ELEVATION_REQUESTED_EVENT, ELEVATION_REQUEST_TOOL,
    EVENT_CRON_TICK, EVENT_MODEL_SWAP, MAX_ELEVATION_TTL_MS, MAX_ONE_SHOT_ELEVATION_TTL_MS,
};
pub use rbac::{
    ensure_channel_acl_table, ensure_store_members_table, get_channel_acl, get_store_member,
    is_agent_node_target, list_channel_acls, list_store_members, remove_store_member,
    resolve_store_tenancy, resolve_store_trusted_context, upsert_channel_acl, upsert_store_member,
    AccessDecision, ChannelAcl, InstructionProvenance, PrincipalRole, Rbac, RbacConfig,
    RbacReadAuthorizer, ScopedStoreGuard, StoreMember, StoreMemberRole, StoreMemberStatus,
    StoreOperation, StoreRoster, TrustedContext, CHANNEL_ACLS_TABLE, RBAC_PLUGIN_NAME,
    RBAC_PRIORITY, RBAC_READ_AUTHORIZER_NAME, RBAC_STATE_AGENT_GLOB, RBAC_STATE_ELEV_GLOB,
    RBAC_STATE_HUMAN_GLOB, STORE_MEMBERS_TABLE,
};

pub use decision::{
    answer_decision_question, apply_decision_mutation, apply_decision_mutation_with_op_id,
    ask_decision_question, build_policy_grant_decision_commit, canonical_decision_tags,
    create_decision_node, decide_decision_node, decide_decision_with_policy_grant,
    decision_policy_grant, decision_snoozed_until_ms, decision_status_of_node,
    derive_decision_discussion_thread_id, format_decision_discussion_seed,
    is_canonical_decision_node, resolve_decision_node, resolve_policy_grant_decision,
    snooze_decision_node, start_decision_discussion, validate_decision_snooze_until, Decision,
    DecisionChoice, DecisionClarification, DecisionCreateReq, DecisionDiscussionOutcome,
    DecisionDoor, DecisionEvidence, DecisionEvidenceKind, DecisionMutation, DecisionMutationOpts,
    DecisionOption, DecisionPacket, DecisionStatus, StartDiscussionReq, DECISION_ANSWERED_EVENT,
    DECISION_APPLIED_EVENT, DECISION_CLARIFICATIONS_FIELD, DECISION_CLARIFYING_EVENT,
    DECISION_CLOSED_EVENT, DECISION_DISCUSSION_STARTED_EVENT, DECISION_DISCUSSION_THREAD_FIELD,
    DECISION_NODE_TAG, DECISION_PACKET_FIELD, DECISION_REOPENED_EVENT,
    DECISION_RESOLUTION_OP_ID_FIELD, DECISION_STATUS_FIELD, MAX_DECISION_SNOOZE_HORIZON_MS,
};
pub use inbox::{
    acknowledge_digest_inbox_node, canonical_inbox_tags, create_decision_inbox_node,
    create_typed_inbox_node_and_emit, inbox_subject_handle,
    plan_task_linked_review_inbox_after_commit, register_inbox_graph_schemas,
    register_services_graph_schemas,
    resolve_decision_inbox_node, resolve_review_inbox_node,
    resolve_task_linked_review_inbox_nodes, validate_decision_answer,
    AttentionReason, DecisionInboxReq,
    DecisionPromptKind, InboxGraphSchemas, InboxItemKind, InboxItemStatus, InboxNode,
    InboxResponseValidator, InboxReviewResolver, InboxSubjectEdge, ResolvesEdge,
    ATTENTION_TAG_PREFIX, DECISION_REQUESTED_EVENT, DECISION_RESOLVED_EVENT,
    DIGEST_ACKNOWLEDGED_EVENT, DIGEST_CREATED_EVENT, EDGE_KIND_INBOX_FOR, EDGE_KIND_RESOLVES,
    EDGE_KIND_SUPERSEDED_BY, INBOX_KIND_DECISION_REQUEST, INBOX_KIND_DIGEST,
    INBOX_KIND_ELEVATION_REQUEST, INBOX_KIND_INPUT_REQUEST, INBOX_KIND_REVIEW_REQUEST,
    INBOX_KIND_SETUP_REQUIRED, INBOX_KIND_TOOL_ACCESS_REQUEST,
    INBOX_NODE_KIND, INBOX_RESPONSE_VALIDATOR_NAME, INBOX_REVIEW_RESOLVER_NAME,
    INBOX_SUBJECT_NODE_KINDS, MAX_INBOX_MEDIA_ATTACHMENTS, RESOLVES_SOURCE_NODE_KINDS,
    RESOLVES_TARGET_NODE_KINDS, REVIEW_REQUESTED_EVENT, REVIEW_RESPONDED_EVENT,
    SETUP_REQUIRED_EVENT, SETUP_RESOLVED_EVENT,
    TOOL_ACCESS_REQUESTED_EVENT, TOOL_ACCESS_RESOLVED_EVENT,
};
pub use rbac::{
    has_matching_protected_root_grant, is_matching_protected_root_wait_target, PolicyGrantSpec,
    ProtectedRoot, PROTECTED_ROOT_APPROVALS_NODE_ID,
};
pub use input_bridge::{
    parse_inbox_input_response, store_get_input_handler, DEFAULT_INPUT_TIMEOUT_MS,
    INPUT_REQUESTED_EVENT, INPUT_REQUEST_KIND, INPUT_RESPONDED_EVENT,
};
pub use services::{
    validate_models_config_from_path, AgentServices, AgentServicesInitOpts, DiagnosticSeverity,
    StartupDiagnostic,
};
pub use tool_access::{
    is_roster_admin_tier3_tool, preflight_tool, preflight_tools, would_refuse,
    PreflightRefusalCode, PreflightVerdict, ToolAccessPolicy, ToolAccessRuntime,
};
pub use wait_race::{
    truncate_utf8_bytes, truncate_utf8_bytes_with_spill, wait_race, wait_race_tool,
    wait_race_tool_with_spill, wait_store_tool, WaitRaceArgs, WaitRaceCommandResult,
    WaitRaceOutcome, WaitRaceRequest, WaitRaceWinner,
};
