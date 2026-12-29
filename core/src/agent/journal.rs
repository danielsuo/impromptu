//! Pure, Store-free durable turn journal contract (`TurnJournal`) and checkpoint wire types.

use super::model::{DoorClass, ToolCall, ToolResult};
pub use crate::tool::ToolReplaySafety;
use crate::RefFut;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

pub const TURN_CHECKPOINT_KIND: &str = "turn_checkpoint";
pub const TURN_CHECKPOINT_ID_PREFIX: &str = "turn_checkpoint:";
pub const TURN_LEASE_PREFIX: &str = "lease:turn:";
pub const TURN_SIGNAL_KIND: &str = "turn_signal";
pub const TURN_SIGNAL_ID_PREFIX: &str = "sig:";
pub const SYSTEM_MAINTENANCE_NODE_ID: &str = "system:maintenance";
pub const SYSTEM_MAINTENANCE_KIND: &str = "system_maintenance";
pub const PARK_REASON_SELF_UPDATE_DRAIN: &str = "self_update_drain";
pub const DEFAULT_DRAIN_TIMEOUT_SECS: u64 = 15;
pub const MIN_DRAIN_TIMEOUT_SECS: u64 = 5;
pub const MAX_DRAIN_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_UNSAFE_TOOL_GRACE_SECS: u64 = 10;

pub const DEFAULT_MAX_TURN_CRASH_RESTARTS: u32 = 3;
pub const MIN_TURN_CRASH_RESTARTS: u32 = 1;
pub const MAX_TURN_CRASH_RESTARTS_LIMIT: u32 = 5;
pub const DEFAULT_TURN_LEASE_TTL_MS: i64 = 30_000;
pub const MIN_TURN_LEASE_TTL_MS: i64 = 5_000;
pub const MAX_TURN_LEASE_TTL_MS: i64 = 300_000;

pub const E_EXECUTION_UNKNOWN: &str = "E_EXECUTION_UNKNOWN";
pub const E_LEASE_LOST: &str = "E_LEASE_LOST";

