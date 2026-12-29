//! Pure-data `[contracts] agent_runtime = 1` wire types and JSON Schema export
//! (`core::agent::wire`) for Rust agent packages and OOP/non-Rust packages.

use crate::rpc::{schema_for, MethodSpec};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

pub use super::model::{DoorClass, TokenJob};
pub use super::models_wire::{
    canonical_quota_bucket_key, split_quota_bucket_key, PoolHealthSignals, QuotaConstraint,
    QuotaPoolKind, QuotaProfile, QuotaSnapshot, SharingScope,
};

pub const AGENT_RUNTIME_CONTRACT: &str = "agent_runtime";
pub const AGENT_RUNTIME_CONTRACT_VERSION: u32 = 1;
pub const AGENT_ORIGIN_PREFIX: &str = "agent:";
pub const NATIVE_IMP_ORIGIN: &str = "imp";

pub const METHOD_RUNTIME_DESCRIBE: &str = "agent_runtime/describe";
pub const METHOD_RUNTIME_SESSION_OPEN: &str = "agent_runtime/session_open";
pub const METHOD_RUNTIME_SESSION_REVERT: &str = "agent_runtime/revert";
pub const METHOD_RUNTIME_SESSION_CLOSE: &str = "agent_runtime/close";
pub const METHOD_RUNTIME_TURN_START: &str = "agent_runtime/turn_start";
pub const METHOD_RUNTIME_TURN_STEER: &str = "agent_runtime/turn_steer";
pub const METHOD_RUNTIME_TURN_CANCEL: &str = "agent_runtime/turn_interrupt";
pub const METHOD_RUNTIME_INTERACTION_REPLY: &str = "agent_runtime/interaction_reply";
pub const METHOD_RUNTIME_USAGE_SNAPSHOT: &str = "agent_runtime/usage_snapshot";
pub const NOTIFY_AGENT_EVENT: &str = "agent.event";

pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}
pub(crate) fn empty_obj() -> Value {
    Value::Object(Map::new())
}
fn is_empty_obj(v: &Value) -> bool {
    v.as_object().is_some_and(Map::is_empty)
}
fn default_one() -> u32 {
    1
}

/// Validates a canonical slug (`^[a-z0-9][a-z0-9._-]{0,63}$`).
pub fn validate_identifier_slug(kind: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let ok = !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b));
    ok.then(|| s.to_string())
        .ok_or_else(|| format!("{kind} '{raw}' must match ^[a-z0-9][a-z0-9._-]{{0,63}}$"))
}

pub fn agent_origin(runtime_id: &str) -> String {
    format!("{AGENT_ORIGIN_PREFIX}{runtime_id}")
}
pub fn parse_agent_origin(origin: &str) -> Option<&str> {
    origin
        .strip_prefix(AGENT_ORIGIN_PREFIX)
        .filter(|s| !s.is_empty())
}
pub fn is_agent_runtime_origin(origin: &str) -> bool {
    parse_agent_origin(origin).is_some()
}

