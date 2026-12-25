//! Shared headless startup services ([`services`]), Store-backed OOP plugin bridge
//! ([`plugin_bridge`]), shared `Inbox` wait helpers ([`inbox`]), `GetInput` bridge
//! ([`input_bridge`]), mid-turn input ([`input`]), programmatic [`ToolPolicy`] ([`policy`]),
//! [`ContractGraph`] ([`contracts`]), and read-only plugin inspection ([`inspect`]).

pub mod auto_update;
pub mod blobs;
pub mod blocks;
pub mod contracts;
pub mod elevations;
pub mod inbox;
pub mod input;
pub mod input_bridge;
pub mod inspect;
pub mod plugin_bridge;
pub mod plugin_config;
pub mod plugin_host;
pub mod plugin_setup;
pub mod policy;
pub mod rbac;
pub mod rpc {
    //! Canonical `ui/prompt` RPC contract types owned by `plugins/services`.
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
    ensure_channel_acl_table, get_channel_acl, is_agent_node_target, list_channel_acls,
    upsert_channel_acl, AccessDecision, ChannelAcl, InstructionProvenance, PrincipalRole, Rbac,
    RbacConfig, ScopedStoreGuard, StoreOperation, TenancyMode, TrustedContext, CHANNEL_ACLS_TABLE,
    RBAC_PLUGIN_NAME, RBAC_PRIORITY, RBAC_STATE_AGENT_GLOB, RBAC_STATE_ELEV_GLOB,
    RBAC_STATE_HUMAN_GLOB,
};

pub use inbox::{
    acknowledge_digest_inbox_node, canonical_inbox_tags, create_decision_inbox_node,
    create_typed_inbox_node_and_emit, inbox_subject_handle, register_inbox_graph_schemas,
    register_services_graph_schemas,
    resolve_decision_inbox_node, resolve_review_inbox_node,
    resolve_task_linked_review_inbox_nodes, validate_decision_answer,
    AttentionReason, DecisionInboxReq,
    DecisionPromptKind, InboxGraphSchemas, InboxItemKind, InboxItemStatus, InboxNode,
    InboxSubjectEdge, ATTENTION_TAG_PREFIX, DECISION_REQUESTED_EVENT, DECISION_RESOLVED_EVENT,
    DIGEST_ACKNOWLEDGED_EVENT, DIGEST_CREATED_EVENT, EDGE_KIND_INBOX_FOR,
    INBOX_KIND_DECISION_REQUEST, INBOX_KIND_DIGEST, INBOX_KIND_ELEVATION_REQUEST,
    INBOX_KIND_INPUT_REQUEST, INBOX_KIND_REVIEW_REQUEST, INBOX_KIND_SETUP_REQUIRED,
    INBOX_KIND_TOOL_ACCESS_REQUEST,
    INBOX_NODE_KIND, INBOX_SUBJECT_NODE_KINDS, REVIEW_REQUESTED_EVENT, REVIEW_RESPONDED_EVENT,
    SETUP_REQUIRED_EVENT, SETUP_RESOLVED_EVENT,
    TOOL_ACCESS_REQUESTED_EVENT, TOOL_ACCESS_RESOLVED_EVENT,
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
