//! Thin L1 session lifecycle coordinator ([`AgentCoordinator`]), Store `agent_session` &
//! `agent_tape` schemas, durable `runtime_session_id` mapping, Inbox broker, and [`UsageBridge`].

use crate::checkpoints::{
    agent_checkpoint_node_schema, CaptureCheckpointParams, CheckpointConfig, CheckpointError,
    CheckpointErrorCode, CheckpointManager, FileCheckpointManifest, FileRevertOutcome,
    NODE_KIND_AGENT_CHECKPOINT,
};
use crate::config::{normalize_agent_principal, AgentsConfigSet, ComposedAgentProfile, ConfigError};
use crate::hook_bridge::{
    default_bridge_runtime_root, parse_subscribed_hooks, sweep_stale_session_dirs,
    EphemeralSessionDir, HookBridge, HookBridgeDescriptor, HookBridgeParams, HookDispatcher,
};
use crate::inbox_broker::{
    permission_timeout_denial_decision, InboxBroker, InteractionContext, PendingInteractionInfo,
    PendingWaitOutcome, PolicyEvaluation, TurnContext, UnappliedDecisionRef,
    STOP_REASON_APPROVAL_PAUSED,
};
use crate::permission_policy::{
    classify_shell_permission, ShellPermissionMatch, DECIDED_BY_AUTO_ALLOW_PREFIX,
    EVENT_PERMISSION_AUTO_ALLOWED,
};
use crate::mcp_bridge::{
    compute_next_fire_ms, list_cron_triggers, persist_cron_trigger, register_bridge_node_kinds,
    CronTriggerRecord, CronTriggerStatus, McpBridge, McpBridgeDescriptor, McpBridgeParams,
    McpToolRegistry, McpWaitingHandler, SwarmSpawnRequest, EDGE_REPLIES_TO,
    IMPROMPTU_MCP_MOUNT_NAME, NODE_KIND_CRON_TRIGGER, NODE_KIND_TASK,
};
use crate::quota_wake::{
    advance_quota_reset_claim, can_wake_failure_for_quota_reset, cancel_session_quota_wakes,
    extract_quota_reset_signals, is_quota_reset_trigger, list_quota_auto_resumes,
    mark_quota_reset_wake_failed, schedule_quota_reset_wake, QuotaAutoResumePolicy,
    QuotaAutoResumeRecord, QuotaResetSignal, ScheduleQuotaWakeInput,
};
use crate::registry::{AgentEventSink, AgentRegistry, AgentRuntime};
use crate::rpc_runtime::{AgentEventRouter, RpcAgentRuntime, RpcAgentRuntimeCaller};
use crate::usage_bridge::{IngestOutcome, ReportContext, UsageBridge};
use crate::wire::{
    agent_origin, is_false, AgentCapabilities, AgentEvent, AgentEventEnvelope, AgentSessionSpec,
    AgentToolPolicy, AgentUsageEvent, AgentUsageReport, CancelReason, HookPhase,
    InteractionDecision, InteractionPayload, InteractionRequest, InteractionVerdict, McpMountSpec,
    RuntimeUsageSnapshot, SessionBridgeRefs,
    SessionCheckpoint, SessionIsolation, SessionOpenMode, SessionStatus, SteerInput,
    TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput,
};
use impromptu_core::lock_or_recover;
use crate::generate_random_uid as generate_store_uid;
use impromptu_core::redact::{redact_json, redact_secrets, REDACTED};
use impromptu_core::state::{
    epoch_now_ms, is_human_principal, register_known_node_kinds, register_typed_node_into,
    ActorHandleKind, Caller,
    CommitError, CommitOp, EdgeKind, EdgeSchema, FieldType, GraphSchemaProvider,
    GraphSchemaRegistry, GraphSchemaSink, Handle, NodeKind, NodeQuery, NodeSchema, Precondition,
    StoreBackend, StoreBackendExt, TypedNode,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const NODE_KIND_AGENT_SESSION: &str = "agent_session";
pub const NODE_KIND_AGENT_TAPE: &str = "agent_tape";
pub const BASELINE_CHECKPOINT_ID: &str = "ckpt-baseline-0";
pub const EDGE_ABOUT: &str = "about";
pub const EDGE_ASSIGNED_TO: &str = "assigned_to";
pub const EDGE_DEPENDS_ON: &str = "depends_on";
pub const EDGE_DERIVED_FROM: &str = "derived_from";
pub const EDGE_LEADS: &str = "leads";
pub const EDGE_RELATES_TO: &str = "relates_to";
pub const EDGE_SUBTASK_OF: &str = "subtask_of";
pub const EDGE_WORKING_ON: &str = "working_on";

fn clean(o: Option<String>) -> Option<String> {
    o.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}
fn req_str(f: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    (!s.is_empty())
        .then(|| s.into())
        .ok_or_else(|| format!("{f} must not be empty"))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentSessionRecord {
    pub session_id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standing_deploy: Option<String>,
    pub runtime_id: String,
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_turn: Option<u64>,
    pub status: SessionStatus,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribed_hooks: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mcp_bridge_enabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hook_bridge_enabled: bool,
    pub isolation: SessionIsolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default)]
    pub spawn_depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    #[serde(default)]
    pub turn_count: u64,
    #[serde(default)]
    pub last_tape_seq: u64,
    #[serde(default)]
    pub stop_continuations: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stop_circuit_open: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkpoints: Vec<SessionCheckpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted_to_checkpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<TurnFailure>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at_ms: Option<i64>,
}

impl AgentSessionRecord {
    /// Bare agent principal used for session-scoped Store/MCP actions (`principal` or `agent_id`).
    pub fn effective_principal(&self) -> &str {
        self.principal.as_deref().unwrap_or(&self.agent_id)
    }

    fn creating(session_id: String, p: &ComposedAgentProfile, cwd: String, now: i64) -> Self {
        Self {
            session_id,
            agent_id: p.agent_id.clone(),
            principal: None,
            standing_deploy: None,
            runtime_id: p.runtime_id.clone(),
            origin: agent_origin(&p.runtime_id),
            runtime_session_id: None,
            parent_session_id: None,
            forked_from_turn: None,
            status: SessionStatus::Creating,
            cwd,
            model: p.model.clone(),
            effort: p.effort.clone(),
            mcp_capabilities: p.mcp_capabilities.clone(),
            subscribed_hooks: vec![],
            mcp_bridge_enabled: false,
            hook_bridge_enabled: false,
            isolation: p.isolation,
            account_id: p.account_id.clone(),
            task_id: None,
            thread_id: None,
            assignee: None,
            spawn_depth: 0,
            active_turn_id: None,
            turn_count: 0,
            last_tape_seq: 0,
            stop_continuations: 0,
            stop_circuit_open: false,
            checkpoints: vec![],
            reverted_to_checkpoint: None,
            last_error: None,
            created_at_ms: now,
            updated_at_ms: now,
            closed_at_ms: None,
        }
    }
}

