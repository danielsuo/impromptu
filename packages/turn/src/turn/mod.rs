//! Agent turn/model data types (`Model`, `Message`, `Part`, `ToolCall`, `ToolResult`,
//! `ModelReply`, `StreamChunk`, `DoorClass`, `StatePatch`, `TurnState`, `TurnDirective`) and
//! `Context` / `Input` / `Output` / `Event` extension traits extracted from `impromptu_core`.

mod automations;
mod context;
mod model;
mod state;
mod wire;

pub(crate) use automations::{
    ensure_wire_conversation_automations, is_only_conversation_automations_section,
    load_turn_conversation_automations,
};
pub use automations::{
    load_conversation_automations_section, render_conversation_automations_section,
    render_conversation_automations_section_with_hint, ConversationAutomationFilter,
    AUTOMATION_AUTHORING_HINT, CONVERSATION_AUTOMATIONS_HEADER, MAX_CONVERSATION_AUTOMATIONS,
    MAX_CONVERSATION_AUTOMATIONS_BYTES, MAX_CONVERSATION_AUTOMATION_SCAN,
    MAX_CONVERSATION_AUTOMATION_TITLE_CHARS, MAX_CONVERSATION_AUTOMATION_TRIGGER_CHARS,
};

pub(crate) use context::{
    mark_tool_specs_explicit, merge_core_tool_auth_specs, record_explicit_tool_name,
};
pub use context::{
    effective_turn_directive, event_is_non_turn, event_triggers_turn, overlay_state_keys,
    ContextTurnExt, EventPartsExt, InputTurnExt, ModelSlot, OutputTurnExt, PinnedWireToolSpecs,
    SystemPrompt, ToolParts, TrustedConfig, TurnForkHook,
};
pub use model::{
    run_with_stream_deadline, schema_for, ChunkSink, DoorClass, JsonSchema, Message, Model,
    ModelReply, Part, ReasoningEffort, StreamActivity, StreamChunk, StreamDeadline,
    StreamDeadlineError, TokenJob, ToolCall, ToolResult,
};
pub use state::{StatePatch, StepDecision, TurnDirective, TurnMutation, TurnPark, TurnState};
pub use wire::{
    output_to_tool_text, turn_input_from_json, turn_input_to_json, turn_output_from_json,
    turn_output_result_from_json, turn_output_result_to_json, turn_output_to_json,
};