/// Validates a `plugin.toml` `[contracts]` map declares `agent_runtime = 1` (fail-closed).
pub fn validate_agent_runtime_contracts(contracts: &BTreeMap<String, u32>) -> Result<(), String> {
    match contracts.get(AGENT_RUNTIME_CONTRACT).copied() {
        Some(AGENT_RUNTIME_CONTRACT_VERSION) => Ok(()),
        Some(other) => Err(format!(
            "unsupported [contracts].{AGENT_RUNTIME_CONTRACT} = {other} (expected {AGENT_RUNTIME_CONTRACT_VERSION})"
        )),
        None => Err(format!(
            "missing [contracts].{AGENT_RUNTIME_CONTRACT} = {AGENT_RUNTIME_CONTRACT_VERSION}"
        )),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AgentCapabilities {
    pub resume: bool,
    pub fork: bool,
    pub revert: bool,
    pub steer: bool,
    pub cancel: bool,
    pub mcp_attach: bool,
    pub hooks: bool,
    pub interactive_permissions: bool,
    pub interactive_questions: bool,
    pub interactive_elicitation: bool,
    pub subagents: bool,
    pub live_usage: bool,
    pub live_quota: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionIsolation {
    #[default]
    Shared,
    Worktree,
    Sandbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PolicyAction {
    Allow,
    Ask,
    Deny,
}

/// Session permission policy; `DoorClass::OneWay` actions never bypass Inbox review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AgentToolPolicy {
    pub read_only: PolicyAction,
    pub two_way: PolicyAction,
    pub one_way: PolicyAction,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied_tools: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub always_ask_tools: Vec<String>,
}

impl Default for AgentToolPolicy {
    fn default() -> Self {
        Self {
            read_only: PolicyAction::Allow,
            two_way: PolicyAction::Ask,
            one_way: PolicyAction::Ask,
            denied_tools: Vec::new(),
            always_ask_tools: Vec::new(),
        }
    }
}

impl AgentToolPolicy {
    pub fn action_for_door(&self, door: DoorClass) -> PolicyAction {
        match door {
            DoorClass::Read => self.read_only,
            DoorClass::TwoWay => self.two_way,
            DoorClass::OneWay if self.one_way == PolicyAction::Deny => PolicyAction::Deny,
            DoorClass::OneWay => PolicyAction::Ask,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultAgentPreset {
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt_append: Option<String>,
    pub isolation: SessionIsolation,
    pub tool_policy: AgentToolPolicy,
}

impl DefaultAgentPreset {
    pub fn new(agent_id: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentRuntimeDescriptor {
    pub runtime_id: String,
    pub display_name: String,
    pub provider_family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    #[serde(default)]
    pub capabilities: AgentCapabilities,
    #[serde(default = "empty_obj")]
    pub config_schema: Value,
    #[serde(default = "empty_obj")]
    pub default_config: Value,
    pub default_preset: DefaultAgentPreset,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SessionOpenMode {
    #[default]
    Create,
    Resume {
        runtime_session_id: String,
    },
    Fork {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_session_id: Option<String>,
        runtime_session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_turn: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpMountTransport {
    StreamableHttp {
        url: String,
    },
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
    UnixSocket {
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpMountSpec {
    pub name: String,
    pub transport: McpMountTransport,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_bearer_auth: bool,
}

/// Coordinator-minted paths to ephemeral `0600` per-session bridge files.
///
/// Populated solely by `AgentCoordinator` (never accepted on `CreateSessionRequest`) so
/// `core::rpc` v1 runtime plugins can authenticate to the loopback MCP bridge and attach the
/// non-clobbering hook relay without placing raw secret tokens in RPC payloads, Store, or `argv`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionBridgeRefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_mount_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_token_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_script_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSessionSpec {
    pub session_id: String,
    pub agent_id: String,
    pub runtime_id: String,
    #[serde(default)]
    pub open_mode: SessionOpenMode,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_mounts: Vec<McpMountSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribed_hooks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_append: Option<String>,
    #[serde(default)]
    pub isolation: SessionIsolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub tool_policy: AgentToolPolicy,
    #[serde(default)]
    pub spawn_depth: u32,
    #[serde(default = "default_one")]
    pub max_stop_continuations: u32,
    #[serde(default = "empty_obj")]
    pub runtime_config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridges: Option<SessionBridgeRefs>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Creating,
    Ready,
    Running,
    WaitingInteraction,
    Interrupted,
    Failed,
    Disconnected,
    Closed,
}

impl SessionStatus {
    pub const ALL_STATUS_TAGS: &'static [&'static str] = &[
        "status:creating",
        "status:ready",
        "status:running",
        "status:waiting_interaction",
        "status:interrupted",
        "status:failed",
        "status:disconnected",
        "status:closed",
    ];
    pub fn as_str(self) -> &'static str {
        &self.status_tag()[7..]
    }
    pub fn status_tag(self) -> &'static str {
        Self::ALL_STATUS_TAGS[self as usize]
    }
    pub fn is_turn_active(self) -> bool {
        matches!(self, Self::Running | Self::WaitingInteraction)
    }
    pub fn can_start_turn(self) -> bool {
        matches!(self, Self::Ready | Self::Interrupted | Self::Failed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionCheckpoint {
    pub checkpoint_id: String,
    pub session_id: String,
    pub turn_seq: u64,
    pub turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_ref: Option<String>,
    pub tape_seq: u64,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeSessionHandle {
    pub runtime_session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_checkpoint: Option<SessionCheckpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    FileRef {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        media_type: Option<String>,
    },
    BlobRef {
        sha256: String,
        media_type: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TurnInput {
    pub turn_id: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ContentBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_override: Option<String>,
}

impl TurnInput {
    pub fn new(turn_id: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            turn_id: turn_id.into(),
            prompt: prompt.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SteerInput {
    pub turn_id: String,
    pub prompt: String,
}

impl SteerInput {
    pub fn new(turn_id: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            turn_id: turn_id.into(),
            prompt: prompt.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    #[default]
    UserRequested,
    Timeout,
    QuotaExhausted,
    StopCircuitBreaker,
    Shutdown,
}

impl CancelReason {
    pub fn as_str(self) -> &'static str {
        [
            "user_requested",
            "timeout",
            "quota_exhausted",
            "stop_circuit_breaker",
            "shutdown",
        ][self as usize]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionPrompt {
    pub id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<QuestionOption>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub multi_select: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_free_text: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationMode {
    #[default]
    Form,
    Url,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InteractionPayload {
    Permission {
        tool_name: String,
        #[serde(default)]
        door: DoorClass,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default = "empty_obj")]
        input_preview: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Question {
        questions: Vec<QuestionPrompt>,
    },
    Elicitation {
        server_name: String,
        message: String,
        #[serde(default)]
        mode: ElicitationMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_schema: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionRequest {
    pub interaction_id: String,
    pub title: String,
    pub payload: InteractionPayload,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InteractionVerdict {
    AllowOnce,
    AlwaysAllow,
    Answer,
    Accept,
    Decline,
    Deny,
    Cancel,
    Timeout,
}

impl InteractionVerdict {
    pub fn inbox_status(self) -> &'static str {
        match self {
            Self::AllowOnce | Self::AlwaysAllow | Self::Answer | Self::Accept => "resolved",
            Self::Decline | Self::Deny => "denied",
            Self::Cancel => "cancelled",
            Self::Timeout => "expired",
        }
    }
    pub fn is_approved(self) -> bool {
        self.inbox_status() == "resolved"
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InteractionDecision {
    pub interaction_id: String,
    pub verdict: InteractionVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
}

impl InteractionDecision {
    pub fn with_verdict(id: impl Into<String>, verdict: InteractionVerdict) -> Self {
        Self {
            interaction_id: id.into(),
            verdict,
            updated_input: None,
            answers: BTreeMap::new(),
            content: None,
            reason: None,
            decided_by: None,
        }
    }
    pub fn allow_once(id: impl Into<String>) -> Self {
        Self::with_verdict(id, InteractionVerdict::AllowOnce)
    }
    pub fn always_allow(id: impl Into<String>) -> Self {
        Self::with_verdict(id, InteractionVerdict::AlwaysAllow)
    }
    pub fn answer(id: impl Into<String>, answers: BTreeMap<String, Vec<String>>) -> Self {
        Self {
            answers,
            ..Self::with_verdict(id, InteractionVerdict::Answer)
        }
    }
    pub fn accept(id: impl Into<String>, content: Option<Value>) -> Self {
        Self {
            content,
            ..Self::with_verdict(id, InteractionVerdict::Accept)
        }
    }
    pub fn decline(id: impl Into<String>, reason: Option<String>) -> Self {
        Self {
            reason,
            ..Self::with_verdict(id, InteractionVerdict::Decline)
        }
    }
    pub fn deny(id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            reason: Some(reason.into()),
            ..Self::with_verdict(id, InteractionVerdict::Deny)
        }
    }
    pub fn cancelled(id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            reason: Some(reason.into()),
            ..Self::with_verdict(id, InteractionVerdict::Cancel)
        }
    }
    pub fn timed_out(id: impl Into<String>, ms: u64) -> Self {
        Self {
            reason: Some(format!("timed out after {ms}ms")),
            ..Self::with_verdict(id, InteractionVerdict::Timeout)
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    #[default]
    Assistant,
    User,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallPhase {
    Started,
    Progress,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiffFileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffFileSummary {
    pub path: String,
    pub status: DiffFileStatus,
    #[serde(default)]
    pub additions: u32,
    #[serde(default)]
    pub deletions: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HookPhase {
    Started,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Spawned,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnCompletionStatus {
    Completed,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnFailureCode {
    AuthRequired,
    BillingExhausted,
    QuotaBlocked,
    OneWayDenied,
    ContextOverflow,
    Disconnected,
    Timeout,
    RuntimeError,
}

impl TurnFailureCode {
    pub fn never_auto_retry(self) -> bool {
        matches!(
            self,
            Self::AuthRequired | Self::BillingExhausted | Self::QuotaBlocked | Self::OneWayDenied
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnFailure {
    pub code: TurnFailureCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub retryable: bool,
}

impl TurnFailure {
    pub fn new(code: TurnFailureCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: false,
        }
    }
    pub fn normalized(mut self) -> Self {
        if self.code.never_auto_retry() {
            self.retryable = false;
        }
        self
    }
}

/// Normalized peer-agent runtime event stream (8 canonical variants).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    MessageDelta {
        #[serde(default)]
        role: MessageRole,
        delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
    },
    ThoughtDelta {
        delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
    },
    ToolCall {
        call_id: String,
        tool_name: String,
        phase: ToolCallPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        door: Option<DoorClass>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
        #[serde(default, skip_serializing_if = "is_false")]
        is_error: bool,
    },
    DiffUpdated {
        files: Vec<DiffFileSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unified_diff: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkpoint_id: Option<String>,
    },
    InteractionRequested {
        request: InteractionRequest,
    },
    HookFired {
        hook_name: String,
        phase: HookPhase,
        #[serde(default, skip_serializing_if = "is_false")]
        stop_hook_active: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        blocked: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    SubagentUpdated {
        subagent_id: String,
        status: SubagentStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    TurnCompleted {
        turn_id: String,
        status: TurnCompletionStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<TurnFailure>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Box<AgentUsageReport>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkpoint: Option<SessionCheckpoint>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentEventEnvelope {
    pub seq: u64,
    pub session_id: String,
    pub runtime_id: String,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub ts_ms: i64,
    pub event: AgentEvent,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageSourceKind {
    #[default]
    LiveTurn,
    HarnessTranscript,
    ProviderSyncApi,
    LegacyBackfill,
}

impl UsageSourceKind {
    pub fn precedence(self) -> u8 {
        [3, 2, 1, 0][self as usize]
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageContextTier {
    #[default]
    Standard,
    LongContext,
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageCostSource {
    RuntimeReported,
    PriceSchedule,
    SubscriptionShadow,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CredentialBinding {
    ApiKey {
        key_fp8: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
    },
    Subscription {
        account_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_tier: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        windows: Vec<String>,
    },
    Enterprise {
        pool_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DisjointTokenUsage {
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub tool_input_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    pub service_units: u64,
}

impl DisjointTokenUsage {
    pub fn cache_write_tokens(&self) -> u64 {
        self.cache_write_5m_tokens
            .saturating_add(self.cache_write_1h_tokens)
    }
    pub fn input_tokens(&self) -> u64 {
        self.uncached_input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens())
    }
    pub fn computed_total_tokens(&self) -> u64 {
        self.input_tokens()
            .saturating_add(self.output_tokens)
            .saturating_add(self.thinking_tokens)
    }
    pub fn effective_total_tokens(&self) -> u64 {
        self.total_tokens
            .unwrap_or_else(|| self.computed_total_tokens())
    }
    pub fn accumulate(&mut self, o: &Self) {
        let prev = self.effective_total_tokens();
        self.uncached_input_tokens = self
            .uncached_input_tokens
            .saturating_add(o.uncached_input_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(o.cache_read_tokens);
        self.cache_write_5m_tokens = self
            .cache_write_5m_tokens
            .saturating_add(o.cache_write_5m_tokens);
        self.cache_write_1h_tokens = self
            .cache_write_1h_tokens
            .saturating_add(o.cache_write_1h_tokens);
        self.output_tokens = self.output_tokens.saturating_add(o.output_tokens);
        self.thinking_tokens = self.thinking_tokens.saturating_add(o.thinking_tokens);
        self.tool_input_tokens = self.tool_input_tokens.saturating_add(o.tool_input_tokens);
        self.total_tokens = Some(prev.saturating_add(o.effective_total_tokens()));
        self.service_units = self.service_units.saturating_add(o.service_units);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UsageCost {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub billed_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow_usd: Option<f64>,
    pub cost_source: UsageCostSource,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UsageCallOutcome {
    pub duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "is_false")]
    pub rate_limited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UsageProvenance {
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub job: TokenJob,
    pub host: String,
    pub source_kind: UsageSourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsageTarget {
    pub runtime_id: String,
    pub provider_family: String,
    pub model: String,
    pub credential: CredentialBinding,
    #[serde(default)]
    pub effective_bucket_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secondary_bucket_keys: Vec<String>,
    #[serde(default)]
    pub context_tier: UsageContextTier,
    #[serde(default, skip_serializing_if = "is_false")]
    pub fast_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentUsageEvent {
    #[serde(default)]
    pub id: String,
    pub ts_ms: i64,
    #[serde(default)]
    pub dedup_key: String,
    pub provenance: UsageProvenance,
    pub target: UsageTarget,
    pub tokens: DisjointTokenUsage,
    #[serde(default)]
    pub cost: UsageCost,
    #[serde(default)]
    pub call: UsageCallOutcome,
    #[serde(default = "empty_obj", skip_serializing_if = "is_empty_obj")]
    pub extra: Value,
}

impl AgentUsageEvent {
    pub fn compute_id(dedup_key: &str) -> String {
        let mut h = Sha256::new();
        h.update(b"impromptu:agent_usage_event:v1:");
        h.update(dedup_key.as_bytes());
        let digest = h.finalize();
        let mut out = String::with_capacity(4 + 24);
        out.push_str("uev-");
        for b in &digest[..12] {
            let _ = write!(out, "{b:02x}");
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentUsageReport {
    pub provider_family: String,
    pub model: String,
    pub credential: CredentialBinding,
    pub tokens: DisjointTokenUsage,
    #[serde(default)]
    pub cost: UsageCost,
    #[serde(default)]
    pub call: UsageCallOutcome,
    #[serde(default)]
    pub source_kind: UsageSourceKind,
    #[serde(default)]
    pub context_tier: UsageContextTier,
    #[serde(default, skip_serializing_if = "is_false")]
    pub fast_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_profiles: Vec<QuotaProfile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_snapshots: Vec<QuotaSnapshot>,
    #[serde(default = "empty_obj", skip_serializing_if = "is_empty_obj")]
    pub extra: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeUsageSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub totals: DisjointTokenUsage,
    pub billed_usd: f64,
    pub shadow_usd: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<AgentUsageEvent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quota_profiles: Vec<QuotaProfile>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quota_snapshots: Vec<QuotaSnapshot>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmptyParams {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AckResult {
    pub ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSessionCall<T> {
    pub runtime_session_id: String,
    pub payload: T,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSessionIdParams {
    pub runtime_session_id: String,
}

pub fn agent_runtime_method_specs() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<EmptyParams, AgentRuntimeDescriptor>(METHOD_RUNTIME_DESCRIBE),
        MethodSpec::rpc::<AgentSessionSpec, RuntimeSessionHandle>(METHOD_RUNTIME_SESSION_OPEN),
        MethodSpec::rpc::<RuntimeSessionCall<TurnInput>, AckResult>(METHOD_RUNTIME_TURN_START),
        MethodSpec::rpc::<RuntimeSessionCall<SteerInput>, AckResult>(METHOD_RUNTIME_TURN_STEER),
        MethodSpec::rpc::<RuntimeSessionCall<CancelReason>, AckResult>(METHOD_RUNTIME_TURN_CANCEL),
        MethodSpec::rpc::<RuntimeSessionCall<InteractionDecision>, AckResult>(
            METHOD_RUNTIME_INTERACTION_REPLY,
        ),
        MethodSpec::rpc::<RuntimeSessionCall<SessionCheckpoint>, SessionCheckpoint>(
            METHOD_RUNTIME_SESSION_REVERT,
        ),
        MethodSpec::rpc::<RuntimeSessionIdParams, AckResult>(METHOD_RUNTIME_SESSION_CLOSE),
        MethodSpec::rpc::<RuntimeSessionIdParams, RuntimeUsageSnapshot>(
            METHOD_RUNTIME_USAGE_SNAPSHOT,
        ),
    ]
}

pub fn export_wire_schemas() -> BTreeMap<String, Value> {
    macro_rules! entries { ($($t:ident),+ $(,)?) => { BTreeMap::from([$((stringify!($t).into(), schema_for::<$t>())),+]) }; }
    entries![
        AgentCapabilities,
        AgentEvent,
        AgentEventEnvelope,
        AgentRuntimeDescriptor,
        AgentSessionSpec,
        AgentToolPolicy,
        AgentUsageEvent,
        AgentUsageReport,
        CredentialBinding,
        DefaultAgentPreset,
        InteractionDecision,
        InteractionRequest,
        QuotaProfile,
        QuotaSnapshot,
        RuntimeSessionHandle,
        RuntimeUsageSnapshot,
        SessionCheckpoint,
        SessionStatus,
        SteerInput,
        TurnInput,
    ]
}

pub fn wire_schema_bundle() -> Value {
    json!({
        "contract": AGENT_RUNTIME_CONTRACT, "version": AGENT_RUNTIME_CONTRACT_VERSION,
        "notification": NOTIFY_AGENT_EVENT, "methods": agent_runtime_method_specs(),
        "schemas": export_wire_schemas(),
    })
}