pub const TURN_CHECKPOINT_STATUS_TAGS: &[&str] = &[
    "status:running", "status:parked", "status:resuming",
    "status:done", "status:aborted", "status:failed",
];
pub const TURN_SIGNAL_STATUS_TAGS: &[&str] = &["status:pending", "status:consumed", "status:expired"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnPhase {
    Started, ModelCalling, ModelCompleted, ToolIntent, ToolExecuting, ToolCompleted,
    Parked, Resuming, Done, Aborted, Failed,
}

impl TurnPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started", Self::ModelCalling => "model_calling",
            Self::ModelCompleted => "model_completed", Self::ToolIntent => "tool_intent",
            Self::ToolExecuting => "tool_executing", Self::ToolCompleted => "tool_completed",
            Self::Parked => "parked", Self::Resuming => "resuming",
            Self::Done => "done", Self::Aborted => "aborted", Self::Failed => "failed",
        }
    }
    pub const fn status_tag(self) -> &'static str {
        match self {
            Self::Started | Self::ModelCalling | Self::ModelCompleted
            | Self::ToolIntent | Self::ToolExecuting | Self::ToolCompleted => "status:running",
            Self::Parked => "status:parked", Self::Resuming => "status:resuming",
            Self::Done => "status:done", Self::Aborted => "status:aborted", Self::Failed => "status:failed",
        }
    }
    pub const fn is_terminal(self) -> bool { matches!(self, Self::Done | Self::Aborted | Self::Failed) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason { CleanPark, SigtermPause, SelfUpdateDrain }

impl ShutdownReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CleanPark => "clean_park",
            Self::SigtermPause => "sigterm_pause",
            Self::SelfUpdateDrain => PARK_REASON_SELF_UPDATE_DRAIN,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceMode {
    #[default]
    Live,
    Draining,
}

impl MaintenanceMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Draining => "draining",
        }
    }

    pub const fn is_draining(self) -> bool {
        matches!(self, Self::Draining)
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "live" => Ok(Self::Live),
            "draining" => Ok(Self::Draining),
            other => Err(format!("invalid maintenance mode '{other}' (expected 'live' or 'draining')")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaintenanceState {
    #[serde(default)]
    pub mode: MaintenanceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsafe_tool_grace_secs: Option<u64>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl MaintenanceState {
    pub fn live(now_ms: i64) -> Self {
        Self {
            mode: MaintenanceMode::Live,
            run_id: None,
            target_slot: None,
            started_at_ms: None,
            drain_timeout_secs: None,
            unsafe_tool_grace_secs: None,
            updated_at_ms: now_ms,
        }
    }

    pub fn draining(
        run_id: impl Into<String>,
        target_slot: Option<String>,
        started_at_ms: i64,
        drain_timeout_secs: Option<u64>,
        unsafe_tool_grace_secs: Option<u64>,
    ) -> Self {
        Self {
            mode: MaintenanceMode::Draining,
            run_id: Some(run_id.into()),
            target_slot,
            started_at_ms: Some(started_at_ms),
            drain_timeout_secs: drain_timeout_secs
                .map(|s| s.clamp(MIN_DRAIN_TIMEOUT_SECS, MAX_DRAIN_TIMEOUT_SECS)),
            unsafe_tool_grace_secs,
            updated_at_ms: started_at_ms,
        }
    }

    pub const fn is_draining(&self) -> bool {
        self.mode.is_draining()
    }

    pub fn drain_timeout(&self) -> Duration {
        let secs = self
            .drain_timeout_secs
            .unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS)
            .clamp(MIN_DRAIN_TIMEOUT_SECS, MAX_DRAIN_TIMEOUT_SECS);
        Duration::from_secs(secs)
    }

    pub fn unsafe_tool_grace(&self) -> Duration {
        let drain_secs = self
            .drain_timeout_secs
            .unwrap_or(DEFAULT_DRAIN_TIMEOUT_SECS)
            .clamp(MIN_DRAIN_TIMEOUT_SECS, MAX_DRAIN_TIMEOUT_SECS);
        let secs = self
            .unsafe_tool_grace_secs
            .unwrap_or(DEFAULT_UNSAFE_TOOL_GRACE_SECS)
            .min(drain_secs);
        Duration::from_secs(secs)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MaintenanceDrainOutcome {
    Parked {
        checkpoint: TurnCheckpointState,
        unsafe_tool_completed: bool,
        unsafe_tool_timed_out: bool,
    },
    AlreadyParked {
        checkpoint: TurnCheckpointState,
    },
    AlreadyTerminal {
        checkpoint: TurnCheckpointState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingToolIntent {
    pub tool_call_id: String,
    pub tool_name: String,
    pub args_sha256: String,
    pub recorded_door: DoorClass,
    pub recorded_replay: ToolReplaySafety,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveToolIntent {
    pub tool_call_id: String,
    pub tool_name: String,
    #[serde(default)]
    pub args: Value,
    pub args_sha256: String,
    pub recorded_door: DoorClass,
    pub recorded_replay: ToolReplaySafety,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    pub fencing_token: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ToolOutcomeRecord {
    pub tool_call_id: String,
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_ref: Option<String>,
    pub ok: bool,
    pub output: Result<String, String>,
    #[serde(default)]
    pub tainted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

impl ToolOutcomeRecord {
    pub fn to_tool_result(&self) -> ToolResult {
        ToolResult { id: self.tool_call_id.clone(), name: self.tool_name.clone(), output: self.output.clone(), parts: Vec::new() }
    }
    pub fn execution_unknown(tool_call_id: impl Into<String>, tool_name: impl Into<String>, msg: String) -> Self {
        Self {
            tool_call_id: tool_call_id.into(), tool_name: tool_name.into(), outcome_ref: None,
            ok: false, output: Err(msg), tainted: false, error_code: Some(E_EXECUTION_UNKNOWN.to_string()),
        }
    }
}

const fn default_max_crash_restarts() -> u32 { DEFAULT_MAX_TURN_CRASH_RESTARTS }
pub fn clamp_max_crash_restarts(raw: u32) -> u32 { raw.clamp(MIN_TURN_CRASH_RESTARTS, MAX_TURN_CRASH_RESTARTS_LIMIT) }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnCheckpointState {
    pub turn_id: String,
    pub phase: TurnPhase,
    pub step: u64,
    pub last_fencing_token: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_event_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiating_principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_cache_uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_msg_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_calls: Vec<PendingToolIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_intent: Option<ActiveToolIntent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_intents: Vec<ActiveToolIntent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_tools: Vec<ToolOutcomeRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub park_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_after_ms: Option<u64>,
    #[serde(default)]
    pub clean_shutdown: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shutdown_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_signal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_at_ms: Option<i64>,
    #[serde(default)]
    pub crash_restarts: u32,
    #[serde(default = "default_max_crash_restarts")]
    pub max_crash_restarts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl TurnCheckpointState {
    pub fn started(turn_id: impl Into<String>, fencing_token: u64) -> Self {
        Self {
            turn_id: turn_id.into(), phase: TurnPhase::Started, step: 0, last_fencing_token: fencing_token,
            wake_event_seq: None, initiating_principal: None, provenance: None, provider_cache_uuid: None,
            request_sha256: None, assistant_msg_ref: None, pending_calls: Vec::new(), active_intent: None,
            active_intents: Vec::new(), completed_tools: Vec::new(), park_reason: None, wake_on: Vec::new(),
            wake_after_ms: None, clean_shutdown: false, shutdown_reason: None, wake_signal_id: None,
            resumed_at_ms: None, crash_restarts: 0, max_crash_restarts: DEFAULT_MAX_TURN_CRASH_RESTARTS,
            error: None, updated_at_ms: epoch_now_ms(),
        }
    }

    pub fn uncompleted_intents(&self) -> Vec<ActiveToolIntent> {
        let done: BTreeSet<&str> = self.completed_tools.iter().map(|c| c.tool_call_id.as_str()).collect();
        if !self.active_intents.is_empty() {
            self.active_intents.iter().filter(|i| !done.contains(i.tool_call_id.as_str())).cloned().collect()
        } else if let Some(ref i) = self.active_intent {
            if !done.contains(i.tool_call_id.as_str()) { vec![i.clone()] } else { Vec::new() }
        } else {
            Vec::new()
        }
    }

    pub fn is_maintenance_parked(&self) -> bool {
        self.phase == TurnPhase::Parked
            && self.clean_shutdown
            && self.park_reason.as_deref() == Some(PARK_REASON_SELF_UPDATE_DRAIN)
    }

    pub fn has_unsafe_or_one_way_intent(&self) -> bool {
        self.uncompleted_intents().into_iter().any(|intent| {
            intent.recorded_door == DoorClass::OneWay
                || intent.recorded_replay == ToolReplaySafety::Unsafe
        })
    }

    pub fn merge_patch(&self, prev: Option<&Value>) -> Result<Value, String> {
        let mut next_obj = serde_json::to_value(self).map_err(|e| e.to_string())?
            .as_object().cloned().ok_or_else(|| "checkpoint must serialize to JSON object".to_string())?;
        if let Some(prev_obj) = prev.and_then(Value::as_object) {
            for k in prev_obj.keys() {
                if !next_obj.contains_key(k) { next_obj.insert(k.clone(), Value::Null); }
            }
        }
        Ok(Value::Object(next_obj))
    }

    pub fn stalled_inbox_body(&self, max_crash_restarts: u32) -> Value {
        json!({
            "inbox_kind": "decision_request", "status": "pending", "attention_reason": "stalled",
            "blocked_kind": "stalled", "turn_id": self.turn_id,
            "crash_restarts": self.crash_restarts, "max_crash_restarts": max_crash_restarts, "reason": self.error,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnSignalKind {
    #[serde(rename = "tool_access.resolved")]
    ToolAccessResolved,
    #[serde(rename = "approval.resolved")]
    ApprovalResolved,
    #[serde(rename = "input.responded")]
    InputResponded,
    #[serde(rename = "cmd.completed")]
    CmdCompleted,
    #[serde(rename = "timer")]
    Timer,
}

impl TurnSignalKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ToolAccessResolved => "tool_access.resolved", Self::ApprovalResolved => "approval.resolved",
            Self::InputResponded => "input.responded", Self::CmdCompleted => "cmd.completed", Self::Timer => "timer",
        }
    }
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "tool_access.resolved" => Ok(Self::ToolAccessResolved),
            "approval.resolved" => Ok(Self::ApprovalResolved),
            "input.responded" => Ok(Self::InputResponded),
            "cmd.completed" => Ok(Self::CmdCompleted),
            "timer" => Ok(Self::Timer),
            other => Err(format!("unknown turn_signal kind '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnSignalStatus { Pending, Consumed, Expired }

impl TurnSignalStatus {
    pub const fn status_tag(self) -> &'static str {
        match self { Self::Pending => "status:pending", Self::Consumed => "status:consumed", Self::Expired => "status:expired" }
    }
    pub fn from_tags(tags: &[String]) -> Result<Self, String> {
        let mut found = None;
        for t in tags {
            let parsed = match t.as_str() {
                "status:pending" => Some(Self::Pending), "status:consumed" => Some(Self::Consumed),
                "status:expired" => Some(Self::Expired),
                _ if t.starts_with("status:") => return Err(format!("invalid turn_signal status tag '{t}'")),
                _ => None,
            };
            if let Some(st) = parsed {
                if found.is_some_and(|prev| prev != st) { return Err("conflicting status:* tags on turn_signal".into()); }
                found = Some(st);
            }
        }
        found.ok_or_else(|| "turn_signal node missing status:* tag".to_string())
    }
}

const fn default_signal_status() -> TurnSignalStatus { TurnSignalStatus::Pending }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TurnSignalRecord {
    pub id: String,
    pub turn_id: String,
    pub signal_key: String,
    pub signal_kind: TurnSignalKind,
    #[serde(default)]
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_event_seq: Option<u64>,
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    #[serde(default = "default_signal_status")]
    pub status: TurnSignalStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TurnLeaseHandle {
    pub turn_id: String,
    pub lease_id: String,
    pub fencing_token: u64,
    pub ttl_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OpDedupeProbe {
    Absent,
    Pending,
    Committed { outcome: Value },
    Rejected { error: String, outcome: Option<Value> },
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnLeaseError {
    LeaseLost(String), Contended(String), Conflict(String), Backend(String),
}

impl fmt::Display for TurnLeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LeaseLost(m) => write!(f, "{E_LEASE_LOST}: {m}"),
            Self::Contended(m) => write!(f, "lease contended: {m}"),
            Self::Conflict(m) => write!(f, "conflict: {m}"),
            Self::Backend(m) => write!(f, "backend error: {m}"),
        }
    }
}

impl std::error::Error for TurnLeaseError {}

#[derive(Debug, Clone, PartialEq)]
pub enum AcquireTurnOutcome {
    Fresh { lease: TurnLeaseHandle },
    Recovered { lease: TurnLeaseHandle, checkpoint: TurnCheckpointState },
    Stalled { checkpoint: TurnCheckpointState, inbox_node_id: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParkReleaseOutcome { ParkedReleased, SignalArrived(Vec<TurnSignalRecord>) }

#[derive(Debug, Clone, PartialEq)]
pub enum RecoveryDecision {
    Fresh { lease: TurnLeaseHandle },
    AlreadyTerminal { checkpoint: TurnCheckpointState },
    Stalled { checkpoint: TurnCheckpointState, inbox_node_id: Option<String> },
    StillParked { lease: TurnLeaseHandle, checkpoint: TurnCheckpointState },
    ResumedFromPark { lease: TurnLeaseHandle, checkpoint: TurnCheckpointState, signal: TurnSignalRecord },
    Resume {
        lease: TurnLeaseHandle, checkpoint: TurnCheckpointState,
        replay_tools: Vec<ToolCall>, synthesized_results: Vec<ToolResult>,
    },
}

/// Store-free async durability contract implemented by `StoreTurnJournal` (`RefFut`, zero `async_trait`).
pub trait TurnJournal: Send + Sync {
    fn acquire_or_steal_lease<'a>(&'a self, turn_id: &'a str, ttl_ms: Option<i64>) -> RefFut<'a, Result<AcquireTurnOutcome, TurnLeaseError>>;
    fn renew_lease<'a>(&'a self, lease: &'a TurnLeaseHandle) -> RefFut<'a, Result<TurnLeaseHandle, TurnLeaseError>>;
    fn commit_phase<'a>(&'a self, lease: &'a TurnLeaseHandle, next: &'a TurnCheckpointState) -> RefFut<'a, Result<TurnCheckpointState, TurnLeaseError>>;
    fn emit_signal<'a>(&'a self, turn_id: &'a str, signal_key: &'a str, kind: TurnSignalKind, payload: Value, source_event_seq: Option<u64>, expires_at_ms: Option<i64>) -> RefFut<'a, Result<TurnSignalRecord, TurnLeaseError>>;
    fn check_signal<'a>(&'a self, turn_id: &'a str, wake_on: &'a [String]) -> RefFut<'a, Result<Vec<TurnSignalRecord>, TurnLeaseError>>;
    fn consume_signal<'a>(&'a self, lease: &'a TurnLeaseHandle, signal_id: &'a str) -> RefFut<'a, Result<TurnSignalRecord, TurnLeaseError>>;
    fn release_park<'a>(&'a self, lease: &'a TurnLeaseHandle, checkpoint: &'a TurnCheckpointState, awaited_signal_keys: &'a [String]) -> RefFut<'a, Result<ParkReleaseOutcome, TurnLeaseError>>;
    fn release_terminal<'a>(&'a self, lease: &'a TurnLeaseHandle, checkpoint: &'a TurnCheckpointState) -> RefFut<'a, Result<(), TurnLeaseError>>;
    fn probe_op<'a>(&'a self, client_op_id: &'a str) -> RefFut<'a, Result<OpDedupeProbe, TurnLeaseError>>;
    fn load_checkpoint<'a>(&'a self, turn_id: &'a str) -> RefFut<'a, Result<Option<TurnCheckpointState>, TurnLeaseError>>;
}

/// Active turn session capable of cooperatively parking for `system:maintenance` (`RefFut`, zero `async_trait`).
pub trait MaintenanceDrainTurn: Send + Sync {
    fn turn_id(&self) -> &str;
    fn drain_for_maintenance<'a>(
        &'a self,
        step: Option<u64>,
        tool_cancel: &'a CancellationToken,
        unsafe_tool_grace: Duration,
    ) -> RefFut<'a, Result<MaintenanceDrainOutcome, TurnLeaseError>>;
}

/// Polling configuration for `op_dedupe` reconciliation inside [`reconstruct_and_resume`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryPollConfig {
    pub pending_attempts: usize,
    pub pending_interval: Duration,
}

impl Default for RecoveryPollConfig {
    fn default() -> Self {
        Self { pending_attempts: 4, pending_interval: Duration::from_millis(25) }
    }
}

fn outcome_value_to_text(val: Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s,
        other => other.to_string(),
    }
}

fn synthesize_unsafe_outcome(intent: &ActiveToolIntent, reason: String) -> (ToolOutcomeRecord, ToolResult) {
    let rec = ToolOutcomeRecord::execution_unknown(&intent.tool_call_id, &intent.tool_name, reason);
    let tr = rec.to_tool_result();
    (rec, tr)
}

async fn resolve_op_dedupe_intent(
    journal: &dyn TurnJournal,
    intent: &ActiveToolIntent,
    op_id: &str,
    poll: RecoveryPollConfig,
) -> Result<Option<(ToolOutcomeRecord, ToolResult)>, TurnLeaseError> {
    let mut probe = journal.probe_op(op_id).await?;
    let mut attempts = 0usize;
    while matches!(probe, OpDedupeProbe::Pending) && attempts < poll.pending_attempts {
        attempts += 1;
        tokio::time::sleep(poll.pending_interval).await;
        probe = journal.probe_op(op_id).await?;
    }
    match probe {
        OpDedupeProbe::Absent => Ok(None),
        OpDedupeProbe::Committed { outcome } => {
            let rec = ToolOutcomeRecord {
                tool_call_id: intent.tool_call_id.clone(),
                tool_name: intent.tool_name.clone(),
                outcome_ref: None,
                ok: true,
                output: Ok(outcome_value_to_text(outcome)),
                tainted: false,
                error_code: None,
            };
            let tr = rec.to_tool_result();
            Ok(Some((rec, tr)))
        }
        OpDedupeProbe::Rejected { error, .. } => {
            let rec = ToolOutcomeRecord {
                tool_call_id: intent.tool_call_id.clone(),
                tool_name: intent.tool_name.clone(),
                outcome_ref: None,
                ok: false,
                output: Err(error),
                tainted: false,
                error_code: Some("E_HANDLER_FAILED".to_string()),
            };
            let tr = rec.to_tool_result();
            Ok(Some((rec, tr)))
        }
        OpDedupeProbe::Pending => Ok(Some(synthesize_unsafe_outcome(
            intent,
            format!(
                "[{E_EXECUTION_UNKNOWN}] Tool '{}' op_dedupe '{op_id}' remained pending across recovery wait; not replaying",
                intent.tool_name
            ),
        ))),
        OpDedupeProbe::Unknown => Ok(Some(synthesize_unsafe_outcome(
            intent,
            format!(
                "[{E_EXECUTION_UNKNOWN}] Tool '{}' interrupted with op_dedupe status=unknown; manual retry or confirmation required",
                intent.tool_name
            ),
        ))),
    }
}

async fn resolve_uncompleted_intents(
    journal: &dyn TurnJournal,
    checkpoint: &mut TurnCheckpointState,
    registry: &BTreeMap<String, (DoorClass, ToolReplaySafety)>,
    poll: RecoveryPollConfig,
) -> Result<(Vec<ToolCall>, Vec<ToolResult>), TurnLeaseError> {
    let uncompleted = checkpoint.uncompleted_intents();
    let mut replay_tools = Vec::new();
    let mut synthesized_results = Vec::new();
    for intent in &uncompleted {
        if let Some(ref op_id) = intent.client_op_id {
            if let Some((rec, tr)) = resolve_op_dedupe_intent(journal, intent, op_id, poll).await? {
                checkpoint.completed_tools.push(rec);
                synthesized_results.push(tr);
                continue;
            }
        }
        let current_safe = registry.get(&intent.tool_name).copied().is_some_and(|(door, current_replay)| {
            door != DoorClass::OneWay
                && intent.recorded_replay == ToolReplaySafety::Safe
                && current_replay.effective_for_door(door) == ToolReplaySafety::Safe
        });
        if current_safe {
            replay_tools.push(ToolCall {
                id: intent.tool_call_id.clone(),
                name: intent.tool_name.clone(),
                args: intent.args.clone(),
                signature: None,
            });
        } else {
            let reason = format!(
                "[{E_EXECUTION_UNKNOWN}] Tool '{}' interrupted by crash with replay=unsafe; manual retry or confirmation required",
                intent.tool_name
            );
            let (rec, tr) = synthesize_unsafe_outcome(intent, reason);
            checkpoint.completed_tools.push(rec);
            synthesized_results.push(tr);
        }
    }
    Ok((replay_tools, synthesized_results))
}

fn narrow_active_intents_to_replay(checkpoint: &mut TurnCheckpointState, replay_tools: &[ToolCall]) {
    if replay_tools.is_empty() {
        checkpoint.active_intent = None;
        checkpoint.active_intents.clear();
    } else {
        let replay_ids: BTreeSet<&str> = replay_tools.iter().map(|tc| tc.id.as_str()).collect();
        let narrowed: Vec<ActiveToolIntent> = checkpoint
            .uncompleted_intents()
            .into_iter()
            .filter(|i| replay_ids.contains(i.tool_call_id.as_str()))
            .collect();
        checkpoint.active_intent = narrowed.first().cloned();
        checkpoint.active_intents = narrowed;
    }
}

/// Reconstructs turn state on restart/steal and enforces dual-checked replay safety,
/// buffered `turn_signal` wake consumption, and maintenance-drain rehydration.
pub async fn reconstruct_and_resume(
    journal: &dyn TurnJournal,
    turn_id: &str,
    registry: &BTreeMap<String, (DoorClass, ToolReplaySafety)>,
    poll: RecoveryPollConfig,
) -> Result<RecoveryDecision, TurnLeaseError> {
    let (lease, mut checkpoint) = match journal.acquire_or_steal_lease(turn_id, None).await? {
        AcquireTurnOutcome::Fresh { lease } => return Ok(RecoveryDecision::Fresh { lease }),
        AcquireTurnOutcome::Stalled { checkpoint, inbox_node_id } => {
            return Ok(RecoveryDecision::Stalled { checkpoint, inbox_node_id });
        }
        AcquireTurnOutcome::Recovered { lease, checkpoint } => (lease, checkpoint),
    };

    if checkpoint.phase.is_terminal() {
        journal.release_terminal(&lease, &checkpoint).await?;
        return Ok(RecoveryDecision::AlreadyTerminal { checkpoint });
    }

    if checkpoint.phase == TurnPhase::Parked {
        if checkpoint.is_maintenance_parked() {
            let signals = journal.check_signal(turn_id, &[]).await?;
            let mut first_signal_id = None;
            for sig in signals {
                let consumed = journal.consume_signal(&lease, &sig.id).await?;
                if first_signal_id.is_none() {
                    first_signal_id = Some(consumed.id);
                }
            }
            if let Some(sig_id) = first_signal_id {
                checkpoint.wake_signal_id = Some(sig_id);
            }
            let (replay_tools, synthesized_results) =
                resolve_uncompleted_intents(journal, &mut checkpoint, registry, poll).await?;
            narrow_active_intents_to_replay(&mut checkpoint, &replay_tools);
            checkpoint.phase = TurnPhase::Resuming;
            checkpoint.park_reason = None;
            checkpoint.clean_shutdown = false;
            checkpoint.shutdown_reason = None;
            checkpoint.resumed_at_ms = Some(epoch_now_ms());
            checkpoint.last_fencing_token = lease.fencing_token;
            checkpoint.updated_at_ms = epoch_now_ms();
            let committed = journal.commit_phase(&lease, &checkpoint).await?;
            return Ok(RecoveryDecision::Resume {
                lease,
                checkpoint: committed,
                replay_tools,
                synthesized_results,
            });
        }

        let signals = journal.check_signal(turn_id, &checkpoint.wake_on).await?;
        if let Some(first) = signals.into_iter().next() {
            let consumed = journal.consume_signal(&lease, &first.id).await?;
            checkpoint.phase = TurnPhase::Resuming;
            checkpoint.clean_shutdown = false;
            checkpoint.shutdown_reason = None;
            checkpoint.wake_signal_id = Some(consumed.id.clone());
            checkpoint.resumed_at_ms = Some(epoch_now_ms());
            checkpoint.last_fencing_token = lease.fencing_token;
            checkpoint.updated_at_ms = epoch_now_ms();
            let committed = journal.commit_phase(&lease, &checkpoint).await?;
            return Ok(RecoveryDecision::ResumedFromPark {
                lease,
                checkpoint: committed,
                signal: consumed,
            });
        }
        return Ok(RecoveryDecision::StillParked { lease, checkpoint });
    }

    let (replay_tools, synthesized_results) =
        resolve_uncompleted_intents(journal, &mut checkpoint, registry, poll).await?;
    if !synthesized_results.is_empty() {
        if replay_tools.is_empty() {
            checkpoint.phase = TurnPhase::ToolCompleted;
        }
        narrow_active_intents_to_replay(&mut checkpoint, &replay_tools);
        checkpoint.last_fencing_token = lease.fencing_token;
        checkpoint.updated_at_ms = epoch_now_ms();
        checkpoint = journal.commit_phase(&lease, &checkpoint).await?;
    }
    Ok(RecoveryDecision::Resume { lease, checkpoint, replay_tools, synthesized_results })
}

pub fn validate_turn_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 { return Err("turn_id must be 1..=128 bytes".into()); }
    if !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        return Err(format!("turn_id '{trimmed}' must contain only ASCII [A-Za-z0-9._-]"));
    }
    Ok(trimmed.to_string())
}

pub fn turn_checkpoint_node_id(turn_id: &str) -> Result<String, String> { Ok(format!("{TURN_CHECKPOINT_ID_PREFIX}{}", validate_turn_id(turn_id)?)) }
pub fn turn_lease_node_id(turn_id: &str) -> Result<String, String> { Ok(format!("{TURN_LEASE_PREFIX}{}", validate_turn_id(turn_id)?)) }

pub fn turn_signal_node_id(turn_id: &str, signal_key: &str) -> Result<String, String> {
    let tid = validate_turn_id(turn_id)?;
    let key = signal_key.trim();
    if key.is_empty() || key.len() > 128 || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("signal_key must be 1..=128 non-whitespace characters".into());
    }
    Ok(format!("{TURN_SIGNAL_ID_PREFIX}{tid}:{key}"))
}

pub fn epoch_now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)).unwrap_or(0)
}

pub fn canonical_json_sha256(value: &Value) -> String {
    let mut buf = Vec::new();
    write_canonical_json(value, &mut buf);
    sha256_hex(&buf)
}

fn write_canonical_json(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Value::String(s) => out.extend_from_slice(&serde_json::to_vec(s).unwrap_or_else(|_| b"\"\"".to_vec())),
        Value::Array(arr) => {
            out.push(b'[');
            for (idx, item) in arr.iter().enumerate() { if idx > 0 { out.push(b','); } write_canonical_json(item, out); }
            out.push(b']');
        }
        Value::Object(map) => {
            out.push(b'{');
            let mut entries: Vec<(&str, &Value)> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_unstable_by_key(|(k, _)| *k);
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 { out.push(b','); }
                out.extend_from_slice(&serde_json::to_vec(k).unwrap_or_else(|_| b"\"\"".to_vec()));
                out.push(b':');
                write_canonical_json(v, out);
            }
            out.push(b'}');
        }
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest { let _ = write!(out, "{b:02x}"); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_safety_and_canonical_hash_invariants() {
        assert_eq!(ToolReplaySafety::default_for_door(DoorClass::Read), ToolReplaySafety::Safe);
        assert_eq!(ToolReplaySafety::default_for_door(DoorClass::TwoWay), ToolReplaySafety::Unsafe);
        assert!(ToolReplaySafety::Safe.validate_for_door(DoorClass::OneWay).is_err());
        assert_eq!(ToolReplaySafety::Safe.effective_for_door(DoorClass::OneWay), ToolReplaySafety::Unsafe);
        assert_eq!(TurnPhase::Parked.status_tag(), "status:parked");
        assert!(TurnPhase::Done.is_terminal());

        let a = json!({"b": 1, "a": {"y": true, "x": [1, 2]}});
        let b = json!({"a": {"x": [1, 2], "y": true}, "b": 1});
        assert_eq!(canonical_json_sha256(&a), canonical_json_sha256(&b));

        assert_eq!(turn_checkpoint_node_id("t-1").unwrap(), "turn_checkpoint:t-1");
        assert_eq!(turn_lease_node_id("t-1").unwrap(), "lease:turn:t-1");
        assert_eq!(turn_signal_node_id("t-1", "timer").unwrap(), "sig:t-1:timer");
    }
}
