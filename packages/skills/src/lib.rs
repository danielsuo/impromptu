//! Self-contained `SKILL.md` parser, manifest loader, and `Skills` plugin on `impromptu`.

pub mod contract;
#[cfg(feature = "store")]
mod command_handlers;
pub mod rpc {
    //! Canonical `skill/read` & `skills/reload` RPC contract types and `MethodSpec` helpers.
    pub use crate::contract::{
        methods, skill_read_method_spec, skills_host_methods, skills_plugin_methods,
        skills_reload_method_spec, skills_rpc_methods, SkillReadParams, SkillReadResult,
        SkillsReloadParams, SkillsReloadResult, METHOD_SKILLS_RELOAD, METHOD_SKILL_READ,
    };
}
pub mod discovery;
pub mod guards;
pub mod handlers;
pub mod isolation;
mod local_io;
pub mod markdown;
pub mod plugin;
#[cfg(feature = "store")]
pub mod store;
#[cfg(feature = "store")]
mod store_migration;
#[cfg(feature = "store")]
mod store_paths;
pub mod sync;
pub mod watch;

pub use contract::{
    config_schema, find_skills_bin, methods, skills_host_methods, skills_plugin_methods,
    skills_reload_method_spec, skills_rpc_methods, validate_channel_prompt_files,
    validate_confined_relative_path, validate_pinned_skills, PinnedSkillConfig, SkillCallbackSpec,
    SkillsAppStartPayload, SkillsCompactionDonePayload, SkillsPluginConfig, SkillsReloadParams,
    SkillsReloadResult, SkillsStatePatch, SkillsToolCallPayload, SkillsToolDonePayload,
    SkillsTurnDonePayload, SkillsTurnStartPayload, SkillsTurnState, CAPABILITY_EVENTS_BLOCKING,
    CAPABILITY_GRAPH_READ, CAPABILITY_TABLES, EVENT_APP_START,
    EVENT_COMPACTION_DONE, EVENT_TOOL_CALL, EVENT_TOOL_DONE, EVENT_TURN_DONE, EVENT_TURN_START,
    MAX_CHANNEL_PROMPT_FILES, MAX_PINNED_SKILLS, MAX_PINNED_SKILLS_TOTAL_BYTES,
    MAX_PINNED_SKILL_BYTES, METHOD_SKILLS_RELOAD, PINNED_SKILLS_TOTAL_TRUNCATED_MARKER,
    PINNED_SKILL_TRUNCATED_MARKER, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION, SKILLS_CALLBACK_SPECS,
    SKILLS_CAPABILITIES, SKILLS_CONSUMED_EVENTS, SKILLS_PLUGIN_TOML, SKILLS_TABLE_NAMES,
    TABLE_AGENT_SKILLS, TABLE_ROLE_SKILLS, TABLE_SKILLS, TABLE_SKILL_PATHS,
};
#[cfg(feature = "store")]
pub(crate) use discovery::configured_skill_paths;
pub(crate) use discovery::{
    canon_or_self, compose_loaded_skill, discover_skill_assets,
    load_raw_skills_with_origin_checked, load_skills_with_origin_checked,
};
pub use discovery::{
    discover_agents_md_sections_from, load_skills, load_skills_with_roots, match_turn_skills,
    resolve_confined_relative_file, resolve_pinned_skill_path, scope_agents_md_to_role,
    validate_and_discover_skill_path,
};
pub use guards::{
    attach_decisions, attach_skill_guards, decision_to_loaded_skill, handle_guard_turn_start,
    handle_tool_call, handle_tool_call_with_policy, handle_tool_done,
    handle_tool_done_with_policy, match_skill_for_context, LoadedSkillsSnapshot, SharedDecision,
    SharedDecisions, SkillGuardRule, SkillGuardState, SkillGuards, SKILL_GUARDS_EVENTS,
    SKILL_GUARDS_NAME, STATE_SKILLS_GUARD, STATE_SKILLS_LOADED, TurnMatchContext,
};
pub(crate) use handlers::{env_on, read_plugin_state};
pub use handlers::{
    attach_skill_paths, attach_skills, handle_app_start, handle_capability_event_for_input,
    handle_compaction_done,
    handle_skills_reload, handle_turn_start, handle_turn_start_capability_only, BundledSkills,
    ChannelPromptFiles, DynamicSkillPaths, RoleSkillBindings, SkillEntry, SkillSelection,
    SkillTurnUsage, Skills, SkillsConfigState, SkillsState,
};
pub use local_io::{resolve_path, resolve_path_with_roots};
pub use impromptu_core::pkg::SkillMeta;
pub(crate) use markdown::{is_false, is_zero_u64, src_str, trunc};
pub use markdown::{
    compose_skill_overlay, parse_skill_markdown, read_composed_skill_body, render_skills_prompt,
    LoadedSkill, Skill, SkillOverlayMode,
};
#[cfg(feature = "store")]
pub use command_handlers::{
    register_skills_command_handlers, SkillsAddHandler, SkillsCommandRuntime, SkillsListHandler,
    SkillsRemoveHandler, OP_SKILLS_ADD, OP_SKILLS_LIST, OP_SKILLS_REMOVE,
};
#[cfg(feature = "store")]
pub use store::{
    add_skill_path, agent_skill_pk, ensure_skill_tables, is_file_skill_source,
    list_agent_skills_versioned, list_skill_paths, list_skill_paths_json,
    list_skills_snapshot_json, migrate_legacy_agent_skills, read_agent_skill_selection,
    read_agent_skills_state, read_channel_prompt_files, read_dynamic_skill_paths,
    read_role_skill_bindings, remove_skill_path, reset_agent_skill_overrides,
    seed_skill_paths_from_config, set_agent_skill_override, set_agent_skill_selection,
    set_role_skill_enabled, set_skill_path_enabled, sync_plugin_skills,
    sync_skills_state_to_store, AgentSkill, LegacyAgentSkills, PluginSkillBundle, RoleSkill,
    SkillPath,
};
pub use sync::{
    parse_skills_reload_bust_cache, render_pinned_skills_block, RenderedPinnedSkills,
    SkillsSyncState, RELOADED_SKILLS_REREAD_CUE,
};

