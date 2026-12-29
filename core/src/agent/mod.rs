//! Pure single-agent (`Agent`, `Compactor`, `InboxQueue`, `TurnJournal`) traits and wire types
//! (zero I/O, zero `async_trait`, zero `crate::state`/`crate::protocol`/`crate::pkg` imports).

pub mod actor;
pub mod inbox;
pub mod journal;
pub mod model;
pub mod models_wire;
pub mod wire;

pub use actor::{
    validate_compaction_output, Agent, AgentError, AgentRunOutcome, AgentRunRequest,
    CompactionBudget, CompactionDecision, CompactionError, CompactionOutput, CompactionProbe,
    CompactionTrigger, Compactor, NodeSpan, PinnedSlots, SpanItem,
};
pub use inbox::{InboxDisposition, InboxError, InboxItem, InboxItemKind, InboxQueue};
pub use journal::{
    canonical_json_sha256, clamp_max_crash_restarts, reconstruct_and_resume, sha256_hex,
    turn_checkpoint_node_id, turn_lease_node_id, turn_signal_node_id, validate_turn_id,
    AcquireTurnOutcome, ActiveToolIntent, MaintenanceDrainOutcome, MaintenanceDrainTurn,
    MaintenanceMode, MaintenanceState, OpDedupeProbe, ParkReleaseOutcome, PendingToolIntent,
    RecoveryDecision, RecoveryPollConfig, ShutdownReason, ToolOutcomeRecord, ToolReplaySafety,
    TurnCheckpointState, TurnJournal, TurnLeaseError, TurnLeaseHandle, TurnPhase, TurnSignalKind,
    TurnSignalRecord, TurnSignalStatus, DEFAULT_DRAIN_TIMEOUT_SECS,
    DEFAULT_MAX_TURN_CRASH_RESTARTS, DEFAULT_TURN_LEASE_TTL_MS, DEFAULT_UNSAFE_TOOL_GRACE_SECS,
    E_EXECUTION_UNKNOWN, E_LEASE_LOST, MAX_DRAIN_TIMEOUT_SECS, MAX_TURN_CRASH_RESTARTS_LIMIT,
    MAX_TURN_LEASE_TTL_MS, MIN_DRAIN_TIMEOUT_SECS, MIN_TURN_CRASH_RESTARTS, MIN_TURN_LEASE_TTL_MS,
    PARK_REASON_SELF_UPDATE_DRAIN, SYSTEM_MAINTENANCE_KIND, SYSTEM_MAINTENANCE_NODE_ID,
    TURN_CHECKPOINT_ID_PREFIX, TURN_CHECKPOINT_KIND, TURN_CHECKPOINT_STATUS_TAGS,
    TURN_LEASE_PREFIX, TURN_SIGNAL_ID_PREFIX, TURN_SIGNAL_KIND, TURN_SIGNAL_STATUS_TAGS,
};
pub use model::{
    model_error_to_rpc, rpc_error_to_model, run_with_stream_deadline, ActiveModelSlot, ChunkSink,
    DefaultTurnTaintAuthorizer, DoorClass, EventHandleResult as TurnEventHandleResult, Message,
    Model, ModelCompleteParams, ModelCompleteResult, ModelErrorKind, ModelReply, ModelRpcError,
    Part, PinnedWireToolSpecs, PromptParams, ReasoningEffort, RuntimeBridgeFactory, StatePatch,
    StreamActivity, StreamChunk, StreamDeadline, StreamDeadlineError, SystemPrompt, TokenJob,
    ToolCall, ToolCallResult as TurnToolCallResult, ToolResult, TurnDirective, TurnMutation,
    TurnState, TurnToolAuthorizer, METHOD_MODEL_COMPLETE, METHOD_PROMPT,
};
pub use models_wire::TAG_QUOTA_STATE;