impl TypedNode for AgentSessionRecord {
    const KIND: &'static str = NODE_KIND_AGENT_SESSION;
    fn schema() -> NodeSchema {
        let str_f = [
            "session_id",
            "agent_id",
            "runtime_id",
            "origin",
            "status",
            "cwd",
        ];
        let mut s = NodeSchema::new(NodeKind::new(NODE_KIND_AGENT_SESSION).expect("valid kind"))
            .with_required_fields([
                "session_id",
                "agent_id",
                "runtime_id",
                "origin",
                "status",
                "cwd",
                "created_at_ms",
                "updated_at_ms",
            ])
            .with_field_type("created_at_ms", FieldType::Integer)
            .with_field_type("updated_at_ms", FieldType::Integer)
            .with_allowed_status_tags(SessionStatus::ALL_STATUS_TAGS.iter().copied())
            .with_require_status_tag(true);
        for f in str_f {
            s = s.with_field_type(f, FieldType::NonEmptyString);
        }
        s
    }
    fn extra_tags(&self) -> Vec<String> {
        vec![
            self.status.status_tag().into(),
            format!("runtime:{}", self.runtime_id),
            format!("agent_session:{}", self.session_id),
        ]
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AgentGraphSchemas;

impl GraphSchemaProvider for AgentGraphSchemas {
    fn register_graph_schemas(&self, sink: &mut dyn GraphSchemaSink) -> Result<(), String> {
        register_known_node_kinds([
            NODE_KIND_AGENT_SESSION,
            NODE_KIND_AGENT_TAPE,
            NODE_KIND_AGENT_CHECKPOINT,
            crate::command_loop::AGENT_COMMAND_KIND,
        ]);
        register_bridge_node_kinds();
        register_typed_node_into::<AgentSessionRecord>(sink)?;
        sink.register_node(agent_checkpoint_node_schema()?)?;
        crate::command_loop::register_agent_command_graph_schema_into(sink)?;
        let mut ts = NodeSchema::new(NodeKind::new(NODE_KIND_AGENT_TAPE).expect("valid kind"))
            .with_required_fields([
                "seq",
                "session_id",
                "runtime_id",
                "origin",
                "ts_ms",
                "event",
            ])
            .with_field_type("seq", FieldType::Integer)
            .with_field_type("ts_ms", FieldType::Integer)
            .with_field_type("event", FieldType::Object);
        for f in ["session_id", "runtime_id", "origin"] {
            ts = ts.with_field_type(f, FieldType::NonEmptyString);
        }
        sink.register_node(ts)?;
        coordinator_ops::register_shared_edge_schemas(sink)
    }
}

pub fn register_agent_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    AgentGraphSchemas.register_graph_schemas(reg)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CreateSessionRequest {
    pub agent_id: String,
    pub cwd: String,
    /// Optional bare or `agent:<id>` principal overriding `agent_id` for MCP/Store calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_override: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_mounts: Vec<McpMountSpec>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscribed_hooks: Vec<String>,
    /// Spin up an ephemeral loopback `impromptu` MCP server for this session (overrides auto default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_mcp_bridge: Option<bool>,
    /// Spin up an ephemeral non-clobbering hook bridge for this session (overrides auto default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_hook_bridge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    pub spawn_depth: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_config_override: Option<Value>,
}

impl CreateSessionRequest {
    pub fn new(agent_id: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            cwd: cwd.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ResumeSessionRequest {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd_override: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mcp_mounts: Vec<McpMountSpec>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscribed_hooks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_mcp_bridge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_hook_bridge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_config_override: Option<Value>,
}

impl ResumeSessionRequest {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ForkSessionRequest {
    pub parent_session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_turn: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd_override: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id_override: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_mcp_bridge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_hook_bridge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_config_override: Option<Value>,
}

impl ForkSessionRequest {
    pub fn new(parent_session_id: impl Into<String>) -> Self {
        Self {
            parent_session_id: parent_session_id.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnOutcome {
    pub session_id: String,
    pub turn_id: String,
    pub status: TurnCompletionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<TurnFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<SessionCheckpoint>,
}

pub struct TurnHandle {
    session_id: String,
    turn_id: String,
    rx: oneshot::Receiver<TurnOutcome>,
}

impl TurnHandle {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }
    pub async fn wait(self) -> Result<TurnOutcome, String> {
        self.rx
            .await
            .map_err(|_| format!("turn '{}' on '{}' dropped", self.turn_id, self.session_id))
    }
}

/// Coordinator-level options for the ephemeral per-session loopback `impromptu` MCP server and
/// non-clobbering hook bridge.
#[derive(Clone)]
pub struct CoordinatorBridgeConfig {
    /// Automatically spin up the loopback `impromptu` MCP server on `Create`/`Resume`/`Fork`
    /// when `capabilities.mcp_attach` is true, `mcp_capabilities` is non-empty, and the caller
    /// did not supply a custom `"impromptu"` mount (default: `true`).
    pub auto_mcp_bridge: bool,
    /// Automatically spin up the ephemeral `0600` hook bridge on `Create`/`Resume`/`Fork` when
    /// `capabilities.hooks` is true and either `subscribed_hooks` or [`Self::hook_dispatcher`] is
    /// non-empty (default: `true`).
    pub auto_hook_bridge: bool,
    /// Isolated parent directory for ephemeral `0700` per-session directories (`session-<id>/`).
    /// Defaults to `$IMP_RUNTIME_DIR/agents` or a process-isolated directory under `/tmp` — never
    /// touches `~/.claude/settings.json`, `~/.codex/config.toml`, or repository hooks.
    pub runtime_root: Option<PathBuf>,
    /// Sweep orphaned `session-*` directories under `runtime_root` on coordinator startup.
    pub sweep_stale_on_init: bool,
    /// Capability-grouped non-`fs`/`shell` host tool registry exposed over loopback MCP.
    pub mcp_registry: McpToolRegistry,
    /// In-process hook dispatcher invoked on every bridged hook callback (`Allow`/`Block`/`Modify`).
    pub hook_dispatcher: HookDispatcher,
    /// Optional 32-byte Store auth secret for minting per-session delegated Store tag tokens.
    pub store_auth_secret: Option<[u8; 32]>,
    /// Optional Store auth scope paired with [`Self::store_auth_secret`].
    pub store_auth_scope: Option<String>,
    /// Store tags delegated to session `agent:<agent_id>` principals when `store_auth_secret` is set.
    pub delegated_tags: Vec<String>,
    /// Extra literal secrets scrubbed from all MCP tool outputs and hook payloads alongside
    /// [`impromptu_core::redact`] and per-session bridge tokens.
    pub extra_redacted_literals: Vec<String>,
    /// Optional host/L2 delegate for `store_reply` `waiting_on` and `set_waiting_on` MCP calls.
    pub waiting_handler: Option<Arc<dyn McpWaitingHandler>>,
    /// File-level checkpoint snapshot limits and enable toggle.
    pub checkpoint_config: CheckpointConfig,
    /// Optional explicit parent directory for content-addressed `0700`/`0600` file checkpoint blobs.
    /// Defaults to `<store_dir>/agent_checkpoints` for file-backed stores (keeping `runtime_root`
    /// reserved exclusively for ephemeral `session-*` bridge directories).
    pub checkpoint_root: Option<PathBuf>,
}

impl Default for CoordinatorBridgeConfig {
    fn default() -> Self {
        Self {
            auto_mcp_bridge: true,
            auto_hook_bridge: true,
            runtime_root: None,
            sweep_stale_on_init: true,
            mcp_registry: McpToolRegistry::default(),
            hook_dispatcher: HookDispatcher::new(),
            store_auth_secret: None,
            store_auth_scope: None,
            delegated_tags: Vec::new(),
            extra_redacted_literals: Vec::new(),
            waiting_handler: None,
            checkpoint_config: CheckpointConfig::default(),
            checkpoint_root: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RevertSessionResult {
    pub session: AgentSessionRecord,
    pub checkpoint: SessionCheckpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_revert: Option<FileRevertOutcome>,
}

impl fmt::Debug for CoordinatorBridgeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoordinatorBridgeConfig")
            .field("auto_mcp_bridge", &self.auto_mcp_bridge)
            .field("auto_hook_bridge", &self.auto_hook_bridge)
            .field("runtime_root", &self.runtime_root)
            .field("sweep_stale_on_init", &self.sweep_stale_on_init)
            .field(
                "store_auth_secret",
                &self.store_auth_secret.as_ref().map(|_| REDACTED),
            )
            .field("store_auth_scope", &self.store_auth_scope)
            .field("delegated_tags", &self.delegated_tags)
            .field(
                "extra_redacted_literals_count",
                &self.extra_redacted_literals.len(),
            )
            .finish()
    }
}

/// Active ephemeral loopback MCP and hook bridge descriptors for an open session (redacted `Debug`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionBridgeDescriptors {
    pub mcp: Option<McpBridgeDescriptor>,
    pub hook: Option<HookBridgeDescriptor>,
}

/// Outcome of firing a durable `cron_trigger` node to wake (via `Resume` if closed/disconnected)
/// and start a turn on its target `agent_session`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CronWakeOutcome {
    pub trigger_id: String,
    pub session_id: String,
    pub resumed: bool,
    pub turn_id: String,
    pub fire_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire_at_ms: Option<i64>,
    pub status: CronTriggerStatus,
    pub turn_outcome: TurnOutcome,
}

/// Background durable `cron_trigger` wake-and-resume scheduler handle; cancels cleanly on shutdown or `Drop`.
pub struct CronWakeLoopHandle {
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl CronWakeLoopHandle {
    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for CronWakeLoopHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Upper bound on waiting for a peer runtime's `cancel_turn` RPC so a wedged CLI cannot stall
/// `session.turn_cancel` indefinitely.
const DEFAULT_RUNTIME_CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_AUDIT_COMMAND_CHARS: usize = 512;

/// Snapshot of an active turn's most recent meaningful progress for no-progress watchdogs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnProgressSnapshot {
    pub turn_id: String,
    pub last_progress_at: tokio::time::Instant,
    pub last_progress_ms: i64,
    pub waiting_interaction: bool,
}

fn is_meaningful_turn_progress(event: &AgentEvent) -> bool {
    match event {
        AgentEvent::MessageDelta { delta, .. } | AgentEvent::ThoughtDelta { delta, .. } => {
            !delta.is_empty()
        }
        AgentEvent::ToolCall { .. }
        | AgentEvent::DiffUpdated { .. }
        | AgentEvent::InteractionRequested { .. }
        | AgentEvent::SubagentUpdated { .. }
        | AgentEvent::TurnCompleted { .. } => true,
        AgentEvent::HookFired { .. } => false,
    }
}

struct ActiveTurn {
    turn_id: String,
    cancel: CancellationToken,
    done_tx: Option<oneshot::Sender<TurnOutcome>>,
    last_progress_at: tokio::time::Instant,
    last_progress_ms: i64,
}

struct LiveSession {
    runtime_session_id: String,
    runtime: Arc<dyn AgentRuntime>,
    tool_policy: AgentToolPolicy,
    max_stop_continuations: u32,
    session_cancel: CancellationToken,
    tape_seq: u64,
    active_turn: Option<ActiveTurn>,
    mcp_bridge: Option<McpBridge>,
    hook_bridge: Option<HookBridge>,
}

impl LiveSession {
    fn revoke_bridges(&self) {
        if let Some(ref m) = self.mcp_bridge {
            m.revoke();
        }
        if let Some(ref h) = self.hook_bridge {
            h.revoke();
        }
    }

    async fn shutdown_bridges(&mut self) {
        if let Some(m) = self.mcp_bridge.take() {
            m.shutdown().await;
        }
        if let Some(h) = self.hook_bridge.take() {
            h.shutdown().await;
        }
    }

    fn bridge_descriptors(&self) -> SessionBridgeDescriptors {
        SessionBridgeDescriptors {
            mcp: self.mcp_bridge.as_ref().map(|b| b.descriptor().clone()),
            hook: self.hook_bridge.as_ref().map(|b| b.descriptor().clone()),
        }
    }
}

struct OpenLiveParams<'a> {
    rec: AgentSessionRecord,
    profile: &'a ComposedAgentProfile,
    runtime: Arc<dyn AgentRuntime>,
    open_mode: SessionOpenMode,
    mcp_mounts: Vec<McpMountSpec>,
    subscribed_hooks: Vec<String>,
    enable_mcp_bridge: Option<bool>,
    enable_hook_bridge: Option<bool>,
    max_stop_continuations: u32,
    runtime_config: Value,
    inject_standing_prompt: bool,
}

struct CoordinatorInner {
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    host: String,
    registry: AgentRegistry,
    inbox: InboxBroker,
    usage: UsageBridge,
    checkpoints: CheckpointManager,
    ephemeral_checkpoint_root: Option<PathBuf>,
    event_router: AgentEventRouter,
    rpc_runtimes: Mutex<BTreeMap<String, String>>,
    rpc_runtime_generations: Mutex<BTreeMap<String, String>>,
    rpc_runtimes_synced: AtomicBool,
    standing_guards: Mutex<BTreeMap<String, String>>,
    waiting_handler: Mutex<Option<Arc<dyn McpWaitingHandler>>>,
    bridges: CoordinatorBridgeConfig,
    runtime_root: PathBuf,
    live: Mutex<BTreeMap<String, LiveSession>>,
    next_num: AtomicU64,
    event_tx: broadcast::Sender<AgentEventEnvelope>,
}

impl Drop for CoordinatorInner {
    fn drop(&mut self) {
        let drained: Vec<LiveSession> = std::mem::take(&mut *lock_or_recover(&self.live))
            .into_values()
            .collect();
        for mut l in drained {
            l.session_cancel.cancel();
            l.revoke_bridges();
            drop(l.mcp_bridge.take());
            drop(l.hook_bridge.take());
        }
        if let Some(dir) = &self.ephemeral_checkpoint_root {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[derive(Clone)]
pub struct AgentCoordinator {
    inner: Arc<CoordinatorInner>,
}

/// Converts an `Arc<dyn StoreBackend>` or concrete `Arc<T: StoreBackend + 'static>` into an
/// `Arc<dyn StoreBackend>` without defeating type inference on `Arc::clone(&store)`.
pub trait IntoStoreBackend {
    fn into_store_backend(self) -> Arc<dyn StoreBackend>;
}

impl IntoStoreBackend for Arc<dyn StoreBackend> {
    fn into_store_backend(self) -> Arc<dyn StoreBackend> {
        self
    }
}

impl<T: StoreBackend + 'static> IntoStoreBackend for Arc<T> {
    fn into_store_backend(self) -> Arc<dyn StoreBackend> {
        self
    }
}

impl AgentCoordinator {
    fn from_weak(weak: &Weak<CoordinatorInner>) -> Option<Self> {
        weak.upgrade().map(|inner| Self { inner })
    }

    pub fn new(store: impl IntoStoreBackend, caller: Caller) -> Result<Self, String> {
        Self::with_components(
            store,
            caller,
            AgentRegistry::new(),
            UsageBridge::new(),
            "local",
        )
    }
    pub fn with_config(
        store: impl IntoStoreBackend,
        caller: Caller,
        cfg: AgentsConfigSet,
    ) -> Result<Self, String> {
        Self::with_components(
            store,
            caller,
            AgentRegistry::with_config(cfg).map_err(|e| e.to_string())?,
            UsageBridge::new(),
            "local",
        )
    }
    pub fn with_bridge_config(
        store: impl IntoStoreBackend,
        caller: Caller,
        cfg: AgentsConfigSet,
        bridges: CoordinatorBridgeConfig,
    ) -> Result<Self, String> {
        Self::with_components_and_bridges(
            store,
            caller,
            AgentRegistry::with_config(cfg).map_err(|e| e.to_string())?,
            UsageBridge::new(),
            "local",
            bridges,
        )
    }
    pub fn with_components(
        store: impl IntoStoreBackend,
        caller: Caller,
        registry: AgentRegistry,
        usage: UsageBridge,
        host: impl Into<String>,
    ) -> Result<Self, String> {
        Self::with_components_and_bridges(
            store,
            caller,
            registry,
            usage,
            host,
            CoordinatorBridgeConfig::default(),
        )
    }
    pub fn with_components_and_bridges(
        store: impl IntoStoreBackend,
        caller: Caller,
        registry: AgentRegistry,
        usage: UsageBridge,
        host: impl Into<String>,
        bridges: CoordinatorBridgeConfig,
    ) -> Result<Self, String> {
        let store = store.into_store_backend();
        register_known_node_kinds([
            NODE_KIND_AGENT_SESSION,
            NODE_KIND_AGENT_TAPE,
            NODE_KIND_AGENT_CHECKPOINT,
        ]);
        register_bridge_node_kinds();
        let runtime_root = bridges
            .runtime_root
            .clone()
            .unwrap_or_else(default_bridge_runtime_root);
        let mut ephemeral_checkpoint_root = None;
        let checkpoint_root = bridges.checkpoint_root.clone().unwrap_or_else(|| {
            store
                .path()
                .and_then(|p| p.parent())
                .map(|dir| dir.join("agent_checkpoints"))
                .unwrap_or_else(|| {
                    let dir = std::env::temp_dir().join(format!(
                        "impromptu-agent-ckpts-{}-{:x}",
                        std::process::id(),
                        Arc::as_ptr(&store) as *const () as usize
                    ));
                    ephemeral_checkpoint_root = Some(dir.clone());
                    dir
                })
        });
        let checkpoints = CheckpointManager::new(&checkpoint_root, bridges.checkpoint_config);
        if bridges.sweep_stale_on_init {
            let _ = sweep_stale_session_dirs(&runtime_root, &BTreeSet::new());
        }
        let coord_cfg = registry.coordinator_config();
        let inbox = InboxBroker::new(
            store.clone(),
            caller.clone(),
            coord_cfg.default_interaction_timeout_ms,
        );
        inbox.set_permission_policy(coord_cfg.permission_policy);
        let (event_tx, _) = broadcast::channel(512);
        let seed = store
            .node_query(NodeQuery {
                tags: vec![NODE_KIND_AGENT_SESSION.into()],
                ..Default::default()
            })
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|n| n.id.strip_prefix("asess-")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        Ok(Self {
            inner: Arc::new(CoordinatorInner {
                store,
                caller,
                host: host.into(),
                registry,
                inbox,
                usage,
                checkpoints,
                ephemeral_checkpoint_root,
                event_router: AgentEventRouter::new(),
                rpc_runtimes: Mutex::new(BTreeMap::new()),
                rpc_runtime_generations: Mutex::new(BTreeMap::new()),
                rpc_runtimes_synced: AtomicBool::new(false),
                standing_guards: Mutex::new(BTreeMap::new()),
                waiting_handler: Mutex::new(bridges.waiting_handler.clone()),
                bridges,
                runtime_root,
                live: Mutex::new(BTreeMap::new()),
                next_num: AtomicU64::new(seed),
                event_tx,
            }),
        })
    }

    pub fn store(&self) -> &Arc<dyn StoreBackend> {
        &self.inner.store
    }
    pub fn registry(&self) -> &AgentRegistry {
        &self.inner.registry
    }
    pub fn inbox_broker(&self) -> &InboxBroker {
        &self.inner.inbox
    }
    pub fn usage_bridge(&self) -> &UsageBridge {
        &self.inner.usage
    }
    pub fn mcp_tool_registry(&self) -> &McpToolRegistry {
        &self.inner.bridges.mcp_registry
    }
    pub fn waiting_handler(&self) -> Option<Arc<dyn McpWaitingHandler>> {
        lock_or_recover(&self.inner.waiting_handler).clone()
    }
    pub fn set_waiting_handler(&self, handler: Arc<dyn McpWaitingHandler>) {
        *lock_or_recover(&self.inner.waiting_handler) = Some(handler);
    }
    pub(crate) fn set_waiting_handler_if_unset(&self, handler: Arc<dyn McpWaitingHandler>) {
        let mut slot = lock_or_recover(&self.inner.waiting_handler);
        if slot.is_none() {
            *slot = Some(handler);
        }
    }
    pub fn hook_dispatcher(&self) -> &HookDispatcher {
        &self.inner.bridges.hook_dispatcher
    }
    pub fn bridge_runtime_root(&self) -> &std::path::Path {
        &self.inner.runtime_root
    }
    pub fn checkpoint_manager(&self) -> &CheckpointManager {
        &self.inner.checkpoints
    }
    fn file_checkpoints_active(&self) -> bool {
        self.inner.checkpoints.config().enabled
            && self
                .inner
                .registry
                .coordinator_config()
                .file_checkpoints_enabled
    }
    pub fn event_router(&self) -> &AgentEventRouter {
        &self.inner.event_router
    }
    pub fn quota_auto_resume_policy(&self) -> QuotaAutoResumePolicy {
        self.inner
            .registry
            .coordinator_config()
            .quota_auto_resume_policy()
    }
    /// Returns the active ephemeral loopback MCP and hook bridge descriptors for an open session,
    /// or `None` once the session has closed, disconnected, or never opened.
    pub fn session_bridges(&self, session_id: &str) -> Option<SessionBridgeDescriptors> {
        lock_or_recover(&self.inner.live)
            .get(session_id.trim())
            .map(LiveSession::bridge_descriptors)
    }
    /// Sweeps orphaned `session-*` directories under [`Self::bridge_runtime_root`] that do not
    /// belong to any currently open session (crash-recovery hygiene).
    pub fn sweep_orphan_bridge_dirs(&self) -> Result<usize, String> {
        let active: BTreeSet<String> = lock_or_recover(&self.inner.live).keys().cloned().collect();
        sweep_stale_session_dirs(&self.inner.runtime_root, &active)
    }
    pub fn subscribe_events(&self) -> broadcast::Receiver<AgentEventEnvelope> {
        self.inner.event_tx.subscribe()
    }
    pub fn register_runtime(&self, rt: Arc<dyn AgentRuntime>) -> Result<(), ConfigError> {
        self.inner.registry.register_runtime(rt)
    }
    pub fn ingest_usage_event(
        &self,
        origin: &str,
        ev: AgentUsageEvent,
    ) -> Result<IngestOutcome, String> {
        self.inner.usage.ingest_event(origin, ev)
    }
    pub fn resolve_interaction(
        &self,
        iid: &str,
        d: InteractionDecision,
    ) -> Result<PendingInteractionInfo, String> {
        self.resolve_interaction_as(&self.inner.caller, iid, d)
    }
    pub fn resolve_interaction_as(
        &self,
        caller: &Caller,
        iid: &str,
        d: InteractionDecision,
    ) -> Result<PendingInteractionInfo, String> {
        let target = self.inner.inbox.pending_session_target(iid);
        let res = self.inner.inbox.resolve_as(caller, iid, d);
        match &res {
            Ok(info) => {
                self.restore_running_if_idle(&info.session_id, Some(info.turn_id.as_deref()));
            }
            Err(_) => {
                if let Some((sid, tid)) = target {
                    self.restore_running_if_idle(&sid, Some(tid.as_deref()));
                }
            }
        }
        res
    }
    pub fn apply_config(&self, cfg: AgentsConfigSet) -> Result<(), ConfigError> {
        self.inner.registry.apply_config(cfg)?;
        let coord_cfg = self.inner.registry.coordinator_config();
        self.inner
            .inbox
            .set_default_timeout_ms(coord_cfg.default_interaction_timeout_ms);
        self.inner
            .inbox
            .set_permission_policy(coord_cfg.permission_policy);
        Ok(())
    }

    /// Returns the most recent meaningful progress snapshot for `session_id`'s active turn.
    pub fn active_turn_progress(&self, session_id: &str) -> Option<TurnProgressSnapshot> {
        let (turn_id, last_progress_at, last_progress_ms) = {
            let g = lock_or_recover(&self.inner.live);
            let a = g.get(session_id)?.active_turn.as_ref()?;
            (a.turn_id.clone(), a.last_progress_at, a.last_progress_ms)
        };
        Some(TurnProgressSnapshot {
            turn_id,
            last_progress_at,
            last_progress_ms,
            waiting_interaction: self.inner.inbox.has_active_for_session(session_id),
        })
    }

    pub(crate) fn touch_turn_progress(&self, session_id: &str, turn_id: Option<&str>) {
        let now_inst = tokio::time::Instant::now();
        let now_ms = epoch_now_ms();
        let mut g = lock_or_recover(&self.inner.live);
        if let Some(a) = g.get_mut(session_id).and_then(|l| l.active_turn.as_mut()) {
            if turn_id.is_none_or(|t| t == a.turn_id) {
                a.last_progress_at = now_inst;
                a.last_progress_ms = now_ms;
            }
        }
    }

    pub async fn create_session(
        &self,
        req: CreateSessionRequest,
    ) -> Result<AgentSessionRecord, String> {
        self.create_session_with_parent(req, None).await
    }

    async fn create_session_with_parent(
        &self,
        req: CreateSessionRequest,
        parent_session_id: Option<String>,
    ) -> Result<AgentSessionRecord, String> {
        self.create_session_inner(req, parent_session_id, None, false)
            .await
    }

    async fn create_session_inner(
        &self,
        req: CreateSessionRequest,
        parent_session_id: Option<String>,
        standing_deploy: Option<String>,
        inject_standing_prompt: bool,
    ) -> Result<AgentSessionRecord, String> {
        let cwd = req_str("cwd", &req.cwd)?;
        let principal = clean(req.principal)
            .map(|p| normalize_agent_principal(&p))
            .transpose()?;
        let cc = self.inner.registry.coordinator_config();
        if req.spawn_depth > cc.max_spawn_depth {
            return Err(format!(
                "spawn_depth {} > max_spawn_depth {}",
                req.spawn_depth, cc.max_spawn_depth
            ));
        }
        let (p, rt, rcfg) = self
            .inner
            .registry
            .resolve_for_session(&req.agent_id, req.runtime_config_override.as_ref())
            .map_err(|e| e.to_string())?;
        let mounts = attenuate_mounts(&p, &req.mcp_mounts)?;
        let sid = format!(
            "asess-{:06}",
            self.inner.next_num.fetch_add(1, Ordering::Relaxed)
        );
        let mut rec = AgentSessionRecord::creating(sid, &p, cwd, epoch_now_ms());
        rec.principal = principal;
        rec.standing_deploy = standing_deploy;
        if let Some(m) = clean(req.model_override) {
            rec.model = Some(m);
        }
        if let Some(e) = clean(req.effort_override) {
            rec.effort = Some(e);
        }
        rec.parent_session_id = parent_session_id;
        rec.task_id = clean(req.task_id);
        rec.thread_id = clean(req.thread_id);
        rec.assignee = clean(req.assignee)
            .map(|a| parse_assignee_handle(&a).map(|h| h.as_str()))
            .transpose()?;
        rec.spawn_depth = req.spawn_depth;
        self.insert_session_async(&rec).await?;
        self.open_live(OpenLiveParams {
            rec,
            profile: &p,
            runtime: rt,
            open_mode: SessionOpenMode::Create,
            mcp_mounts: mounts,
            subscribed_hooks: req.subscribed_hooks,
            enable_mcp_bridge: req.enable_mcp_bridge,
            enable_hook_bridge: req.enable_hook_bridge,
            max_stop_continuations: cc.max_stop_continuations,
            runtime_config: rcfg,
            inject_standing_prompt,
        })
        .await
    }

    pub async fn resume_session(
        &self,
        req: ResumeSessionRequest,
    ) -> Result<AgentSessionRecord, String> {
        self.resume_session_inner(req, false, false).await
    }

    pub(super) async fn resume_session_inner(
        &self,
        req: ResumeSessionRequest,
        from_quota_wake: bool,
        sync_profile_model: bool,
    ) -> Result<AgentSessionRecord, String> {
        let sid = req_str("session_id", &req.session_id)?;
        let mut rec = self.require_session_async(&sid).await?;
        if rec.status.is_turn_active() {
            return Err(format!(
                "cannot resume active agent_session '{sid}' ({})",
                rec.status.as_str()
            ));
        }
        let native = rec
            .runtime_session_id
            .clone()
            .ok_or_else(|| format!("'{sid}' lacks runtime_session_id"))?;
        let (p, rt, rcfg) = self
            .inner
            .registry
            .resolve_for_session(&rec.agent_id, req.runtime_config_override.as_ref())
            .map_err(|e| e.to_string())?;
        if p.runtime_id != rec.runtime_id {
            return Err(format!("runtime mismatch resuming '{sid}'"));
        }
        require_cap(&rt, "resume", |c| c.resume)?;
        let mounts = attenuate_mounts(&p, &req.mcp_mounts)?;
        if let Some(c) = clean(req.cwd_override) {
            rec.cwd = c;
        }
        if sync_profile_model {
            rec.model.clone_from(&p.model);
        }
        let prev = lock_or_recover(&self.inner.live).remove(&sid);
        if let Some(mut old) = prev {
            old.session_cancel.cancel();
            old.revoke_bridges();
            old.shutdown_bridges().await;
        }
        let subscribed_hooks = if req.subscribed_hooks.is_empty() && rec.hook_bridge_enabled {
            rec.subscribed_hooks.clone()
        } else {
            req.subscribed_hooks
        };
        let enable_mcp_bridge = req.enable_mcp_bridge.or_else(|| {
            (rec.mcp_bridge_enabled
                && !mounts.iter().any(|m| m.name == IMPROMPTU_MCP_MOUNT_NAME)
                && rt.descriptor().capabilities.mcp_attach)
                .then_some(true)
        });
        let enable_hook_bridge = req.enable_hook_bridge.or_else(|| {
            (rec.hook_bridge_enabled && rt.descriptor().capabilities.hooks).then_some(true)
        });
        let max_s = self
            .inner
            .registry
            .coordinator_config()
            .max_stop_continuations;
        let inject_standing_prompt = rec.standing_deploy.is_some();
        let resumed = self
            .open_live(OpenLiveParams {
                rec,
                profile: &p,
                runtime: rt,
                open_mode: SessionOpenMode::Resume {
                    runtime_session_id: native,
                },
                mcp_mounts: mounts,
                subscribed_hooks,
                enable_mcp_bridge,
                enable_hook_bridge,
                max_stop_continuations: max_s,
                runtime_config: rcfg,
                inject_standing_prompt,
            })
            .await?;
        if !from_quota_wake {
            self.cancel_quota_wakes_async(&sid, "manual_resume", true, epoch_now_ms())
                .await;
        }
        Ok(resumed)
    }

    pub async fn fork_session(
        &self,
        req: ForkSessionRequest,
    ) -> Result<AgentSessionRecord, String> {
        let pid = req_str("parent_session_id", &req.parent_session_id)?;
        let par = self.require_session_async(&pid).await?;
        let native = par
            .runtime_session_id
            .clone()
            .ok_or_else(|| format!("'{pid}' lacks runtime_session_id"))?;
        if req.at_turn.is_some_and(|t| t > par.turn_count) {
            return Err(format!(
                "fork at_turn > parent turn_count {}",
                par.turn_count
            ));
        }
        let aid = clean(req.agent_id_override).unwrap_or_else(|| par.agent_id.clone());
        let (p, rt, rcfg) = self
            .inner
            .registry
            .resolve_for_session(&aid, req.runtime_config_override.as_ref())
            .map_err(|e| e.to_string())?;
        if p.runtime_id != par.runtime_id {
            return Err(format!("cannot fork '{pid}' across runtimes"));
        }
        require_cap(&rt, "fork", |c| c.fork)?;
        let cid = format!(
            "asess-{:06}",
            self.inner.next_num.fetch_add(1, Ordering::Relaxed)
        );
        let ft = req.at_turn.unwrap_or(par.turn_count);
        let mut child = AgentSessionRecord::creating(
            cid.clone(),
            &p,
            clean(req.cwd_override).unwrap_or(par.cwd),
            epoch_now_ms(),
        );
        child.principal = par.principal.clone();
        child.parent_session_id = Some(pid.clone());
        child.forked_from_turn = Some(ft);
        child.turn_count = ft;
        child.model = child.model.or(par.model);
        child.effort = child.effort.or(par.effort);
        child.account_id = child.account_id.or(par.account_id);
        child.spawn_depth = par.spawn_depth;
        child.task_id = clean(req.task_id).or(par.task_id);
        child.thread_id = clean(req.thread_id);
        child.checkpoints = par
            .checkpoints
            .into_iter()
            .filter(|c| c.turn_seq <= ft)
            .map(|mut c| {
                c.session_id = cid.clone();
                c
            })
            .collect();
        let par_hooks = par.subscribed_hooks.clone();
        self.insert_session_async(&child).await?;
        let mode = SessionOpenMode::Fork {
            parent_session_id: Some(pid),
            runtime_session_id: native,
            at_turn: Some(ft),
        };
        let max_s = self
            .inner
            .registry
            .coordinator_config()
            .max_stop_continuations;
        self.open_live(OpenLiveParams {
            rec: child,
            profile: &p,
            runtime: rt,
            open_mode: mode,
            mcp_mounts: vec![],
            subscribed_hooks: par_hooks,
            enable_mcp_bridge: req.enable_mcp_bridge,
            enable_hook_bridge: req.enable_hook_bridge,
            max_stop_continuations: max_s,
            runtime_config: rcfg,
            inject_standing_prompt: false,
        })
        .await
    }

    pub async fn start_turn(
        &self,
        session_id: &str,
        input: TurnInput,
    ) -> Result<TurnHandle, String> {
        self.start_turn_inner(session_id, input, false, TurnContext::default())
            .await
    }

    /// Starts a turn while binding `context` (`thread_id`, `channel`) so any Inbox interaction
    /// opened during the turn carries the exact waking conversation origin.
    pub async fn start_turn_with_context(
        &self,
        session_id: &str,
        input: TurnInput,
        context: TurnContext,
    ) -> Result<TurnHandle, String> {
        self.start_turn_inner(session_id, input, false, context)
            .await
    }

    async fn start_turn_inner(
        &self,
        session_id: &str,
        mut input: TurnInput,
        from_quota_wake: bool,
        context: TurnContext,
    ) -> Result<TurnHandle, String> {
        let (sid, tid) = (
            req_str("session_id", session_id)?,
            req_str("turn_id", &input.turn_id)?,
        );
        if input.prompt.is_empty() {
            return Err(format!("turn '{tid}' prompt must not be empty"));
        }
        input.turn_id = tid.clone();
        let rec = self.require_session_async(&sid).await?;
        if !rec.status.can_start_turn() {
            return Err(format!(
                "cannot start turn on '{sid}' in status '{}'",
                rec.status.as_str()
            ));
        }
        let (tx, rx) = oneshot::channel();
        let (rt, rsid) = {
            let mut g = lock_or_recover(&self.inner.live);
            let l = g
                .get_mut(&sid)
                .ok_or_else(|| format!("agent_session '{sid}' is not open"))?;
            if let Some(a) = &l.active_turn {
                return Err(format!("'{sid}' already running turn '{}'", a.turn_id));
            }
            if let Some(ref hb) = l.hook_bridge {
                hb.reset_turn_stop_circuit(Some(&tid));
            }
            let now_ms = epoch_now_ms();
            l.active_turn = Some(ActiveTurn {
                turn_id: tid.clone(),
                cancel: l.session_cancel.child_token(),
                done_tx: Some(tx),
                last_progress_at: tokio::time::Instant::now(),
                last_progress_ms: now_ms,
            });
            (l.runtime.clone(), l.runtime_session_id.clone())
        };
        self.inner
            .inbox
            .set_session_turn_context(&sid, Some(&tid), context);
        if !from_quota_wake {
            self.cancel_quota_wakes_async(&sid, "manual_resume", true, epoch_now_ms())
                .await;
        }
        let running_tid = tid.clone();
        if let Err(err) = self
            .update_session_async(&sid, move |r| {
                r.status = SessionStatus::Running;
                r.active_turn_id = Some(running_tid.clone());
                r.stop_continuations = 0;
                r.stop_circuit_open = false;
                r.last_error = None;
                r.updated_at_ms = epoch_now_ms();
            })
            .await
        {
            if let Some(a) = lock_or_recover(&self.inner.live)
                .get_mut(&sid)
                .and_then(|l| l.active_turn.take())
            {
                a.cancel.cancel();
            }
            self.inner
                .inbox
                .clear_session_turn_context(&sid, Some(&tid));
            return Err(err);
        }
        if let Err(err) = rt.start_turn(&rsid, input).await {
            if let Some(a) = lock_or_recover(&self.inner.live)
                .get_mut(&sid)
                .and_then(|l| l.active_turn.take())
            {
                a.cancel.cancel();
            }
            self.inner
                .inbox
                .clear_session_turn_context(&sid, Some(&tid));
            let fail = TurnFailure::new(TurnFailureCode::RuntimeError, redact_secrets(&err));
            let fail_sid = sid.clone();
            let _ = self
                .store_op(move |c| {
                    let _ = c
                        .inner
                        .inbox
                        .cancel_pending_for_session(&fail_sid, "turn_start_failed");
                    let _ = c.update_session(&fail_sid, |r| {
                        r.status = SessionStatus::Failed;
                        r.active_turn_id = None;
                        r.last_error = Some(fail.clone());
                        r.updated_at_ms = epoch_now_ms();
                    });
                    Ok(())
                })
                .await;
            return Err(format!("start_turn failed for '{sid}': {err}"));
        }
        Ok(TurnHandle {
            session_id: sid,
            turn_id: tid,
            rx,
        })
    }

    pub async fn steer_turn(&self, session_id: &str, mut input: SteerInput) -> Result<(), String> {
        let (sid, tid) = (
            req_str("session_id", session_id)?,
            req_str("turn_id", &input.turn_id)?,
        );
        if input.prompt.is_empty() {
            return Err("steer prompt must not be empty".into());
        }
        input.turn_id = tid.clone();
        let (rt, rsid) = {
            let g = lock_or_recover(&self.inner.live);
            let l = g
                .get(&sid)
                .ok_or_else(|| format!("agent_session '{sid}' is not open"))?;
            require_cap(&l.runtime, "steer", |c| c.steer)?;
            if l.active_turn.as_ref().map(|a| a.turn_id.as_str()) != Some(tid.as_str()) {
                return Err(format!("'{sid}' is not running turn '{tid}'"));
            }
            (l.runtime.clone(), l.runtime_session_id.clone())
        };
        rt.steer_turn(&rsid, input).await
    }

    pub async fn cancel_turn(
        &self,
        session_id: &str,
        reason: CancelReason,
    ) -> Result<AgentSessionRecord, String> {
        let sid = req_str("session_id", session_id)?;
        let (rt, rsid, popped) = {
            let mut g = lock_or_recover(&self.inner.live);
            let l = g
                .get_mut(&sid)
                .ok_or_else(|| format!("agent_session '{sid}' is not open"))?;
            let p = l.active_turn.take();
            (l.runtime.clone(), l.runtime_session_id.clone(), p)
        };
        self.inner
            .inbox
            .clear_session_turn_context(&sid, popped.as_ref().map(|t| t.turn_id.as_str()));
        {
            let cancel_sid = sid.clone();
            let suspend_resumable = reason != CancelReason::UserRequested;
            let drain_res = self
                .store_op(move |c| {
                    if suspend_resumable {
                        let _ = c
                            .inner
                            .inbox
                            .suspend_pending_for_session(&cancel_sid, reason.as_str())?;
                    } else {
                        let _ = c
                            .inner
                            .inbox
                            .cancel_pending_for_session(&cancel_sid, "session_cancelled")?;
                    }
                    let _ = cancel_session_quota_wakes(
                        c.inner.store.as_ref(),
                        &c.inner.caller,
                        &cancel_sid,
                        "session_cancelled",
                        false,
                        epoch_now_ms(),
                    );
                    Ok(())
                })
                .await;
            if let Some(ref t) = popped {
                t.cancel.cancel();
            }
            drain_res?;
            self.inner.inbox.wait_for_session_drained(&sid).await;
        }
        if popped.is_some() && rt.descriptor().capabilities.cancel {
            let _ = tokio::time::timeout(
                DEFAULT_RUNTIME_CANCEL_TIMEOUT,
                rt.cancel_turn(&rsid, reason),
            )
            .await;
        }
        let rec = self
            .update_session_async(&sid, |r| {
                if r.status != SessionStatus::Closed {
                    r.status = SessionStatus::Interrupted;
                }
                r.active_turn_id = None;
                r.updated_at_ms = epoch_now_ms();
            })
            .await?;
        finish_active(popped, &sid, reason.as_str(), None);
        Ok(rec)
    }

    pub async fn close_session(&self, session_id: &str) -> Result<AgentSessionRecord, String> {
        let sid = req_str("session_id", session_id)?;
        if let Some(deploy) = lock_or_recover(&self.inner.standing_guards).get(&sid).cloned() {
            return Err(format!(
                "[invalid_session_state] cannot close active standing deployment '{deploy}' session '{sid}'; stop the deployment (manually_stopped) first"
            ));
        }
        self.close_session_internal(&sid, false).await
    }

    fn require_session(&self, sid: &str) -> Result<AgentSessionRecord, String> {
        self.get_session(sid)?
            .ok_or_else(|| format!("unknown agent_session '{sid}'"))
    }

    pub fn get_session(&self, sid: &str) -> Result<Option<AgentSessionRecord>, String> {
        self.inner
            .store
            .node_get(sid)?
            .filter(|n| !n.deleted && n.has_tag(NODE_KIND_AGENT_SESSION))
            .map(|n| AgentSessionRecord::from_node(&n))
            .transpose()
    }

    pub fn find_by_runtime_session_id(
        &self,
        rid: &str,
        rsid: &str,
    ) -> Result<Option<AgentSessionRecord>, String> {
        for n in self.inner.store.node_query(NodeQuery {
            tags: vec![
                NODE_KIND_AGENT_SESSION.into(),
                format!("runtime:{}", rid.trim()),
            ],
            ..Default::default()
        })? {
            let r = AgentSessionRecord::from_node(&n)?;
            if r.runtime_session_id.as_deref() == Some(rsid) {
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    pub fn list_sessions(&self) -> Result<Vec<AgentSessionRecord>, String> {
        let mut out: Vec<AgentSessionRecord> = self
            .inner
            .store
            .node_query(NodeQuery {
                tags: vec![NODE_KIND_AGENT_SESSION.into()],
                ..Default::default()
            })?
            .iter()
            .map(AgentSessionRecord::from_node)
            .collect::<Result<_, _>>()?;
        out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        Ok(out)
    }

    pub fn read_tape(
        &self,
        sid: &str,
        after_seq: u64,
        limit: Option<usize>,
    ) -> Result<Vec<AgentEventEnvelope>, String> {
        let mut out = Vec::new();
        for n in self.inner.store.node_query(NodeQuery {
            tags: vec![
                NODE_KIND_AGENT_TAPE.into(),
                format!("agent_session:{}", sid.trim()),
            ],
            ..Default::default()
        })? {
            let e: AgentEventEnvelope =
                serde_json::from_value(n.body).map_err(|e| e.to_string())?;
            if e.seq > after_seq {
                out.push(e);
            }
        }
        out.sort_by_key(|e| e.seq);
        if let Some(m) = limit {
            out.truncate(m);
        }
        Ok(out)
    }

    async fn open_live(&self, params: OpenLiveParams<'_>) -> Result<AgentSessionRecord, String> {
        let OpenLiveParams {
            rec,
            profile: p,
            runtime: rt,
            open_mode,
            mut mcp_mounts,
            subscribed_hooks,
            enable_mcp_bridge,
            enable_hook_bridge,
            max_stop_continuations,
            runtime_config,
            inject_standing_prompt,
        } = params;
        let is_create = matches!(open_mode, SessionOpenMode::Create);
        let (sid, rid) = (rec.session_id.clone(), rec.runtime_id.clone());
        let caps = &rt.descriptor().capabilities;
        let explicit_impromptu_idx = mcp_mounts
            .iter()
            .position(|m| m.name == IMPROMPTU_MCP_MOUNT_NAME);
        let start_mcp = match enable_mcp_bridge {
            Some(true) => {
                require_cap(&rt, "mcp_attach", |c| c.mcp_attach)?;
                true
            }
            Some(false) => false,
            None => {
                self.inner.bridges.auto_mcp_bridge
                    && caps.mcp_attach
                    && explicit_impromptu_idx.is_none()
                    && !p.mcp_capabilities.is_empty()
            }
        };
        if start_mcp {
            if let Some((_, colliding)) = mcp_mounts.iter().enumerate().find(|(i, m)| {
                Some(*i) != explicit_impromptu_idx
                    && m.name.trim().eq_ignore_ascii_case(IMPROMPTU_MCP_MOUNT_NAME)
            }) {
                return Err(format!(
                    "mcp mount '{}' collides with reserved loopback MCP mount '{IMPROMPTU_MCP_MOUNT_NAME}'",
                    colliding.name
                ));
            }
        }
        let has_hook_listeners = self.inner.bridges.hook_dispatcher.has_listeners();
        let start_hook = match enable_hook_bridge {
            Some(true) => {
                require_cap(&rt, "hooks", |c| c.hooks)?;
                true
            }
            Some(false) => false,
            None => {
                self.inner.bridges.auto_hook_bridge
                    && caps.hooks
                    && (!subscribed_hooks.is_empty() || has_hook_listeners)
            }
        };
        let parsed_hooks = if start_hook {
            if subscribed_hooks.is_empty() {
                let from_disp = self.inner.bridges.hook_dispatcher.subscribed_events();
                if from_disp.is_empty() {
                    crate::hook_bridge::HookEventKind::ALL.to_vec()
                } else {
                    from_disp
                }
            } else {
                parse_subscribed_hooks(&subscribed_hooks)?
            }
        } else {
            vec![]
        };
        let effective_hooks: Vec<String> = if start_hook {
            parsed_hooks
                .iter()
                .map(|k| k.as_str().to_string())
                .collect()
        } else {
            subscribed_hooks
        };

        let sc = CancellationToken::new();
        let weak = Arc::downgrade(&self.inner);
        let session_dir = if start_mcp || start_hook {
            match EphemeralSessionDir::create(&self.inner.runtime_root, &sid) {
                Ok(dir) => Some(dir),
                Err(err) => {
                    self.mark_open_failed_async(&sid, &err).await;
                    return Err(format!("open_session failed for '{sid}': {err}"));
                }
            }
        } else {
            None
        };

        let mut mcp_bridge = if start_mcp {
            let bridge_caps = explicit_impromptu_idx
                .map(|idx| mcp_mounts[idx].capabilities.clone())
                .unwrap_or_else(|| p.mcp_capabilities.clone());
            let live_caps_weak = weak.clone();
            let live_caps_agent = rec.agent_id.clone();
            let turn_weak = weak.clone();
            let turn_sid = sid.clone();
            let wait_weak = weak.clone();
            let wait_sid = sid.clone();
            let audit_weak = weak.clone();
            let audit_sid = sid.clone();
            let audit_rid = rid.clone();
            let spawn_weak = weak.clone();
            let max_spawn_depth = self.inner.registry.coordinator_config().max_spawn_depth;
            match McpBridge::start_in(McpBridgeParams {
                session_id: sid.clone(),
                agent_id: rec.agent_id.clone(),
                runtime_id: rid.clone(),
                cwd: rec.cwd.clone(),
                isolation: rec.isolation,
                spawn_depth: rec.spawn_depth,
                max_spawn_depth,
                allowed_capabilities: bridge_caps,
                live_coordinator_caps: Some(Arc::new(move || {
                    AgentCoordinator::from_weak(&live_caps_weak)
                        .and_then(|c| {
                            let global: BTreeSet<String> = c
                                .inner
                                .registry
                                .coordinator_config()
                                .allowed_mcp_capabilities
                                .into_iter()
                                .collect();
                            let (prof, _, _) = c
                                .inner
                                .registry
                                .resolve_for_session(&live_caps_agent, None)
                                .ok()?;
                            Some(
                                prof.mcp_capabilities
                                    .into_iter()
                                    .filter(|cap| global.contains(cap))
                                    .collect(),
                            )
                        })
                        .unwrap_or_default()
                })),
                tool_policy: p.tool_policy.clone(),
                store: self.inner.store.clone(),
                caller: Caller::agent(rec.effective_principal())?,
                inbox: self.inner.inbox.clone(),
                registry: self.inner.bridges.mcp_registry.clone(),
                session_dir: session_dir.clone().expect("session_dir created"),
                store_auth_secret: self.inner.bridges.store_auth_secret,
                store_auth_scope: self.inner.bridges.store_auth_scope.clone(),
                delegated_tags: self.inner.bridges.delegated_tags.clone(),
                extra_redacted_literals: self.inner.bridges.extra_redacted_literals.clone(),
                swarm_spawn: Some(Arc::new(move |sreq: SwarmSpawnRequest| {
                    let w = spawn_weak.clone();
                    Box::pin(async move {
                        let coord = AgentCoordinator::from_weak(&w)
                            .ok_or_else(|| "agent coordinator shut down".to_string())?;
                        let next_depth = sreq.parent_spawn_depth.saturating_add(1);
                        let mut creq = CreateSessionRequest::new(sreq.agent_id, sreq.cwd);
                        creq.spawn_depth = next_depth;
                        creq.task_id = sreq.task_id;
                        creq.thread_id = sreq.thread_id;
                        let child =
                            spawn_child_session_boxed(coord, creq, sreq.parent_session_id).await?;
                        Ok(json!({
                            "session_id": child.session_id,
                            "agent_id": child.agent_id,
                            "runtime_id": child.runtime_id,
                            "status": child.status.as_str(),
                            "spawn_depth": child.spawn_depth,
                            "parent_session_id": child.parent_session_id,
                            "task_id": child.task_id,
                            "thread_id": child.thread_id,
                        }))
                    })
                })),
                waiting_handler: self.waiting_handler(),
                active_turn: Some(Arc::new(move || {
                    let coord = AgentCoordinator::from_weak(&turn_weak)?;
                    let g = lock_or_recover(&coord.inner.live);
                    g.get(&turn_sid)
                        .and_then(|l| l.active_turn.as_ref().map(|a| a.turn_id.clone()))
                })),
                on_inbox_wait: Some(Arc::new(move |waiting| {
                    if !waiting {
                        if let Some(coord) = AgentCoordinator::from_weak(&wait_weak) {
                            if coord.inner.inbox.has_suspended_turn(&wait_sid, None) {
                                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                    let ws = wait_sid.clone();
                                    handle.spawn(async move {
                                        coord
                                            .suspend_turn_for_approval(
                                                &ws,
                                                None,
                                                "mcp_approval_paused",
                                            )
                                            .await;
                                    });
                                    return;
                                }
                            }
                            if coord.inner.store.is_remote_rpc() {
                                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                    let ws = wait_sid.clone();
                                    handle.spawn_blocking(move || {
                                        coord.restore_running_if_idle(&ws, None);
                                    });
                                    return;
                                }
                            }
                            coord.restore_running_if_idle(&wait_sid, None);
                        }
                    }
                })),
                on_audit_event: Some(Arc::new(move |t, ev| {
                    let (w, s, r) = (audit_weak.clone(), audit_sid.clone(), audit_rid.clone());
                    Box::pin(async move {
                        if let Some(coord) = AgentCoordinator::from_weak(&w) {
                            let _ = coord.on_event(&s, &r, t, ev).await;
                        }
                    })
                })),
                parent_cancel: sc.clone(),
            })
            .await
            {
                Ok(b) => {
                    let mount = b.descriptor().mount.clone();
                    if let Some(idx) = explicit_impromptu_idx {
                        mcp_mounts[idx] = mount;
                    } else {
                        mcp_mounts.push(mount);
                    }
                    Some(b)
                }
                Err(err) => {
                    drop(session_dir);
                    sc.cancel();
                    self.mark_open_failed_async(&sid, &err).await;
                    return Err(format!("open_session failed for '{sid}': {err}"));
                }
            }
        } else {
            None
        };

        let mut extra_hook_literals = self.inner.bridges.extra_redacted_literals.clone();
        if let Some(ref mb) = mcp_bridge {
            extra_hook_literals.push(mb.descriptor().bearer_token().to_string());
        }
        let hook_bridge = if start_hook {
            let (hw, hs, hr) = (weak.clone(), sid.clone(), rid.clone());
            match HookBridge::start_in(HookBridgeParams {
                session_id: sid.clone(),
                agent_id: rec.agent_id.clone(),
                runtime_id: rid.clone(),
                subscribed_hooks: parsed_hooks,
                max_stop_continuations,
                session_dir: session_dir.clone().expect("session_dir created"),
                dispatcher: self.inner.bridges.hook_dispatcher.clone(),
                on_hook_fired: Arc::new(move |t, ev| {
                    let (w, s, r) = (hw.clone(), hs.clone(), hr.clone());
                    Box::pin(async move {
                        let coord = AgentCoordinator::from_weak(&w)
                            .ok_or_else(|| format!("inactive agent_session '{s}'"))?;
                        coord.on_event(&s, &r, t, ev).await
                    })
                }),
                extra_redacted_literals: extra_hook_literals,
                parent_cancel: sc.clone(),
            }) {
                Ok(hb) => {
                    if let Some(ref mb) = mcp_bridge {
                        mb.add_redacted_literal(hb.descriptor().auth_token());
                    }
                    Some(hb)
                }
                Err(err) => {
                    if let Some(mb) = mcp_bridge.take() {
                        mb.shutdown().await;
                    }
                    drop(session_dir);
                    sc.cancel();
                    self.mark_open_failed_async(&sid, &err).await;
                    return Err(format!("open_session failed for '{sid}': {err}"));
                }
            }
        } else {
            None
        };
        // Drop the local clone so only `mcp_bridge` and/or `hook_bridge` keep the tempdir alive.
        drop(session_dir);

        let mcp_desc = mcp_bridge.as_ref().map(|b| b.descriptor().clone());
        let hook_desc = hook_bridge.as_ref().map(|b| b.descriptor().clone());
        let persisted_hooks = if start_hook {
            effective_hooks.clone()
        } else {
            vec![]
        };

        let bridges = (mcp_desc.is_some() || hook_desc.is_some()).then(|| SessionBridgeRefs {
            mcp_mount_name: mcp_desc.as_ref().map(|d| d.mount.name.clone()),
            mcp_token_file: mcp_desc
                .as_ref()
                .map(|d| d.token_file.to_string_lossy().into_owned()),
            hook_script_path: hook_desc
                .as_ref()
                .map(|d| d.script_path.to_string_lossy().into_owned()),
        });

        let spec = AgentSessionSpec {
            session_id: sid.clone(),
            agent_id: rec.agent_id.clone(),
            runtime_id: rid.clone(),
            open_mode,
            cwd: rec.cwd.clone(),
            model: rec.model.clone(),
            effort: rec.effort.clone(),
            mcp_capabilities: p.mcp_capabilities.clone(),
            mcp_mounts,
            subscribed_hooks: effective_hooks,
            system_prompt_append: crate::standing::merge_standing_system_prompt(
                p.system_prompt_append.as_deref(),
                (rec.standing_deploy.is_some() || inject_standing_prompt)
                    && p.mcp_capabilities.iter().any(|c| c == "swarm"),
            ),
            isolation: rec.isolation,
            account_id: rec.account_id.clone(),
            task_id: rec.task_id.clone(),
            thread_id: rec.thread_id.clone(),
            tool_policy: p.tool_policy.clone(),
            spawn_depth: rec.spawn_depth,
            max_stop_continuations,
            runtime_config,
            bridges,
        };
        lock_or_recover(&self.inner.live).insert(
            sid.clone(),
            LiveSession {
                runtime_session_id: String::new(),
                runtime: rt.clone(),
                tool_policy: p.tool_policy.clone(),
                max_stop_continuations,
                session_cancel: sc.clone(),
                tape_seq: rec.last_tape_seq,
                active_turn: None,
                mcp_bridge,
                hook_bridge,
            },
        );
        let (ce, se, re, cd, sd, dsc) = (weak.clone(), sid.clone(), rid, weak, sid.clone(), sc.clone());
        let sink = AgentEventSink::new(
            Arc::new(move |t, ev| {
                let (w, s, r) = (ce.clone(), se.clone(), re.clone());
                Box::pin(async move {
                    let c = AgentCoordinator::from_weak(&w)
                        .ok_or_else(|| format!("inactive agent_session '{s}'"))?;
                    c.on_event(&s, &r, t, ev).await
                })
            }),
            Arc::new(move |why| {
                let (w, s, tok) = (cd.clone(), sd.clone(), dsc.clone());
                Box::pin(async move {
                    if !tok.is_cancelled() {
                        if let Some(c) = AgentCoordinator::from_weak(&w) {
                            c.on_disconnect_async(&s, &why).await;
                        }
                    }
                })
            }),
        )
        .with_bridges(mcp_desc, hook_desc);
        let res = rt.open_session(spec, sink).await.and_then(|h| {
            (!h.runtime_session_id.trim().is_empty())
                .then_some(h)
                .ok_or_else(|| "runtime returned empty runtime_session_id".into())
        });
        match res {
            Ok(h) => {
                let rsid = h.runtime_session_id.trim().to_string();
                let still_live = if sc.is_cancelled() {
                    false
                } else if let Some(l) = lock_or_recover(&self.inner.live).get_mut(&sid) {
                    l.runtime_session_id = rsid.clone();
                    true
                } else {
                    false
                };
                if !still_live {
                    let leftover = lock_or_recover(&self.inner.live).remove(&sid);
                    sc.cancel();
                    if let Some(mut l) = leftover {
                        l.revoke_bridges();
                        l.shutdown_bridges().await;
                    }
                    {
                        let closed_sid = sid.clone();
                        let _ = self
                            .store_op(move |c| {
                                let _ = c
                                    .inner
                                    .inbox
                                    .cancel_session(&closed_sid, "session_closed_during_open");
                                Ok(())
                            })
                            .await;
                    }
                    let _ = rt.close_session(&rsid).await;
                    return self.require_session_async(&sid).await;
                }
                let ck = h.initial_checkpoint.map(|mut c| {
                    c.session_id = sid.clone();
                    c
                });
                let ready_cwd = rec.cwd.clone();
                let ready_model = rec.model.clone();
                let ready_ck = ck.clone();
                let ready_rsid = rsid.clone();
                let ready_hooks = persisted_hooks.clone();
                let ready = self
                    .update_session_async(&sid, move |r| {
                        r.runtime_session_id = Some(ready_rsid.clone());
                        r.cwd.clone_from(&ready_cwd);
                        r.model.clone_from(&ready_model);
                        r.status = SessionStatus::Ready;
                        r.mcp_bridge_enabled = start_mcp;
                        r.hook_bridge_enabled = start_hook;
                        r.subscribed_hooks = ready_hooks.clone();
                        r.active_turn_id = None;
                        r.last_error = None;
                        r.closed_at_ms = None;
                        if let Some(c) = ready_ck.clone().filter(|c| {
                            !r.checkpoints
                                .iter()
                                .any(|x| x.checkpoint_id == c.checkpoint_id)
                        }) {
                            r.checkpoints.push(c);
                        }
                        r.updated_at_ms = epoch_now_ms();
                    })
                    .await?;
                if is_create && self.file_checkpoints_active() {
                    self.capture_baseline_checkpoint(&sid, &ready, ck.as_ref())
                        .await;
                }
                Ok(ready)
            }
            Err(err) => {
                let removed = lock_or_recover(&self.inner.live).remove(&sid);
                sc.cancel();
                if let Some(mut l) = removed {
                    l.revoke_bridges();
                    l.shutdown_bridges().await;
                }
                self.mark_open_failed_async(&sid, &err).await;
                Err(format!("open_session failed for '{sid}': {err}"))
            }
        }
    }

    fn mark_open_failed(&self, sid: &str, err: &str) {
        let _ = self.inner.inbox.cancel_session(sid, "session_open_failed");
        let f = TurnFailure::new(TurnFailureCode::RuntimeError, redact_secrets(err));
        let _ = self.update_session(sid, |r| {
            r.status = SessionStatus::Failed;
            r.last_error = Some(f.clone());
            r.updated_at_ms = epoch_now_ms();
        });
    }

    async fn on_event(
        &self,
        sid: &str,
        rid: &str,
        tid: Option<String>,
        event: AgentEvent,
    ) -> Result<(), String> {
        let now = epoch_now_ms();
        let now_inst = tokio::time::Instant::now();
        let counts_as_progress = is_meaningful_turn_progress(&event);
        let (seq, eff_tid, max_s) = {
            let mut g = lock_or_recover(&self.inner.live);
            let l = g
                .get_mut(sid)
                .ok_or_else(|| format!("inactive agent_session '{sid}'"))?;
            l.tape_seq += 1;
            let t = tid
                .or_else(|| l.active_turn.as_ref().map(|a| a.turn_id.clone()))
                .or_else(|| match &event {
                    AgentEvent::TurnCompleted { turn_id, .. } => Some(turn_id.clone()),
                    _ => None,
                });
            if counts_as_progress {
                if let Some(a) = l.active_turn.as_mut() {
                    if t.as_deref().is_none_or(|et| et == a.turn_id) {
                        a.last_progress_at = now_inst;
                        a.last_progress_ms = now;
                    }
                }
            }
            (l.tape_seq, t, l.max_stop_continuations)
        };
        let env = AgentEventEnvelope {
            seq,
            session_id: sid.into(),
            runtime_id: rid.into(),
            origin: agent_origin(rid),
            turn_id: eff_tid.clone(),
            ts_ms: now,
            event: event.clone(),
        };
        let tape_id = format!("tape-{sid}-{seq:08}");
        let tape_body = redact_json(&serde_json::to_value(&env).map_err(|e| e.to_string())?);
        let tape_sid = sid.to_string();
        let tape_rid = rid.to_string();
        self.store_op(move |c| {
            c.inner
                .store
                .commit_as(
                    &c.inner.caller,
                    &[Precondition::NodeVersion {
                        id: tape_id.clone(),
                        expected: 0,
                    }],
                    &[CommitOp::PutNode {
                        id: Some(tape_id),
                        owner: c.inner.caller.principal.clone(),
                        tags: vec![
                            NODE_KIND_AGENT_TAPE.into(),
                            format!("agent_session:{tape_sid}"),
                            format!("runtime:{tape_rid}"),
                        ],
                        body: tape_body,
                    }],
                )
                .map(|_| ())
                .map_err(|e| format!("commit agent_tape: {e}"))
        })
        .await?;
        let _ = self.inner.event_tx.send(env);

        match event {
            AgentEvent::InteractionRequested { request } => {
                let ix_sid = sid.to_string();
                let ix_rid = rid.to_string();
                self.store_op(move |c| {
                    c.update_session(&ix_sid, |r| {
                        r.last_tape_seq = r.last_tape_seq.max(seq);
                        r.updated_at_ms = now;
                    })?;
                    c.on_interaction(&ix_sid, &ix_rid, eff_tid, request)
                })
                .await?;
            }
            AgentEvent::HookFired {
                hook_name,
                phase,
                stop_hook_active,
                ..
            } => {
                let stop = matches!(
                    hook_name.to_ascii_lowercase().as_str(),
                    "stop" | "after_agent" | "afteragent"
                ) && phase == HookPhase::Completed;
                self.update_session_async(sid, move |r| {
                    r.last_tape_seq = r.last_tape_seq.max(seq);
                    r.updated_at_ms = now;
                    if stop {
                        if !stop_hook_active && r.stop_continuations < max_s {
                            r.stop_continuations += 1;
                        }
                        if stop_hook_active || r.stop_continuations >= max_s {
                            r.stop_circuit_open = true;
                        }
                    }
                })
                .await?;
            }
            AgentEvent::TurnCompleted {
                turn_id,
                status,
                message,
                stop_reason,
                error,
                usage,
                checkpoint,
            } => {
                self.on_turn_done(
                    sid,
                    rid,
                    seq,
                    now,
                    TurnDone {
                        turn_id,
                        status,
                        message,
                        stop_reason,
                        error,
                        usage: usage.map(|b| *b),
                        checkpoint,
                    },
                )
                .await?;
            }
            _ => {
                self.update_session_async(sid, move |r| {
                    r.last_tape_seq = r.last_tape_seq.max(seq);
                    r.updated_at_ms = now;
                })
                .await?;
            }
        }
        Ok(())
    }

    fn on_interaction(
        &self,
        sid: &str,
        rid: &str,
        tid: Option<String>,
        req: InteractionRequest,
    ) -> Result<(), String> {
        let (rt, rsid, policy, cancel) = {
            let g = lock_or_recover(&self.inner.live);
            let l = g
                .get(sid)
                .ok_or_else(|| format!("agent_session '{sid}' is not open"))?;
            let c = l
                .active_turn
                .as_ref()
                .map_or_else(|| l.session_cancel.child_token(), |t| t.cancel.clone());
            (
                l.runtime.clone(),
                l.runtime_session_id.clone(),
                l.tool_policy.clone(),
                c,
            )
        };
        let rec = self.require_session(sid)?;
        let ws_root = (!rec.cwd.trim().is_empty()).then(|| Path::new(rec.cwd.as_str()));
        match self.inner.inbox.evaluate_policy_in_context(
            sid,
            &policy,
            &req,
            crate::inbox_broker::PolicyEvalContext {
                workspace_root: ws_root,
                turn_id: tid.as_deref(),
                fallback_thread_id: rec.thread_id.as_deref(),
            },
        )
        {
            PolicyEvaluation::Immediate(d) => {
                if let Some(decided_by) = d
                    .decided_by
                    .as_deref()
                    .filter(|b| b.starts_with(DECIDED_BY_AUTO_ALLOW_PREFIX))
                {
                    self.emit_auto_allow_audit(&rec, rid, tid.as_deref(), &req, decided_by);
                }
                tokio::spawn(async move {
                    let _ = rt.reply_interaction(&rsid, *d).await;
                });
            }
            PolicyEvaluation::RequiresInbox => {
                if let Some(grant) = self.inner.inbox.consume_one_shot_grant(
                    sid,
                    tid.as_deref(),
                    &policy,
                    &req,
                ) {
                    tokio::spawn(async move {
                        let _ = rt.reply_interaction(&rsid, grant).await;
                    });
                    return Ok(());
                }
                let is_permission =
                    matches!(&req.payload, InteractionPayload::Permission { .. });
                let ctx = InteractionContext {
                    session_id: sid.into(),
                    agent_id: rec.agent_id,
                    runtime_id: rid.into(),
                    turn_id: tid.clone(),
                };
                let pending = self.inner.inbox.open(ctx, req, cancel)?;
                let inbox_node_id = pending.info().inbox_node_id.clone();
                let timeout_ms = pending.info().timeout_ms;
                let resumable = pending.info().resumable;
                let resume_principal = pending.info().resume_principal.clone();
                let thread_id = pending.info().thread_id.clone();
                let (weak, s) = (Arc::downgrade(&self.inner), sid.to_string());
                let handle = tokio::runtime::Handle::current();
                handle.spawn(async move {
                    let d = match pending.wait_outcome().await {
                        PendingWaitOutcome::Decision(d) => *d,
                        PendingWaitOutcome::Suspended { reason } => {
                            if let Some(coord) = AgentCoordinator::from_weak(&weak) {
                                coord
                                    .suspend_turn_for_approval(&s, tid.as_deref(), &reason)
                                    .await;
                            }
                            return;
                        }
                    };
                    let is_timeout = d.verdict == InteractionVerdict::Timeout;
                    let is_close = is_timeout || d.verdict == InteractionVerdict::Cancel;
                    let reply = if is_permission && is_timeout {
                        permission_timeout_denial_decision(&d.interaction_id, timeout_ms)
                    } else {
                        d
                    };
                    let decided_by = reply.decided_by.clone();
                    if let Some(coord) = AgentCoordinator::from_weak(&weak) {
                        coord.touch_turn_progress(&s, tid.as_deref());
                        let _ = coord
                            .store_op(move |c| {
                                c.restore_running_if_idle(&s, Some(tid.as_deref()));
                                Ok(())
                            })
                            .await;
                    }
                    match rt.reply_interaction(&rsid, reply).await {
                        Ok(()) if !is_close => {
                            if let Some(coord) = AgentCoordinator::from_weak(&weak) {
                                let _ = coord
                                    .store_op(move |c| c.inner.inbox.mark_applied(&inbox_node_id))
                                    .await;
                            }
                        }
                        Err(_) if !is_close && resumable => {
                            if let (Some(coord), Some(principal), Some(actor)) = (
                                AgentCoordinator::from_weak(&weak),
                                resume_principal.as_deref(),
                                decided_by.as_deref().filter(|a| is_human_principal(a)),
                            ) {
                                coord.inner.inbox.record_unapplied_resume(
                                    principal,
                                    UnappliedDecisionRef {
                                        inbox_node_id,
                                        actor: actor.to_string(),
                                        thread_id,
                                    },
                                );
                            }
                        }
                        _ => {}
                    }
                });
            }
        }
        Ok(())
    }

    fn emit_auto_allow_audit(
        &self,
        rec: &AgentSessionRecord,
        rid: &str,
        tid: Option<&str>,
        req: &InteractionRequest,
        decided_by: &str,
    ) {
        let InteractionPayload::Permission {
            tool_name,
            scope,
            input_preview,
            ..
        } = &req.payload
        else {
            return;
        };
        let cmd_preview = match classify_shell_permission(tool_name, scope.as_deref(), input_preview)
        {
            ShellPermissionMatch::Shell(inv) => {
                let scrubbed = redact_secrets(&inv.command);
                scrubbed.chars().take(MAX_AUDIT_COMMAND_CHARS).collect::<String>()
            }
            _ => String::new(),
        };
        let turn_ctx = self.inner.inbox.session_turn_context(&rec.session_id, tid);
        let thread_id = turn_ctx.thread_id.or_else(|| rec.thread_id.clone());
        let policy_name = decided_by.strip_prefix("policy:").unwrap_or(decided_by);
        let mut payload = json!({
            "interaction_id": req.interaction_id,
            "session_id": rec.session_id,
            "agent_id": rec.agent_id,
            "runtime_id": rid,
            "turn_id": tid,
            "tool_name": redact_secrets(tool_name),
            "command": cmd_preview,
            "policy": policy_name,
            "decided_by": decided_by,
            "verdict": "allow_once",
            "at_ms": epoch_now_ms(),
            "handles": [self.inner.caller.principal, format!("node:{}", rec.session_id)],
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(th) = thread_id {
                obj.insert("thread_id".into(), th.into());
            }
            if let Some(ch) = turn_ctx.channel {
                obj.insert("channel".into(), ch.into());
            }
        }
        let _ = self.inner.store.commit_as(
            &self.inner.caller,
            &[],
            &[CommitOp::EmitEvent {
                kind: EVENT_PERMISSION_AUTO_ALLOWED.into(),
                actor: self.inner.caller.principal.clone(),
                target: rec.session_id.clone(),
                payload,
            }],
        );
    }

    async fn on_turn_done(
        &self,
        sid: &str,
        rid: &str,
        seq: u64,
        now: i64,
        td: TurnDone,
    ) -> Result<(), String> {
        let TurnDone {
            turn_id,
            status,
            message,
            stop_reason,
            error,
            usage,
            checkpoint,
        } = td;
        let popped = lock_or_recover(&self.inner.live)
            .get_mut(sid)
            .and_then(|l| {
                (l.active_turn.as_ref().map(|a| a.turn_id.as_str()) == Some(turn_id.as_str()))
                    .then(|| l.active_turn.take())
                    .flatten()
            });
        let Some(mut active) = popped else {
            let _ = self
                .update_session_async(sid, move |r| {
                    r.last_tape_seq = r.last_tape_seq.max(seq);
                    r.updated_at_ms = now;
                })
                .await;
            return Ok(());
        };
        self.inner
            .inbox
            .clear_session_turn_context(sid, Some(&turn_id));
        let nerr = error.map(TurnFailure::normalized);
        let (rec, mut out_ckpt) = {
            let done_sid = sid.to_string();
            let done_tid = turn_id.clone();
            let res = self.store_op(move |c| {
                if status == TurnCompletionStatus::Completed {
                    let _ = c
                        .inner
                        .inbox
                        .cancel_pending_for_session(&done_sid, "turn_completed");
                } else {
                    let _ = c
                        .inner
                        .inbox
                        .suspend_pending_for_session(&done_sid, "turn_ended");
                }
                let mut out_ckpt = None;
                let rec = c.update_session(&done_sid, |r| {
                    r.last_tape_seq = r.last_tape_seq.max(seq);
                    r.active_turn_id = None;
                    r.updated_at_ms = now;
                    match status {
                        TurnCompletionStatus::Completed => {
                            r.turn_count += 1;
                            let ts = r.turn_count;
                            let mut c = checkpoint.clone().unwrap_or_else(|| SessionCheckpoint {
                                checkpoint_id: format!("ckpt-{}-t{ts}-s{seq}", r.session_id),
                                session_id: String::new(),
                                turn_seq: ts,
                                turn_id: String::new(),
                                runtime_ref: None,
                                workspace_ref: None,
                                tape_seq: seq,
                                created_at_ms: now,
                                label: None,
                            });
                            c.session_id = r.session_id.clone();
                            c.turn_seq = ts;
                            c.turn_id = done_tid.clone();
                            c.tape_seq = seq;
                            if c.created_at_ms <= 0 {
                                c.created_at_ms = now;
                            }
                            r.checkpoints.retain(|x| x.checkpoint_id != c.checkpoint_id);
                            r.checkpoints.push(c.clone());
                            out_ckpt = Some(c);
                            r.status = SessionStatus::Ready;
                            r.last_error = None;
                        }
                        TurnCompletionStatus::Interrupted => {
                            r.status = SessionStatus::Interrupted;
                            r.last_error = nerr.clone();
                        }
                        TurnCompletionStatus::Failed => {
                            r.status = SessionStatus::Failed;
                            r.last_error = Some(nerr.clone().unwrap_or_else(|| {
                                TurnFailure::new(TurnFailureCode::RuntimeError, "turn failed")
                            }));
                        }
                    }
                })?;
                Ok((rec, out_ckpt))
            })
            .await?;
            self.inner.inbox.wait_for_session_drained(sid).await;
            res
        };
        let ures = usage.as_ref().map_or(Ok(()), |rep| {
            self.inner
                .usage
                .ingest_report(
                    &ReportContext {
                        runtime_id: rid,
                        agent_id: &rec.agent_id,
                        session_id: sid,
                        turn_id: &turn_id,
                        turn_seq: rec.turn_count,
                        task_id: rec.task_id.as_deref(),
                        host: &self.inner.host,
                        ts_ms: now,
                    },
                    rep,
                )
                .map(|_| ())
        });
        let approval_paused = self
            .inner
            .inbox
            .has_suspended_turn(sid, Some(turn_id.as_str()));
        if status == TurnCompletionStatus::Completed && !approval_paused {
            self.cancel_quota_wakes_async(sid, "turn_completed", true, now)
                .await;
            if self.file_checkpoints_active() {
                if let Some(ref mut c) = out_ckpt {
                    self.capture_turn_checkpoint(sid, &rec.cwd, &turn_id, c)
                        .await;
                }
            }
            if let (Some(th), Some(txt)) = (rec.thread_id.as_deref(), message.as_deref()) {
                let mid = format!("msg-{sid}-t{}-s{seq}", rec.turn_count);
                let th_owned = th.to_string();
                let txt_redacted = redact_secrets(txt);
                let msg_sid = sid.to_string();
                let msg_rid = rid.to_string();
                let msg_tid = turn_id.clone();
                let msg_origin = rec.origin.clone();
                let msg_aid = rec.agent_id.clone();
                let _ = self
                    .store_op(move |c| {
                        let _ = c.inner.store.commit_as(
                            &c.inner.caller,
                            &[Precondition::NodeVersion { id: mid.clone(), expected: 0 }],
                            &[
                                CommitOp::PutNode {
                                    id: Some(mid.clone()),
                                    owner: c.inner.caller.principal.clone(),
                                    tags: vec![
                                        "message".into(),
                                        format!("runtime:{msg_rid}"),
                                        format!("agent_session:{msg_sid}"),
                                    ],
                                    body: json!({
                                        "role": "assistant", "text": txt_redacted, "origin": msg_origin,
                                        "session_id": msg_sid, "agent_id": msg_aid, "runtime_id": msg_rid, "turn_id": msg_tid, "created_at_ms": now,
                                    }),
                                },
                                CommitOp::PutEdge {
                                    actor: c.inner.caller.principal.clone(),
                                    src: mid,
                                    dst: Handle::Node(th_owned),
                                    kind: Some(EDGE_RELATES_TO.into()),
                                },
                            ],
                        );
                        Ok(())
                    })
                    .await;
            }
        } else if status == TurnCompletionStatus::Failed {
            let policy = self.quota_auto_resume_policy();
            if policy.enabled && policy.max_retries > 0 {
                let signals = extract_quota_reset_signals(
                    rid,
                    rec.last_error.as_ref(),
                    usage.as_ref(),
                    &self.inner.usage,
                    now,
                );
                if !signals.is_empty() {
                    let wake_sid = sid.to_string();
                    let wake_rid = rid.to_string();
                    let wake_aid = rec.agent_id.clone();
                    let _ = self
                        .store_op(move |c| {
                            for signal in signals {
                                let _ = schedule_quota_reset_wake(
                                    c.inner.store.as_ref(),
                                    &c.inner.caller,
                                    &policy,
                                    ScheduleQuotaWakeInput {
                                        session_id: &wake_sid,
                                        agent_id: &wake_aid,
                                        runtime_id: &wake_rid,
                                        signal,
                                        prompt_override: None,
                                        now_ms: now,
                                    },
                                );
                            }
                            Ok(())
                        })
                        .await;
                }
            }
        }
        if let Some(tx) = active.done_tx.take() {
            let _ = tx.send(if approval_paused {
                TurnOutcome {
                    session_id: sid.into(),
                    turn_id,
                    status: TurnCompletionStatus::Interrupted,
                    message: None,
                    stop_reason: Some(STOP_REASON_APPROVAL_PAUSED.into()),
                    error: None,
                    checkpoint: out_ckpt,
                }
            } else {
                TurnOutcome {
                    session_id: sid.into(),
                    turn_id,
                    status,
                    message,
                    stop_reason,
                    error: rec.last_error,
                    checkpoint: out_ckpt,
                }
            });
        }
        ures
    }

    fn on_disconnect(&self, sid: &str, raw: &str) {
        let removed = lock_or_recover(&self.inner.live).remove(sid);
        let active_tid = removed
            .as_ref()
            .and_then(|l| l.active_turn.as_ref().map(|t| t.turn_id.clone()));
        // Suspend resumable pending permissions before cancelling `session_cancel` so the node is
        // synchronously CAS-marked `paused` and `suspended_turns` is set before `finish_active`.
        let _ = self
            .inner
            .inbox
            .suspend_or_cancel_session(sid, "agent_runtime_exited", true);
        if let Some(ref l) = removed {
            l.session_cancel.cancel();
            l.revoke_bridges();
            self.inner.event_router.unbind(sid);
        }
        let paused = active_tid
            .as_deref()
            .is_some_and(|tid| self.inner.inbox.has_suspended_turn(sid, Some(tid)));
        let c = redact_secrets(raw);
        let fail = TurnFailure::new(
            TurnFailureCode::Disconnected,
            if c.trim().is_empty() {
                "agent_runtime_exited".into()
            } else {
                c
            },
        );
        let _ = self.update_session(sid, |r| {
            if r.status != SessionStatus::Closed {
                r.status = SessionStatus::Disconnected;
                r.last_error = if paused { None } else { Some(fail.clone()) };
            }
            r.active_turn_id = None;
            r.updated_at_ms = epoch_now_ms();
        });
        if let Some(mut l) = removed {
            if paused {
                finish_active(
                    l.active_turn.take(),
                    sid,
                    STOP_REASON_APPROVAL_PAUSED,
                    None,
                );
            } else {
                finish_active(
                    l.active_turn.take(),
                    sid,
                    "agent_runtime_exited",
                    Some(fail),
                );
            }
            drop(l.mcp_bridge.take());
            drop(l.hook_bridge.take());
        }
    }

    fn insert_session(&self, rec: &AgentSessionRecord) -> Result<(), String> {
        let mut tags = vec![NODE_KIND_AGENT_SESSION.into()];
        tags.extend(rec.extra_tags());
        let mut ops = vec![CommitOp::PutNode {
            id: Some(rec.session_id.clone()),
            tags,
            owner: self.inner.caller.principal.clone(),
            body: rec.to_body()?,
        }];
        for (ek, dst) in [
            (EDGE_DERIVED_FROM, &rec.parent_session_id),
            (EDGE_WORKING_ON, &rec.task_id),
            (EDGE_RELATES_TO, &rec.thread_id),
        ] {
            if let Some(d) = dst {
                ops.push(CommitOp::PutEdge {
                    actor: self.inner.caller.principal.clone(),
                    src: rec.session_id.clone(),
                    dst: Handle::Node(d.clone()),
                    kind: Some(ek.into()),
                });
            }
        }
        if let Some(a) = &rec.assignee {
            ops.push(CommitOp::PutEdge {
                actor: self.inner.caller.principal.clone(),
                src: rec.session_id.clone(),
                dst: parse_assignee_handle(a)?,
                kind: Some(EDGE_ASSIGNED_TO.into()),
            });
        }
        self.inner
            .store
            .commit_as(
                &self.inner.caller,
                &[Precondition::NodeVersion {
                    id: rec.session_id.clone(),
                    expected: 0,
                }],
                &ops,
            )
            .map(|_| ())
            .map_err(|e| format!("create agent_session '{}': {e}", rec.session_id))
    }

    fn restore_running_if_idle(&self, sid: &str, expected_turn: Option<Option<&str>>) {
        let _ = self.update_session_if(sid, |r| {
            if r.status != SessionStatus::WaitingInteraction {
                return false;
            }
            let live_ok = lock_or_recover(&self.inner.live).get(sid).is_some_and(|l| {
                if l.session_cancel.is_cancelled() {
                    return false;
                }
                let live_tid = l.active_turn.as_ref().map(|t| t.turn_id.as_str());
                match expected_turn {
                    Some(tid) => live_tid == tid && r.active_turn_id.as_deref() == tid,
                    None => live_tid == r.active_turn_id.as_deref(),
                }
            });
            if !live_ok || self.inner.inbox.has_active_for_session(sid) {
                return false;
            }
            r.status = SessionStatus::Running;
            r.updated_at_ms = epoch_now_ms();
            true
        });
    }

    pub(super) async fn store_op<T, F>(&self, f: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce(AgentCoordinator) -> Result<T, String> + Send + 'static,
    {
        let this = self.clone();
        crate::run_store_blocking(move || f(this)).await
    }

    pub(super) async fn require_session_async(
        &self,
        sid: &str,
    ) -> Result<AgentSessionRecord, String> {
        let s = sid.to_string();
        self.store_op(move |c| c.require_session(&s)).await
    }

    pub(super) async fn insert_session_async(
        &self,
        rec: &AgentSessionRecord,
    ) -> Result<(), String> {
        let r = rec.clone();
        self.store_op(move |c| c.insert_session(&r)).await
    }

    pub(super) async fn update_session_async<F>(
        &self,
        sid: &str,
        f: F,
    ) -> Result<AgentSessionRecord, String>
    where
        F: FnMut(&mut AgentSessionRecord) + Send + 'static,
    {
        let s = sid.to_string();
        self.store_op(move |c| c.update_session(&s, f)).await
    }

    pub(super) async fn cancel_quota_wakes_async(
        &self,
        sid: &str,
        reason: &'static str,
        reset_attempts: bool,
        now_ms: i64,
    ) {
        let s = sid.to_string();
        let _ = self
            .store_op(move |c| {
                let _ = cancel_session_quota_wakes(
                    c.inner.store.as_ref(),
                    &c.inner.caller,
                    &s,
                    reason,
                    reset_attempts,
                    now_ms,
                );
                Ok(())
            })
            .await;
    }

    pub(super) async fn on_disconnect_async(&self, sid: &str, raw: &str) {
        let s = sid.to_string();
        let r = raw.to_string();
        let _ = self
            .store_op(move |c| {
                c.on_disconnect(&s, &r);
                Ok(())
            })
            .await;
        self.inner.inbox.wait_for_session_drained(sid).await;
    }

    async fn mark_open_failed_async(&self, sid: &str, err: &str) {
        let s = sid.to_string();
        let e = err.to_string();
        let _ = self
            .store_op(move |c| {
                c.mark_open_failed(&s, &e);
                Ok(())
            })
            .await;
    }

    fn update_session(
        &self,
        sid: &str,
        mut f: impl FnMut(&mut AgentSessionRecord),
    ) -> Result<AgentSessionRecord, String> {
        self.update_session_if(sid, |r| {
            f(r);
            true
        })
    }

    fn update_session_if(
        &self,
        sid: &str,
        mut f: impl FnMut(&mut AgentSessionRecord) -> bool,
    ) -> Result<AgentSessionRecord, String> {
        for _ in 0..8 {
            let n = self
                .inner
                .store
                .node_get(sid)?
                .ok_or_else(|| format!("unknown agent_session '{sid}'"))?;
            let mut r = AgentSessionRecord::from_node(&n)?;
            if !f(&mut r) {
                return Ok(r);
            }
            let mut tags = vec![NODE_KIND_AGENT_SESSION.into()];
            tags.extend(r.extra_tags());
            match self.inner.store.commit_as(
                &self.inner.caller,
                &[Precondition::NodeVersion {
                    id: sid.into(),
                    expected: n.version,
                }],
                &[CommitOp::PutNode {
                    id: Some(sid.into()),
                    tags,
                    owner: n.owner,
                    body: r.to_body()?,
                }],
            ) {
                Ok(_) => return Ok(r),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => return Err(format!("update agent_session '{sid}': {e}")),
            }
        }
        Err(format!("CAS contention updating '{sid}'"))
    }
}

struct TurnDone {
    turn_id: String,
    status: TurnCompletionStatus,
    message: Option<String>,
    stop_reason: Option<String>,
    error: Option<TurnFailure>,
    usage: Option<AgentUsageReport>,
    checkpoint: Option<SessionCheckpoint>,
}

fn require_cap(
    rt: &Arc<dyn AgentRuntime>,
    name: &str,
    check: impl FnOnce(&AgentCapabilities) -> bool,
) -> Result<(), String> {
    check(&rt.descriptor().capabilities)
        .then_some(())
        .ok_or_else(|| {
            format!(
                "runtime '{}' does not advertise capability '{name}'",
                rt.descriptor().runtime_id
            )
        })
}

fn spawn_child_session_boxed(
    coord: AgentCoordinator,
    req: CreateSessionRequest,
    parent_session_id: String,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<AgentSessionRecord, String>> + Send>>
{
    Box::pin(async move {
        coord
            .create_session_with_parent(req, Some(parent_session_id))
            .await
    })
}

fn finish_active(popped: Option<ActiveTurn>, sid: &str, reason: &str, error: Option<TurnFailure>) {
    if let Some(mut t) = popped {
        t.cancel.cancel();
        if let Some(tx) = t.done_tx.take() {
            let status = if error.is_some() {
                TurnCompletionStatus::Failed
            } else {
                TurnCompletionStatus::Interrupted
            };
            let _ = tx.send(TurnOutcome {
                session_id: sid.into(),
                turn_id: t.turn_id,
                status,
                message: None,
                stop_reason: Some(reason.into()),
                error,
                checkpoint: None,
            });
        }
    }
}

fn parse_assignee_handle(raw: &str) -> Result<Handle, String> {
    let h = Handle::parse(raw.trim()).map_err(|_| {
        format!("assignee '{raw}' must be an actor handle (human:<id>, agent:<id>, or role:<id>)")
    })?;
    if !h.is_actor() {
        return Err(format!(
            "assignee '{raw}' must be an actor handle (human:<id>, agent:<id>, or role:<id>), not a node handle"
        ));
    }
    Ok(h)
}

fn attenuate_mounts(
    p: &ComposedAgentProfile,
    mounts: &[McpMountSpec],
) -> Result<Vec<McpMountSpec>, String> {
    let allow: BTreeSet<&str> = p.mcp_capabilities.iter().map(String::as_str).collect();
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    mounts
        .iter()
        .map(|m| {
            let name = req_str("mcp_mount.name", &m.name)?;
            if name.contains("__") {
                return Err(format!(
                    "invalid mcp mount name '{name}': must not contain '__'"
                ));
            }
            if !seen_names.insert(name.to_ascii_lowercase()) {
                return Err(format!(
                    "duplicate mcp mount name '{name}' (case-insensitive)"
                ));
            }
            if allow.is_empty() {
                return Err(format!(
                    "mcp mount '{name}' rejected: agent '{}' allows 0 capabilities",
                    p.agent_id
                ));
            }
            let capabilities = if m.capabilities.is_empty() {
                p.mcp_capabilities.clone()
            } else {
                m.capabilities
                    .iter()
                    .map(|c| {
                        let s = c.trim();
                        allow.contains(s).then(|| s.into()).ok_or_else(|| {
                            format!(
                                "mcp mount '{name}' capability '{s}' not allowed for '{}'",
                                p.agent_id
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?
            };
            Ok(McpMountSpec {
                name,
                transport: m.transport.clone(),
                capabilities,
                has_bearer_auth: m.has_bearer_auth,
            })
        })
        .collect()
}

#[path = "coordinator_ops.rs"]
mod coordinator_ops;
