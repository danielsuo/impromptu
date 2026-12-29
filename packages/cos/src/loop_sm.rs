//! Pure structured event-loop state machine, durable node types, deterministic
//! ID builders, `ScopeBudget` split/settle helpers, and agent-step tool-policy
//! clamps for `packages/cos` (zero Store I/O).

use crate::catalog::CosScopePolicy;
use crate::event::{hash_parts, validate_key, CausationMeta};
use crate::graph::{EdgeClass, ValidatedLoopGraph};
use crate::manifest::{
    ActingMode, AgentStep, LoopCardinality, LoopDef, LoopStep, StagePolicy, WaitStep,
};
use crate::tables::{CosBudgetLedgerRow, CosTimerSpec, TimerKind};
use crate::{
    CosError, CosErrorCode, CLIENT_OP_ID_PREFIX, DENIED_AGENT_STEP_TOOLS, EVENT_DRAFT_STAGED,
    EVENT_LOOP_TRANSITION, EVENT_TIMER_DUE, ID_PREFIX_DRAFT, ID_PREFIX_LOOP_RUN,
    LEASE_PREFIX_COS_PUMP, LEASE_PREFIX_COS_RUN, MAX_DESCRIPTION_BYTES, MAX_DRAFT_PAYLOAD_BYTES,
    MAX_DURATION_MS, MAX_EVENT_HOPS_CAP, MAX_FAIL_BACKOFF_MS, MAX_TEXT_BYTES,
    MIN_COOLDOWN_FLOOR_MS, QUIET_STREAK_BACKOFF_MS, ROLLING_24H_WINDOW_MS, TAG_PREFIX_STATUS,
};
use impromptu_core::pkg::has_proto_key;
use impromptu_core::protocol::{Action, ScopeBudget};
use impromptu_core::state::{
    format_agent_command_id, is_human_principal, parse_lease_node_id, sha256_hex_json,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::types::{RejectionDisposition, TrustClass};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

const CLIENT_OP_ID_HEX_LEN: usize = 48;
const MAX_VERBATIM_SUBJECT_KEY_BYTES: usize = 128;
const SINGLETON_RUN_KEY: &str = "singleton";
const DEFAULT_AGENT_CHILD_TOKENS: i64 = 8_000;

/// Canonical 8-state `cos.loop_run` lifecycle matching `protocol/policy.overlay.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoopRunStatus {
    Ready,
    Running,
    Sleeping,
    WaitingEvent,
    PausedHuman,
    Paused,
    CircuitOpen,
    Done,
}

impl LoopRunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Sleeping => "sleeping",
            Self::WaitingEvent => "waiting_event",
            Self::PausedHuman => "paused_human",
            Self::Paused => "paused",
            Self::CircuitOpen => "circuit_open",
            Self::Done => "done",
        }
    }

    pub fn tag(self) -> String {
        format!("{TAG_PREFIX_STATUS}{}", self.as_str())
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ready" => Some(Self::Ready),
            "running" => Some(Self::Running),
            "sleeping" => Some(Self::Sleeping),
            "waiting_event" => Some(Self::WaitingEvent),
            "paused_human" => Some(Self::PausedHuman),
            "paused" => Some(Self::Paused),
            "circuit_open" => Some(Self::CircuitOpen),
            "done" => Some(Self::Done),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done)
    }

    pub const fn counts_as_active(self) -> bool {
        !matches!(self, Self::Done)
    }

    pub const fn is_pausable_by_scope(self) -> bool {
        matches!(self, Self::Ready | Self::Sleeping | Self::WaitingEvent)
    }
}

/// Terminal outcome recorded on `cos.loop_run.outcome` (`schema:cos.loop_run@1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoopOutcome {
    Completed,
    NoAction,
    Cancelled,
    Expired,
    BudgetExhausted,
}

impl LoopOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::NoAction => "no_action",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::BudgetExhausted => "budget_exhausted",
        }
    }
}

/// Human decision recorded on `cos.draft.approval_decision` (`schema:cos.draft@1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DraftDecision {
    Approved,
    Rejected,
    Edited,
    Expired,
}

impl DraftDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Edited => "edited",
            Self::Expired => "expired",
        }
    }
}

/// Deterministic event matcher for [`LoopTransition::WaitForEvent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventMatcher {
    pub trigger_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_key: Option<String>,
}

impl EventMatcher {
    pub fn validate(&self) -> Result<(), CosError> {
        validate_key(&self.trigger_id, "matcher.trigger_id")?;
        for (idx, kind) in self.event_kinds.iter().enumerate() {
            validate_key(kind, &format!("matcher.event_kinds[{idx}]"))?;
        }
        if let Some(ref sk) = self.subject_key {
            validate_key(sk, "matcher.subject_key")?;
        }
        Ok(())
    }

    /// Returns `true` when an incoming trigger item satisfies this matcher.
    pub fn matches_event(
        &self,
        trigger_id: &str,
        event_kind: &str,
        subject_key: Option<&str>,
    ) -> bool {
        if self.trigger_id != trigger_id {
            return false;
        }
        if !self.event_kinds.is_empty() && !self.event_kinds.iter().any(|k| k == event_kind) {
            return false;
        }
        if let Some(ref expected_sk) = self.subject_key {
            if subject_key != Some(expected_sk.as_str()) {
                return false;
            }
        }
        true
    }
}

/// Structured preview of an outbound action staged by [`LoopTransition::PauseForHuman`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HumanPreviewSpec {
    pub target_tool: String,
    pub payload: Map<String, Value>,
    pub preview_summary: String,
    pub approver_principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_policy: Option<StagePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_class: Option<TrustClass>,
    /// Optional explicit short suffix (e.g. `"d-91"`) for deterministic draft IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_suffix: Option<String>,
}

impl HumanPreviewSpec {
    pub fn validate(&self) -> Result<(), CosError> {
        validate_key(&self.target_tool, "preview.target_tool")?;
        if self.preview_summary.trim().is_empty()
            || self.preview_summary.len() > MAX_DESCRIPTION_BYTES
        {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                "preview.preview_summary",
                format!("preview_summary must be non-empty and <= {MAX_DESCRIPTION_BYTES} bytes"),
            ));
        }
        let approver = self.approver_principal.trim();
        if approver != self.approver_principal || !is_human_principal(approver) {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                "preview.approver_principal",
                format!(
                    "approver_principal '{}' must be a canonical human:* principal",
                    self.approver_principal
                ),
            ));
        }
        let payload_val = Value::Object(self.payload.clone());
        if has_proto_key(&payload_val, 0) {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                "preview.payload",
                "draft payload must not contain prototype keys",
            ));
        }
        let encoded = serde_json::to_vec(&payload_val).map_err(|err| {
            CosError::at(CosErrorCode::ParseError, "preview.payload", err.to_string())
        })?;
        if encoded.len() > MAX_DRAFT_PAYLOAD_BYTES {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "preview.payload",
                format!(
                    "draft payload size {} exceeds maximum {MAX_DRAFT_PAYLOAD_BYTES} bytes",
                    encoded.len()
                ),
            ));
        }
        if let Some(ref suffix) = self.draft_suffix {
            if !is_safe_id_segment(suffix, 64) {
                return Err(CosError::at(
                    CosErrorCode::InvalidField,
                    "preview.draft_suffix",
                    "draft_suffix must be 1..=64 ASCII [A-Za-z0-9._-]",
                ));
            }
        }
        Ok(())
    }
}

/// Typed step continuation returned by a `probe`, `agent` (`cos_step_return`),
/// or `actuate_draft` step (`specs/cos.md`, 4-variant contract).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "transition", rename_all = "snake_case", deny_unknown_fields)]
pub enum LoopTransition {
    /// Forward jump (within current iteration) or guarded back-edge jump
    /// (strictly to a dominating `loop_header`, incrementing `iteration` and
    /// clamping `delay_ms >= min_cooldown_ms`).
    Goto {
        step: String,
        #[serde(default)]
        delay_ms: u64,
        #[serde(default)]
        reason: String,
    },
    /// Durable deferred choice: wait for a matching event or `timeout_ms` timer.
    WaitForEvent {
        matcher: EventMatcher,
        timeout_ms: u64,
        on_event: String,
        on_timeout: String,
    },
    /// Durable human elicitation: stages `cos:draft:<id>` + `inbox` approval
    /// item and pauses until a verified `human:*` decision.
    PauseForHuman {
        preview: HumanPreviewSpec,
        on_approve: String,
        on_reject: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_edit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_ms: Option<u64>,
    },
    /// Terminal completion of a loop run.
    Done {
        outcome: LoopOutcome,
        #[serde(default)]
        summary: String,
    },
}

/// Durable CAS-fenced `cos.loop_run` node body (`state/schemas/loop_run.schema.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosLoopRun {
    pub acting_mode: ActingMode,
    pub approved_sha256: String,
    pub binding_id: String,
    pub budget: ScopeBudget,
    pub consecutive_errors: u32,
    pub current_step: String,
    pub epoch: u64,
    pub hwm_trust_class: TrustClass,
    pub iteration: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub last_fencing_token: u64,
    pub loop_def_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_due_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<LoopOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_draft_id: Option<String>,
    pub quiet_streak: u32,
    pub scope_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<i64>,
    pub started_at_ms: i64,
    pub step_seq: u64,
    pub steps_in_iter: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub updated_at_ms: i64,
}

impl CosLoopRun {
    /// Builds an RFC 7396 merge patch touching only mutable fields so
    /// `immutable_fields_for_non_human` (`scope_id`, `loop_def_id`,
    /// `approved_sha256`, `acting_mode`) are never rewritten.
    pub fn to_mutable_patch(&self) -> Result<Value, CosError> {
        let budget = serde_json::to_value(self.budget).map_err(|err| {
            CosError::at(CosErrorCode::ParseError, "loop_run.budget", err.to_string())
        })?;
        let hwm = serde_json::to_value(self.hwm_trust_class).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                "loop_run.hwm_trust_class",
                err.to_string(),
            )
        })?;
        Ok(json!({
            "budget": budget,
            "consecutive_errors": self.consecutive_errors,
            "current_step": self.current_step,
            "epoch": self.epoch,
            "hwm_trust_class": hwm,
            "iteration": self.iteration,
            "last_error": self.last_error,
            "last_fencing_token": self.last_fencing_token,
            "next_due_at_ms": self.next_due_at_ms,
            "outcome": self.outcome,
            "pause_reason": self.pause_reason,
            "pending_draft_id": self.pending_draft_id,
            "quiet_streak": self.quiet_streak,
            "snoozed_until_ms": self.snoozed_until_ms,
            "step_seq": self.step_seq,
            "steps_in_iter": self.steps_in_iter,
            "summary": self.summary,
            "updated_at_ms": self.updated_at_ms,
        }))
    }
}

/// Staged outbound action node body (`state/schemas/draft.schema.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosDraft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_decision: Option<DraftDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_digest: Option<String>,
    pub approver_principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    pub created_at_ms: i64,
    pub execution_door: DoorClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    pub hwm_trust_class: TrustClass,
    pub loop_run_id: String,
    pub payload: Map<String, Value>,
    pub payload_sha256: String,
    pub preview_summary: String,
    pub scope_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<i64>,
    pub stage_policy: StagePolicy,
    pub target_tool: String,
}

impl CosDraft {
    /// Computes the canonical SHA-256 hex digest of `self.payload`.
    pub fn compute_payload_sha256(&self) -> String {
        sha256_hex_json(&Value::Object(self.payload.clone()))
    }
}

/// Complete fail-closed `[tool_policy]` preset for unattended CoS `agent` steps
/// (restates `max_door`, `deny`, and `require_one_way_confirmation = true` so
/// role-level policy replacement cannot silently drop a clamp).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CosAgentToolPolicy {
    pub max_door: DoorClass,
    pub deny: BTreeSet<String>,
    pub require_one_way_confirmation: bool,
}

impl CosAgentToolPolicy {
    /// Returns the canonical complete fail-closed preset for CoS agent steps.
    pub fn fail_closed_preset() -> Self {
        Self {
            max_door: DoorClass::Read,
            deny: DENIED_AGENT_STEP_TOOLS
                .iter()
                .map(|t| (*t).to_string())
                .collect(),
            require_one_way_confirmation: true,
        }
    }

    /// Rejects any partial or loosened `CosAgentToolPolicy` override.
    pub fn validate(&self) -> Result<(), CosError> {
        if self.max_door != DoorClass::Read {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                "tool_policy.max_door",
                format!(
                    "CoS agent-step tool_policy.max_door must be 'read' (got '{}')",
                    self.max_door.as_str()
                ),
            ));
        }
        if !self.require_one_way_confirmation {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                "tool_policy.require_one_way_confirmation",
                "CoS agent-step tool_policy must set require_one_way_confirmation = true",
            ));
        }
        for &required in DENIED_AGENT_STEP_TOOLS {
            if !self.deny.contains(required) {
                return Err(CosError::at(
                    CosErrorCode::PolicyViolation,
                    "tool_policy.deny",
                    format!("CoS agent-step tool_policy.deny is missing required clamp '{required}'"),
                ));
            }
        }
        Ok(())
    }
}

impl Default for CosAgentToolPolicy {
    fn default() -> Self {
        Self::fail_closed_preset()
    }
}

/// Validates an [`AgentStep`]'s tool surface against `policy` before spawning.
pub fn validate_agent_step_tools(
    step: &AgentStep,
    policy: &CosAgentToolPolicy,
) -> Result<Vec<String>, CosError> {
    policy.validate()?;
    if step.max_door != DoorClass::Read {
        return Err(CosError::at(
            CosErrorCode::PolicyViolation,
            format!("step.{}.max_door", step.id),
            "unattended agent step max_door must be 'read'",
        ));
    }
    for tool in &step.allowed_tools {
        if policy.deny.contains(tool) || DENIED_AGENT_STEP_TOOLS.contains(&tool.as_str()) {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                format!("step.{}.allowed_tools", step.id),
                format!("agent step '{}' cannot expose denied tool '{tool}'", step.id),
            ));
        }
        if step.stage_target_tool.as_deref() == Some(tool.as_str()) {
            return Err(CosError::at(
                CosErrorCode::PolicyViolation,
                format!("step.{}.allowed_tools", step.id),
                format!(
                    "agent step '{}' cannot expose stage_target_tool '{tool}' directly",
                    step.id
                ),
            ));
        }
    }
    Ok(step.allowed_tools.clone())
}

/// Durable `WaitForEvent` continuation stored inside `cos_budget_ledger.state_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingWait {
    pub matcher: EventMatcher,
    pub on_event: String,
    pub on_timeout: String,
    pub timer_id: String,
    pub due_at_ms: i64,
}

/// Durable `PauseForHuman` continuation stored inside `cos_budget_ledger.state_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingHuman {
    pub draft_id: String,
    pub inbox_id: String,
    pub command_id: String,
    pub payload_sha256: String,
    pub params_sha256: String,
    pub on_approve: String,
    pub on_reject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_edit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

/// Durable auxiliary run state kept in `cos_budget_ledger.state_json` so
/// `cos.loop_run` and `cos.draft` remain strictly faithful to their v1 schemas.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRuntimeState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_pause_status: Option<LoopRunStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_wait: Option<PendingWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_human: Option<PendingHuman>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub causation: Option<CausationMeta>,
}

impl RunRuntimeState {
    pub fn from_value(val: &Value, field: &str) -> Result<Self, CosError> {
        serde_json::from_value(val.clone()).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                field,
                format!("invalid RunRuntimeState: {err}"),
            )
        })
    }

    pub fn to_value(&self) -> Result<Value, CosError> {
        serde_json::to_value(self).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_budget_ledger.state_json",
                err.to_string(),
            )
        })
    }
}

/// Resource usage and taint metadata reported by one step execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepUsage {
    pub tokens: i64,
    pub cost_micros: i64,
    pub repairs: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_trust_class: Option<TrustClass>,
    /// Marks a zero-delta `probe` tick so CoS suppresses `EmitEvent` and writes
    /// `cos_watermarks` / `cos_timers` / `cos_budget_ledger` with `silent: true`.
    #[serde(default)]
    pub quiet: bool,
}

/// Successful output of one `probe` or `agent` step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepOutput {
    pub transition: LoopTransition,
    #[serde(default)]
    pub usage: StepUsage,
}

impl StepOutput {
    pub fn new(transition: LoopTransition) -> Self {
        Self {
            transition,
            usage: StepUsage::default(),
        }
    }

    pub fn with_usage(mut self, usage: StepUsage) -> Self {
        self.usage = usage;
        self
    }
}

/// Closed failure taxonomy governing retry backoff vs. immediate `circuit_open`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepFailureKind {
    Transient,
    Timeout,
    ExecutionUnknown,
    AuthRequired,
    BillingExhausted,
    OneWayDenied,
    InvalidTransition,
    PolicyDenied,
}

impl StepFailureKind {
    pub const fn is_non_retryable(self) -> bool {
        matches!(
            self,
            Self::ExecutionUnknown
                | Self::AuthRequired
                | Self::BillingExhausted
                | Self::OneWayDenied
                | Self::PolicyDenied
        )
    }

    pub const fn is_ambiguous_one_way(self) -> bool {
        matches!(self, Self::Timeout | Self::ExecutionUnknown | Self::Transient)
    }
}

/// Structured step execution failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepError {
    pub kind: StepFailureKind,
    pub message: String,
    #[serde(default)]
    pub usage: StepUsage,
}

impl StepError {
    pub fn new(kind: StepFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            usage: StepUsage::default(),
        }
    }
}

/// Structured rejection when a step returns an undeclared or forbidden transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionRejection {
    pub disposition: RejectionDisposition,
    pub reason: String,
}

/// Child `ScopeBudget` reservation request for an `agent` step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildBudgetRequest {
    pub tokens: i64,
    pub cost_micros: i64,
    pub steps: i64,
    pub agents: i64,
    pub global_repairs: i64,
    pub deadline_ms: i64,
    pub max_depth: i64,
}

impl ChildBudgetRequest {
    /// Builds a bounded default child-scope reservation for an `agent` step
    /// (`agents = 0`, `steps = 1`, `max_depth = min(1, parent.max_depth - 1)`).
    pub fn clamped_for(
        parent: &ScopeBudget,
        max_tokens: Option<i64>,
        timeout_ms: u64,
        now_ms: i64,
    ) -> Self {
        let token_cap = max_tokens.unwrap_or(DEFAULT_AGENT_CHILD_TOKENS).max(0);
        let step_deadline = add_delay_ms(now_ms, timeout_ms);
        let max_depth = if parent.max_depth >= 2 { 1 } else { 0 };
        Self {
            tokens: parent.tokens.min(token_cap).max(0),
            cost_micros: parent.cost_micros.max(0),
            steps: 1,
            agents: 0,
            global_repairs: parent.global_repairs.max(0),
            deadline_ms: parent.deadline_ms.min(step_deadline).max(0),
            max_depth,
        }
    }
}

/// Splits a child `ScopeBudget` from `parent` via [`ScopeBudget::try_split`],
/// returning `(parent_remainder, child_budget)`.
pub fn reserve_agent_child_budget(
    parent: &ScopeBudget,
    req: &ChildBudgetRequest,
) -> Result<(ScopeBudget, ScopeBudget), CosError> {
    let child = ScopeBudget {
        tokens: req.tokens,
        cost_micros: req.cost_micros,
        steps: req.steps,
        agents: req.agents,
        global_repairs: req.global_repairs,
        deadline_ms: req.deadline_ms,
        max_depth: req.max_depth,
    };
    let remainder = parent
        .try_split(&child)
        .map_err(|msg| CosError::at(CosErrorCode::BudgetExhausted, "budget.try_split", msg))?;
    Ok((remainder, child))
}

/// Debits `usage` (plus `1` loop step) from `child` via [`ScopeBudget::try_debit`]
/// and returns unspent additive capacity to `parent_remainder` (keeping the `1`
/// spawned-agent slot debited by `try_split`).
pub fn settle_agent_child_budget(
    parent_remainder: &ScopeBudget,
    child: &ScopeBudget,
    usage: &StepUsage,
) -> Result<ScopeBudget, CosError> {
    let left = child
        .try_debit(usage.tokens, usage.cost_micros, 1, usage.repairs)
        .map_err(|msg| CosError::at(CosErrorCode::BudgetExhausted, "budget.try_debit", msg))?;
    let add = |a: i64, b: i64, field: &str| {
        a.checked_add(b).ok_or_else(|| {
            CosError::at(
                CosErrorCode::OutOfBounds,
                field,
                "budget return overflowed i64",
            )
        })
    };
    let settled = ScopeBudget {
        tokens: add(parent_remainder.tokens, left.tokens, "budget.tokens")?,
        cost_micros: add(
            parent_remainder.cost_micros,
            left.cost_micros,
            "budget.cost_micros",
        )?,
        steps: add(parent_remainder.steps, left.steps, "budget.steps")?,
        agents: add(parent_remainder.agents, left.agents, "budget.agents")?,
        global_repairs: add(
            parent_remainder.global_repairs,
            left.global_repairs,
            "budget.global_repairs",
        )?,
        deadline_ms: parent_remainder.deadline_ms,
        max_depth: parent_remainder.max_depth,
    };
    settled
        .validate()
        .map_err(|msg| CosError::at(CosErrorCode::OutOfBounds, "budget", msg))?;
    Ok(settled)
}

fn is_safe_id_segment(raw: &str, max_len: usize) -> bool {
    !raw.is_empty()
        && raw.len() <= max_len
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn add_delay_ms(now_ms: i64, delay_ms: u64) -> i64 {
    let clamped = delay_ms.min(MAX_DURATION_MS);
    let delta = i64::try_from(clamped).unwrap_or(i64::MAX);
    now_ms.saturating_add(delta)
}

pub(crate) fn truncate_text(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_string()
}

pub(crate) fn failure_backoff_ms(consecutive_errors: u32, min_cooldown_ms: u64) -> u64 {
    let base = min_cooldown_ms.max(MIN_COOLDOWN_FLOOR_MS);
    let shift = consecutive_errors.saturating_sub(1).min(6);
    base.saturating_mul(1u64 << shift).min(MAX_FAIL_BACKOFF_MS)
}

/// Formats and validates `lease:cos:pump:<store_uid>`.
pub fn pump_lease_id(store_uid: &str) -> Result<String, CosError> {
    validate_key(store_uid, "store_uid")?;
    if store_uid.chars().any(char::is_whitespace) {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            "store_uid",
            "store_uid must not contain whitespace",
        ));
    }
    let id = format!("{LEASE_PREFIX_COS_PUMP}{store_uid}");
    parse_lease_node_id(&id)
        .map_err(|msg| CosError::at(CosErrorCode::InvalidField, "pump_lease_id", msg))?;
    Ok(id)
}

/// Formats and validates `lease:cos:run:<run_id>`.
pub fn run_lease_id(run_id: &str) -> Result<String, CosError> {
    validate_key(run_id, "run_id")?;
    if run_id.chars().any(char::is_whitespace) {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            "run_id",
            "run_id must not contain whitespace",
        ));
    }
    let id = format!("{LEASE_PREFIX_COS_RUN}{run_id}");
    parse_lease_node_id(&id)
        .map_err(|msg| CosError::at(CosErrorCode::InvalidField, "run_lease_id", msg))?;
    Ok(id)
}

/// Formats `cos:run:<scope>:<pkg>:<loop_id>:<key>` (`singleton` when `subject_key` is `None`).
pub fn loop_run_id(
    scope_id: &str,
    provider_pkg: &str,
    loop_id: &str,
    subject_key: Option<&str>,
) -> Result<String, CosError> {
    for (val, field) in [
        (scope_id, "scope_id"),
        (provider_pkg, "provider_pkg"),
        (loop_id, "loop_id"),
    ] {
        validate_key(val, field)?;
        if val.chars().any(char::is_whitespace) || val.contains(':') {
            return Err(CosError::at(
                CosErrorCode::InvalidField,
                field,
                format!("{field} must not contain whitespace or ':'"),
            ));
        }
    }
    let key = match subject_key {
        None => SINGLETON_RUN_KEY.to_string(),
        Some(sk) => {
            validate_key(sk, "subject_key")?;
            if is_safe_id_segment(sk, MAX_VERBATIM_SUBJECT_KEY_BYTES) {
                sk.to_string()
            } else {
                let digest = hash_parts("cos_run_key:v1", &[Some(sk)]);
                format!("h-{}", &digest[..24])
            }
        }
    };
    Ok(format!(
        "{ID_PREFIX_LOOP_RUN}{scope_id}:{provider_pkg}:{loop_id}:{key}"
    ))
}

/// Derives a deterministic `cos:draft:<scope>:<suffix>` node ID.
pub fn derive_draft_id(
    scope_id: &str,
    run_id: &str,
    epoch: u64,
    step_seq: u64,
    suffix: Option<&str>,
) -> Result<String, CosError> {
    validate_key(scope_id, "scope_id")?;
    if scope_id.chars().any(char::is_whitespace) || scope_id.contains(':') {
        return Err(CosError::at(
            CosErrorCode::InvalidField,
            "scope_id",
            "scope_id must not contain whitespace or ':'",
        ));
    }
    let tail = match suffix {
        Some(s) => {
            if !is_safe_id_segment(s, 64) {
                return Err(CosError::at(
                    CosErrorCode::InvalidField,
                    "draft_suffix",
                    "draft_suffix must be 1..=64 ASCII [A-Za-z0-9._-]",
                ));
            }
            s.to_string()
        }
        None => {
            let ep = epoch.to_string();
            let seq = step_seq.to_string();
            let digest = hash_parts(
                "cos_draft:v1",
                &[Some(scope_id), Some(run_id), Some(&ep), Some(&seq)],
            );
            format!("d-{}", &digest[..16])
        }
    };
    Ok(format!("{ID_PREFIX_DRAFT}{scope_id}:{tail}"))
}

/// Derives the deterministic `inbox:cos-<hex>` node ID linked to `draft_id`.
pub fn derive_draft_inbox_id(draft_id: &str) -> String {
    let digest = hash_parts("cos_draft_inbox:v1", &[Some(draft_id)]);
    format!("inbox:cos-{}", &digest[..24])
}

/// Derives the deterministic `cmd:cos-<hex>` `agent_command` ID linked to `draft_id`.
pub fn derive_draft_command_id(draft_id: &str) -> Result<String, CosError> {
    let digest = hash_parts("cos_draft_cmd:v1", &[Some(draft_id)]);
    format_agent_command_id(&format!("cos-{}", &digest[..24]))
        .map_err(|msg| CosError::at(CosErrorCode::InvalidField, "command_id", msg))
}

/// Derives the deterministic 52-byte `client_op_id` for a staged draft's
/// 2-phase `one_way` actuation.
pub fn derive_draft_client_op_id(scope_id: &str, draft_id: &str, payload_sha256: &str) -> String {
    let digest = hash_parts(
        "cos_draft_op:v1",
        &[Some(scope_id), Some(draft_id), Some(payload_sha256)],
    );
    format!("{CLIENT_OP_ID_PREFIX}{}", &digest[..CLIENT_OP_ID_HEX_LEN])
}

/// Derives a deterministic `cos_timers` primary key for `(run_id, epoch, step_seq, kind)`.
pub fn derive_timer_id(run_id: &str, epoch: u64, step_seq: u64, kind: TimerKind) -> String {
    let ep = epoch.to_string();
    let seq = step_seq.to_string();
    let digest = hash_parts(
        "cos_timer:v1",
        &[Some(run_id), Some(&ep), Some(&seq), Some(kind.as_str())],
    );
    format!("cos:timer:{}", &digest[..32])
}

/// Builds the canonical `agent_command.params` object for `cos.draft_execute`
/// so `params_sha256` binds `draft_id`, `loop_run_id`, `scope_id`,
/// `target_tool`, `payload`, and `payload_sha256` together.
pub fn build_draft_command_params(draft_id: &str, draft: &CosDraft) -> Value {
    json!({
        "draft_id": draft_id,
        "loop_run_id": draft.loop_run_id,
        "scope_id": draft.scope_id,
        "target_tool": draft.target_tool,
        "payload": Value::Object(draft.payload.clone()),
        "payload_sha256": draft.payload_sha256,
    })
}

/// Artifacts to persist atomically when a step yields [`LoopTransition::PauseForHuman`].
#[derive(Debug, Clone, PartialEq)]
pub struct StagedDraftPlan {
    pub draft_id: String,
    pub draft: CosDraft,
    pub inbox_id: String,
    pub command_id: String,
    pub cmd_params: Value,
    pub params_sha256: String,
    pub pending: PendingHuman,
}

/// Input context for pure [`evaluate_transition`] and [`evaluate_edge_step`].
pub struct TransitionContext<'a> {
    pub run_id: &'a str,
    pub provider_pkg: &'a str,
    pub loop_def: &'a LoopDef,
    pub graph: &'a ValidatedLoopGraph,
    pub policy: &'a CosScopePolicy,
    pub run: &'a CosLoopRun,
    pub ledger: &'a CosBudgetLedgerRow,
    pub runtime: &'a RunRuntimeState,
    /// Optional `(parent_remainder, child_budget)` produced by [`reserve_agent_child_budget`].
    pub child_split: Option<(ScopeBudget, ScopeBudget)>,
    pub now_ms: i64,
    pub max_consecutive_errors: u32,
}

/// Pure output of evaluating one step transition or edge advance.
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionDecision {
    pub next_status: LoopRunStatus,
    pub next_run: CosLoopRun,
    pub next_ledger: CosBudgetLedgerRow,
    pub next_runtime: RunRuntimeState,
    pub arm_timer: Option<CosTimerSpec>,
    pub staged_draft: Option<StagedDraftPlan>,
    pub actions: Vec<Action>,
    pub emit_transition_event: bool,
    pub quiet: bool,
    pub reason: String,
    pub rejection: Option<TransitionRejection>,
}

fn find_step<'a>(loop_def: &'a LoopDef, step_id: &str) -> Option<&'a LoopStep> {
    loop_def.steps.iter().find(|s| s.id() == step_id)
}

fn build_next_causation(
    runtime: &RunRuntimeState,
    run_id: &str,
    provider_pkg: &str,
    loop_id: &str,
) -> CausationMeta {
    let qualified = format!("{provider_pkg}.{loop_id}");
    let mut base = runtime
        .causation
        .clone()
        .unwrap_or_else(|| CausationMeta::from_root(0));
    base.origin_loop_run_id = Some(run_id.to_string());
    base.hop_count = base.hop_count.saturating_add(1).min(MAX_EVENT_HOPS_CAP);
    if !base.visited_loops.iter().any(|v| v == &qualified)
        && base.visited_loops.len() < MAX_EVENT_HOPS_CAP as usize
    {
        base.visited_loops.push(qualified);
    }
    base
}

fn make_timer_spec(
    ctx: &TransitionContext<'_>,
    epoch: u64,
    step_seq: u64,
    kind: TimerKind,
    due_at_ms: i64,
) -> CosTimerSpec {
    CosTimerSpec {
        timer_id: derive_timer_id(ctx.run_id, epoch, step_seq, kind),
        scope_id: ctx.run.scope_id.clone(),
        provider_pkg: ctx.provider_pkg.to_string(),
        run_id: ctx.run_id.to_string(),
        epoch,
        step_seq,
        kind,
        due_at_ms,
    }
}

fn make_schedule_action(spec: &CosTimerSpec) -> Action {
    Action::Schedule {
        timer_id: spec.timer_id.clone(),
        at_ms: spec.due_at_ms,
        topic: EVENT_TIMER_DUE.to_string(),
        payload: json!({
            "run_id": spec.run_id,
            "scope_id": spec.scope_id,
            "epoch": spec.epoch,
            "step_seq": spec.step_seq,
            "kind": spec.kind.as_str(),
        }),
    }
}

fn make_transition_emit_action(
    ctx: &TransitionContext<'_>,
    next_run: &CosLoopRun,
    next_status: LoopRunStatus,
    reason: &str,
) -> Action {
    let causation = build_next_causation(
        ctx.runtime,
        ctx.run_id,
        ctx.provider_pkg,
        &ctx.loop_def.id,
    );
    Action::Emit {
        topic: EVENT_LOOP_TRANSITION.to_string(),
        kind: EVENT_LOOP_TRANSITION.to_string(),
        payload: json!({
            "run_id": ctx.run_id,
            "scope_id": next_run.scope_id,
            "status": next_status.as_str(),
            "step": next_run.current_step,
            "epoch": next_run.epoch,
            "iteration": next_run.iteration,
            "step_seq": next_run.step_seq,
            "reason": reason,
            "causation": causation,
        }),
    }
}

fn trip_circuit_open(
    ctx: &TransitionContext<'_>,
    mut next_run: CosLoopRun,
    mut next_ledger: CosBudgetLedgerRow,
    mut next_runtime: RunRuntimeState,
    reason: String,
    rejection: Option<TransitionRejection>,
) -> TransitionDecision {
    let bounded = truncate_text(&reason, MAX_DESCRIPTION_BYTES);
    next_run.last_error = Some(bounded.clone());
    next_run.next_due_at_ms = None;
    next_run.pause_reason = None;
    next_run.updated_at_ms = ctx.now_ms;
    next_runtime.pending_wait = None;
    next_runtime.pre_pause_status = None;
    next_ledger.updated_at_ms = ctx.now_ms;
    let action =
        make_transition_emit_action(ctx, &next_run, LoopRunStatus::CircuitOpen, &bounded);
    TransitionDecision {
        next_status: LoopRunStatus::CircuitOpen,
        next_run,
        next_ledger,
        next_runtime,
        arm_timer: None,
        staged_draft: None,
        actions: vec![action],
        emit_transition_event: true,
        quiet: false,
        reason: bounded,
        rejection,
    }
}

fn check_and_apply_rejection(
    ctx: &TransitionContext<'_>,
    mut next_run: CosLoopRun,
    mut next_ledger: CosBudgetLedgerRow,
    mut next_runtime: RunRuntimeState,
    rejection: TransitionRejection,
) -> TransitionDecision {
    let max_err = ctx
        .policy
        .effective_max_consecutive_errors(ctx.max_consecutive_errors);
    next_run.consecutive_errors = next_run.consecutive_errors.saturating_add(1);
    if rejection.disposition.is_terminal() || next_run.consecutive_errors >= max_err {
        let reason = rejection.reason.clone();
        return trip_circuit_open(
            ctx,
            next_run,
            next_ledger,
            next_runtime,
            reason,
            Some(rejection),
        );
    }
    match next_run.budget.try_debit(0, 0, 0, 1) {
        Ok(debited) => {
            next_run.budget = debited;
            next_ledger.repairs_spent = next_ledger.repairs_spent.saturating_add(1);
            let cooldown = ctx
                .policy
                .effective_min_cooldown_ms(ctx.loop_def.min_cooldown_ms);
            let backoff = failure_backoff_ms(next_run.consecutive_errors, cooldown);
            let due_at_ms = add_delay_ms(ctx.now_ms, backoff);
            next_run.last_error = Some(truncate_text(&rejection.reason, MAX_DESCRIPTION_BYTES));
            next_run.next_due_at_ms = Some(due_at_ms);
            next_run.updated_at_ms = ctx.now_ms;
            next_runtime.pending_wait = None;
            next_ledger.updated_at_ms = ctx.now_ms;
            let timer = make_timer_spec(
                ctx,
                next_run.epoch,
                next_run.step_seq,
                TimerKind::GotoDelay,
                due_at_ms,
            );
            let actions = vec![make_schedule_action(&timer)];
            let reason = rejection.reason.clone();
            TransitionDecision {
                next_status: LoopRunStatus::Sleeping,
                next_run,
                next_ledger,
                next_runtime,
                arm_timer: Some(timer),
                staged_draft: None,
                actions,
                emit_transition_event: true,
                quiet: false,
                reason,
                rejection: Some(rejection),
            }
        }
        Err(msg) => {
            let reason = format!("{}; {msg}", rejection.reason);
            trip_circuit_open(
                ctx,
                next_run,
                next_ledger,
                next_runtime,
                reason,
                Some(rejection),
            )
        }
    }
}

/// Evaluates a single declared edge `from_step -> target_step` (forward or
/// guarded back-edge) without debiting a step from `ScopeBudget` (used directly
/// by `WaitForEvent` wake/timeout and `cos/control` draft resolution, and
/// internally by [`evaluate_transition`] after budget debit).
pub fn evaluate_edge_step(
    ctx: &TransitionContext<'_>,
    from_step: &str,
    target_step: &str,
    delay_ms: u64,
    fresh_external_trigger: bool,
    allow_actuate_draft: bool,
    quiet: bool,
) -> Result<TransitionDecision, TransitionRejection> {
    let Some(edge_class) = ctx.graph.classify_edge(from_step, target_step) else {
        return Err(TransitionRejection {
            disposition: RejectionDisposition::Repairable,
            reason: format!(
                "undeclared transition edge '{from_step}' -> '{target_step}' (not in allowed_next)"
            ),
        });
    };
    let Some(target) = find_step(ctx.loop_def, target_step) else {
        return Err(TransitionRejection {
            disposition: RejectionDisposition::Repairable,
            reason: format!("unknown target step '{target_step}'"),
        });
    };
    if target.is_actuate_draft() && !allow_actuate_draft {
        return Err(TransitionRejection {
            disposition: RejectionDisposition::TerminalDeny,
            reason: format!(
                "actuate_draft step '{target_step}' is reachable only via PauseForHuman and verified human approval"
            ),
        });
    }

    let mut next_run = ctx.run.clone();
    let mut next_ledger = ctx.ledger.clone();
    let mut next_runtime = ctx.runtime.clone();
    next_run.step_seq = next_run.step_seq.saturating_add(1);
    next_run.pause_reason = None;
    next_run.last_error = None;
    next_run.consecutive_errors = 0;
    next_run.updated_at_ms = ctx.now_ms;
    next_runtime.pending_wait = None;
    next_runtime.pre_pause_status = None;
    next_ledger.updated_at_ms = ctx.now_ms;
    if fresh_external_trigger {
        next_ledger.last_activity_ms = ctx.now_ms;
    }

    match edge_class {
        EdgeClass::Forward => {
            let next_steps = next_run.steps_in_iter.saturating_add(1);
            if next_steps > ctx.loop_def.max_steps_per_iter {
                return Ok(trip_circuit_open(
                    ctx,
                    next_run,
                    next_ledger,
                    next_runtime,
                    format!(
                        "max_steps_per_iter exceeded ({next_steps} > {})",
                        ctx.loop_def.max_steps_per_iter
                    ),
                    None,
                ));
            }
            next_run.steps_in_iter = next_steps;
            next_run.current_step = target_step.to_string();

            if let LoopStep::Wait(w) = target {
                if delay_ms == 0 {
                    return Ok(enter_wait_step(
                        ctx,
                        next_run,
                        next_ledger,
                        next_runtime,
                        w,
                        quiet,
                    ));
                }
            }

            if delay_ms > 0 {
                let due_at_ms = add_delay_ms(ctx.now_ms, delay_ms);
                next_run.next_due_at_ms = Some(due_at_ms);
                let timer = make_timer_spec(
                    ctx,
                    next_run.epoch,
                    next_run.step_seq,
                    TimerKind::GotoDelay,
                    due_at_ms,
                );
                let actions = vec![make_schedule_action(&timer)];
                Ok(TransitionDecision {
                    next_status: LoopRunStatus::Sleeping,
                    next_run,
                    next_ledger,
                    next_runtime,
                    arm_timer: Some(timer),
                    staged_draft: None,
                    actions,
                    emit_transition_event: !quiet,
                    quiet,
                    reason: format!("forward_goto:{target_step}"),
                    rejection: None,
                })
            } else {
                next_run.next_due_at_ms = None;
                let reason = format!("forward_goto:{target_step}");
                let actions = if quiet {
                    Vec::new()
                } else {
                    vec![make_transition_emit_action(
                        ctx,
                        &next_run,
                        LoopRunStatus::Ready,
                        &reason,
                    )]
                };
                Ok(TransitionDecision {
                    next_status: LoopRunStatus::Ready,
                    next_run,
                    next_ledger,
                    next_runtime,
                    arm_timer: None,
                    staged_draft: None,
                    actions,
                    emit_transition_event: !quiet,
                    quiet,
                    reason,
                    rejection: None,
                })
            }
        }
        EdgeClass::BackEdge => {
            let dominates = ctx
                .graph
                .dominators
                .get(from_step)
                .is_some_and(|doms| doms.contains(target_step));
            if from_step == target_step || !target.loop_header() || !dominates {
                return Err(TransitionRejection {
                    disposition: RejectionDisposition::TerminalDeny,
                    reason: format!(
                        "invalid back-edge '{from_step}' -> '{target_step}': target must be a strictly dominating loop_header"
                    ),
                });
            }
            let next_iter = next_run.iteration.saturating_add(1);
            if next_iter > ctx.loop_def.max_iterations {
                return Ok(trip_circuit_open(
                    ctx,
                    next_run,
                    next_ledger,
                    next_runtime,
                    format!(
                        "max_iterations exceeded ({next_iter} > {})",
                        ctx.loop_def.max_iterations
                    ),
                    None,
                ));
            }
            let next_burst = if fresh_external_trigger {
                1
            } else {
                next_ledger.burst_iterations.saturating_add(1)
            };
            if let Some(cap) = ctx.loop_def.max_iterations_per_burst {
                if next_burst > cap {
                    return Ok(trip_circuit_open(
                        ctx,
                        next_run,
                        next_ledger,
                        next_runtime,
                        format!("max_iterations_per_burst exceeded ({next_burst} > {cap})"),
                        None,
                    ));
                }
            }
            let (win_start, next_win_count) = if ctx
                .now_ms
                .saturating_sub(next_ledger.window_24h_start_ms)
                >= ROLLING_24H_WINDOW_MS
            {
                (ctx.now_ms, 1)
            } else {
                (
                    next_ledger.window_24h_start_ms,
                    next_ledger.window_24h_iterations.saturating_add(1),
                )
            };
            if let Some(cap) = ctx
                .policy
                .effective_max_iterations_per_24h(ctx.loop_def.max_iterations_per_24h)
            {
                if next_win_count > cap {
                    return Ok(trip_circuit_open(
                        ctx,
                        next_run,
                        next_ledger,
                        next_runtime,
                        format!("max_iterations_per_24h exceeded ({next_win_count} > {cap})"),
                        None,
                    ));
                }
            }

            let mut cooldown = ctx
                .policy
                .effective_min_cooldown_ms(ctx.loop_def.min_cooldown_ms);
            if ctx.loop_def.cardinality == LoopCardinality::SingletonPerScope
                && next_run.quiet_streak >= ctx.loop_def.quiet_streak_pause_after
            {
                cooldown = cooldown.max(QUIET_STREAK_BACKOFF_MS);
            }
            let clamped_delay = delay_ms.max(cooldown).min(MAX_DURATION_MS);
            let due_at_ms = add_delay_ms(ctx.now_ms, clamped_delay);

            next_run.iteration = next_iter;
            next_run.steps_in_iter = 0;
            next_run.current_step = target_step.to_string();
            next_run.next_due_at_ms = Some(due_at_ms);
            next_ledger.burst_iterations = next_burst;
            next_ledger.window_24h_start_ms = win_start;
            next_ledger.window_24h_iterations = next_win_count;

            let timer = make_timer_spec(
                ctx,
                next_run.epoch,
                next_run.step_seq,
                TimerKind::GotoDelay,
                due_at_ms,
            );
            let actions = vec![make_schedule_action(&timer)];
            Ok(TransitionDecision {
                next_status: LoopRunStatus::Sleeping,
                next_run,
                next_ledger,
                next_runtime,
                arm_timer: Some(timer),
                staged_draft: None,
                actions,
                emit_transition_event: !quiet,
                quiet,
                reason: format!("back_edge:{target_step}"),
                rejection: None,
            })
        }
    }
}

fn enter_wait_step(
    ctx: &TransitionContext<'_>,
    mut next_run: CosLoopRun,
    next_ledger: CosBudgetLedgerRow,
    mut next_runtime: RunRuntimeState,
    wait: &WaitStep,
    quiet: bool,
) -> TransitionDecision {
    let due_at_ms = add_delay_ms(ctx.now_ms, wait.timeout_ms);
    let timer = make_timer_spec(
        ctx,
        next_run.epoch,
        next_run.step_seq,
        TimerKind::WaitTimeout,
        due_at_ms,
    );
    next_run.current_step = wait.id.clone();
    next_run.next_due_at_ms = Some(due_at_ms);
    next_runtime.pending_wait = Some(PendingWait {
        matcher: EventMatcher {
            trigger_id: wait.matcher_trigger.clone(),
            event_kinds: Vec::new(),
            subject_key: next_run.subject_key.clone(),
        },
        on_event: wait.on_event.clone(),
        on_timeout: wait.on_timeout.clone(),
        timer_id: timer.timer_id.clone(),
        due_at_ms,
    });
    let actions = vec![make_schedule_action(&timer)];
    TransitionDecision {
        next_status: LoopRunStatus::WaitingEvent,
        next_run,
        next_ledger,
        next_runtime,
        arm_timer: Some(timer),
        staged_draft: None,
        actions,
        emit_transition_event: !quiet,
        quiet,
        reason: format!("wait_for_event:{}", wait.matcher_trigger),
        rejection: None,
    }
}

fn resolve_wait_anchor<'a>(
    ctx: &TransitionContext<'a>,
    current: &'a LoopStep,
    matcher: &EventMatcher,
    on_event: &str,
    on_timeout: &str,
) -> Result<(&'a str, bool), TransitionRejection> {
    let direct_ok = current.allowed_next().iter().any(|s| s == on_event)
        && current.allowed_next().iter().any(|s| s == on_timeout);
    let (anchor, stepped_into_wait) = if direct_ok {
        (current.id(), false)
    } else {
        // Also allow a step to yield `WaitForEvent` directly into a single
        // declared `Wait` successor whose matcher_trigger and allowed_next match.
        let mut matches = current.allowed_next().iter().filter_map(|next_id| {
            match find_step(ctx.loop_def, next_id) {
                Some(LoopStep::Wait(w))
                    if w.matcher_trigger == matcher.trigger_id
                        && w.allowed_next.iter().any(|s| s == on_event)
                        && w.allowed_next.iter().any(|s| s == on_timeout) =>
                {
                    Some(w.id.as_str())
                }
                _ => None,
            }
        });
        match (matches.next(), matches.next()) {
            (Some(wid), None) => (wid, true),
            _ => {
                return Err(TransitionRejection {
                    disposition: RejectionDisposition::Repairable,
                    reason: format!(
                        "WaitForEvent targets ('{on_event}', '{on_timeout}') are not declared in allowed_next of '{}' or a matching wait successor",
                        current.id()
                    ),
                });
            }
        }
    };
    for target_id in [on_event, on_timeout] {
        if find_step(ctx.loop_def, target_id).is_some_and(LoopStep::is_actuate_draft) {
            return Err(TransitionRejection {
                disposition: RejectionDisposition::TerminalDeny,
                reason: format!(
                    "WaitForEvent cannot route directly to actuate_draft step '{target_id}'"
                ),
            });
        }
    }
    Ok((anchor, stepped_into_wait))
}

fn validate_pause_targets(
    loop_def: &LoopDef,
    current: &LoopStep,
    preview: &HumanPreviewSpec,
    on_approve: &str,
    on_reject: &str,
    on_edit: Option<&str>,
) -> Result<StagePolicy, TransitionRejection> {
    let step_policy = match current {
        LoopStep::Agent(a) => {
            if let Some(ref expected) = a.stage_target_tool {
                if expected != &preview.target_tool {
                    return Err(TransitionRejection {
                        disposition: RejectionDisposition::TerminalDeny,
                        reason: format!(
                            "draft target_tool '{}' does not match step '{}' stage_target_tool '{expected}'",
                            preview.target_tool, a.id
                        ),
                    });
                }
            }
            a.stage_policy
        }
        LoopStep::Probe(_) => StagePolicy::AlwaysReview,
        LoopStep::Wait(_) | LoopStep::ActuateDraft(_) => {
            return Err(TransitionRejection {
                disposition: RejectionDisposition::TerminalDeny,
                reason: format!("step '{}' cannot emit PauseForHuman", current.id()),
            });
        }
    };
    for (label, target) in [("on_approve", on_approve), ("on_reject", on_reject)] {
        if !current.allowed_next().iter().any(|s| s == target) {
            return Err(TransitionRejection {
                disposition: RejectionDisposition::Repairable,
                reason: format!(
                    "PauseForHuman {label} target '{target}' is not in allowed_next of '{}'",
                    current.id()
                ),
            });
        }
    }
    if let Some(edit_target) = on_edit {
        if !current.allowed_next().iter().any(|s| s == edit_target) {
            return Err(TransitionRejection {
                disposition: RejectionDisposition::Repairable,
                reason: format!(
                    "PauseForHuman on_edit target '{edit_target}' is not in allowed_next of '{}'",
                    current.id()
                ),
            });
        }
        if find_step(loop_def, edit_target).is_some_and(LoopStep::is_actuate_draft) {
            return Err(TransitionRejection {
                disposition: RejectionDisposition::TerminalDeny,
                reason: format!("PauseForHuman on_edit cannot target actuate_draft '{edit_target}'"),
            });
        }
    }
    if find_step(loop_def, on_reject).is_some_and(LoopStep::is_actuate_draft) {
        return Err(TransitionRejection {
            disposition: RejectionDisposition::TerminalDeny,
            reason: format!("PauseForHuman on_reject cannot target actuate_draft '{on_reject}'"),
        });
    }
    if let Some(LoopStep::ActuateDraft(act)) = find_step(loop_def, on_approve) {
        if act.target_tool != preview.target_tool {
            return Err(TransitionRejection {
                disposition: RejectionDisposition::TerminalDeny,
                reason: format!(
                    "draft target_tool '{}' does not match actuate_draft '{}' target_tool '{}'",
                    preview.target_tool, act.id, act.target_tool
                ),
            });
        }
    }
    // Deny/caution-wins: AlwaysReview can never be weakened by the step output.
    let effective_policy = match (step_policy, preview.stage_policy) {
        (StagePolicy::AutoSchemaBounded, Some(StagePolicy::AutoSchemaBounded)) => {
            StagePolicy::AutoSchemaBounded
        }
        _ => StagePolicy::AlwaysReview,
    };
    Ok(effective_policy)
}

/// Evaluates one completed step's [`StepOutput`], enforcing `deadline_ms`,
/// linear [`ScopeBudget`] debit/settlement, monotonic `hwm_trust_class`,
/// declared reducible-graph edges, `min_cooldown_ms`, and `circuit_open`.
pub fn evaluate_transition(
    ctx: &TransitionContext<'_>,
    output: &StepOutput,
) -> Result<TransitionDecision, CosError> {
    let Some(current) = find_step(ctx.loop_def, &ctx.run.current_step) else {
        return Err(CosError::at(
            CosErrorCode::DanglingRef,
            "loop_run.current_step",
            format!(
                "current_step '{}' not found in loop '{}'",
                ctx.run.current_step, ctx.loop_def.id
            ),
        ));
    };

    let mut base_run = ctx.run.clone();
    let mut base_ledger = ctx.ledger.clone();
    let base_runtime = ctx.runtime.clone();

    if let Some(tc) = output.usage.observed_trust_class {
        base_run.hwm_trust_class = base_run.hwm_trust_class.join(tc);
    }

    if ctx.now_ms > base_run.budget.deadline_ms {
        base_run.step_seq = base_run.step_seq.saturating_add(1);
        return Ok(trip_circuit_open(
            ctx,
            base_run,
            base_ledger,
            base_runtime,
            format!(
                "budget_exhausted: deadline_ms {} exceeded at {}",
                ctx.run.budget.deadline_ms, ctx.now_ms
            ),
            None,
        ));
    }

    let (debited_budget, agents_delta) = match ctx.child_split {
        Some((ref parent_rem, ref child)) => {
            match settle_agent_child_budget(parent_rem, child, &output.usage) {
                Ok(b) => (b, 1i64),
                Err(err) => {
                    base_run.step_seq = base_run.step_seq.saturating_add(1);
                    return Ok(trip_circuit_open(
                        ctx,
                        base_run,
                        base_ledger,
                        base_runtime,
                        format!("budget_exhausted: {}", err.message),
                        None,
                    ));
                }
            }
        }
        None => match base_run.budget.try_debit(
            output.usage.tokens,
            output.usage.cost_micros,
            1,
            output.usage.repairs,
        ) {
            Ok(b) => (b, 0i64),
            Err(msg) => {
                base_run.step_seq = base_run.step_seq.saturating_add(1);
                return Ok(trip_circuit_open(
                    ctx,
                    base_run,
                    base_ledger,
                    base_runtime,
                    format!("budget_exhausted: {msg}"),
                    None,
                ));
            }
        },
    };

    base_run.budget = debited_budget;
    base_ledger.tokens_spent = base_ledger
        .tokens_spent
        .saturating_add(output.usage.tokens);
    base_ledger.cost_micros_spent = base_ledger
        .cost_micros_spent
        .saturating_add(output.usage.cost_micros);
    base_ledger.steps_spent = base_ledger.steps_spent.saturating_add(1);
    base_ledger.agents_spent = base_ledger.agents_spent.saturating_add(agents_delta);
    base_ledger.repairs_spent = base_ledger
        .repairs_spent
        .saturating_add(output.usage.repairs);
    base_ledger.updated_at_ms = ctx.now_ms;

    let quiet = output.usage.quiet && matches!(current, LoopStep::Probe(_));
    if quiet {
        base_run.quiet_streak = base_run.quiet_streak.saturating_add(1);
    } else {
        base_run.quiet_streak = 0;
        base_ledger.last_activity_ms = ctx.now_ms;
    }

    let debited_ctx = TransitionContext {
        run_id: ctx.run_id,
        provider_pkg: ctx.provider_pkg,
        loop_def: ctx.loop_def,
        graph: ctx.graph,
        policy: ctx.policy,
        run: &base_run,
        ledger: &base_ledger,
        runtime: &base_runtime,
        child_split: None,
        now_ms: ctx.now_ms,
        max_consecutive_errors: ctx.max_consecutive_errors,
    };

    match &output.transition {
        LoopTransition::Goto {
            step,
            delay_ms,
            reason,
        } => match evaluate_edge_step(
            &debited_ctx,
            current.id(),
            step,
            *delay_ms,
            false,
            false,
            quiet,
        ) {
            Ok(mut decision) => {
                if !reason.trim().is_empty() && decision.next_status != LoopRunStatus::CircuitOpen {
                    decision.reason = truncate_text(reason.trim(), MAX_TEXT_BYTES);
                }
                Ok(decision)
            }
            Err(rejection) => {
                base_run.step_seq = base_run.step_seq.saturating_add(1);
                Ok(check_and_apply_rejection(
                    ctx,
                    base_run,
                    base_ledger,
                    base_runtime,
                    rejection,
                ))
            }
        },
        LoopTransition::WaitForEvent {
            matcher,
            timeout_ms,
            on_event,
            on_timeout,
        } => {
            if let Err(err) = matcher.validate() {
                base_run.step_seq = base_run.step_seq.saturating_add(1);
                return Ok(check_and_apply_rejection(
                    ctx,
                    base_run,
                    base_ledger,
                    base_runtime,
                    TransitionRejection {
                        disposition: RejectionDisposition::Repairable,
                        reason: err.message,
                    },
                ));
            }
            if !(1..=MAX_DURATION_MS).contains(timeout_ms) {
                base_run.step_seq = base_run.step_seq.saturating_add(1);
                return Ok(check_and_apply_rejection(
                    ctx,
                    base_run,
                    base_ledger,
                    base_runtime,
                    TransitionRejection {
                        disposition: RejectionDisposition::Repairable,
                        reason: format!(
                            "WaitForEvent timeout_ms must be in 1..={MAX_DURATION_MS} (got {timeout_ms})"
                        ),
                    },
                ));
            }
            let (anchor, stepped_into_wait) =
                match resolve_wait_anchor(&debited_ctx, current, matcher, on_event, on_timeout) {
                    Ok((anchor, stepped)) => (anchor.to_string(), stepped),
                    Err(rejection) => {
                        base_run.step_seq = base_run.step_seq.saturating_add(1);
                        return Ok(check_and_apply_rejection(
                            ctx,
                            base_run,
                            base_ledger,
                            base_runtime,
                            rejection,
                        ));
                    }
                };
            let mut next_run = base_run;
            let mut next_runtime = base_runtime;
            next_run.step_seq = next_run.step_seq.saturating_add(1);
            if stepped_into_wait {
                let next_steps = next_run.steps_in_iter.saturating_add(1);
                if next_steps > ctx.loop_def.max_steps_per_iter {
                    return Ok(trip_circuit_open(
                        ctx,
                        next_run,
                        base_ledger,
                        next_runtime,
                        format!(
                            "max_steps_per_iter exceeded ({next_steps} > {})",
                            ctx.loop_def.max_steps_per_iter
                        ),
                        None,
                    ));
                }
                next_run.steps_in_iter = next_steps;
                next_run.current_step = anchor;
            }
            let due_at_ms = add_delay_ms(ctx.now_ms, *timeout_ms);
            let timer = make_timer_spec(
                ctx,
                next_run.epoch,
                next_run.step_seq,
                TimerKind::WaitTimeout,
                due_at_ms,
            );
            next_run.next_due_at_ms = Some(due_at_ms);
            next_run.consecutive_errors = 0;
            next_run.last_error = None;
            next_run.pause_reason = None;
            next_run.updated_at_ms = ctx.now_ms;
            next_runtime.pre_pause_status = None;
            next_runtime.pending_wait = Some(PendingWait {
                matcher: matcher.clone(),
                on_event: on_event.clone(),
                on_timeout: on_timeout.clone(),
                timer_id: timer.timer_id.clone(),
                due_at_ms,
            });
            let actions = vec![make_schedule_action(&timer)];
            Ok(TransitionDecision {
                next_status: LoopRunStatus::WaitingEvent,
                next_run,
                next_ledger: base_ledger,
                next_runtime,
                arm_timer: Some(timer),
                staged_draft: None,
                actions,
                emit_transition_event: !quiet,
                quiet,
                reason: format!("wait_for_event:{}", matcher.trigger_id),
                rejection: None,
            })
        }
        LoopTransition::PauseForHuman {
            preview,
            on_approve,
            on_reject,
            on_edit,
            expires_ms,
        } => {
            if let Err(err) = preview.validate() {
                base_run.step_seq = base_run.step_seq.saturating_add(1);
                let disp = if err.code == CosErrorCode::PolicyViolation {
                    RejectionDisposition::TerminalDeny
                } else {
                    RejectionDisposition::Repairable
                };
                return Ok(check_and_apply_rejection(
                    ctx,
                    base_run,
                    base_ledger,
                    base_runtime,
                    TransitionRejection {
                        disposition: disp,
                        reason: err.message,
                    },
                ));
            }
            if let Some(exp) = expires_ms {
                if !(1..=MAX_DURATION_MS).contains(exp) {
                    base_run.step_seq = base_run.step_seq.saturating_add(1);
                    return Ok(check_and_apply_rejection(
                        ctx,
                        base_run,
                        base_ledger,
                        base_runtime,
                        TransitionRejection {
                            disposition: RejectionDisposition::Repairable,
                            reason: format!(
                                "PauseForHuman expires_ms must be in 1..={MAX_DURATION_MS} (got {exp})"
                            ),
                        },
                    ));
                }
            }
            let stage_policy = match validate_pause_targets(
                ctx.loop_def,
                current,
                preview,
                on_approve,
                on_reject,
                on_edit.as_deref(),
            ) {
                Ok(p) => p,
                Err(rejection) => {
                    base_run.step_seq = base_run.step_seq.saturating_add(1);
                    return Ok(check_and_apply_rejection(
                        ctx,
                        base_run,
                        base_ledger,
                        base_runtime,
                        rejection,
                    ));
                }
            };
            let mut next_run = base_run;
            let mut next_runtime = base_runtime;
            if let Some(tc) = preview.trust_class {
                next_run.hwm_trust_class = next_run.hwm_trust_class.join(tc);
            }
            next_run.step_seq = next_run.step_seq.saturating_add(1);
            let draft_id = derive_draft_id(
                &next_run.scope_id,
                ctx.run_id,
                next_run.epoch,
                next_run.step_seq,
                preview.draft_suffix.as_deref(),
            )?;
            let inbox_id = derive_draft_inbox_id(&draft_id);
            let command_id = derive_draft_command_id(&draft_id)?;
            let payload_sha256 = sha256_hex_json(&Value::Object(preview.payload.clone()));
            let client_op_id =
                derive_draft_client_op_id(&next_run.scope_id, &draft_id, &payload_sha256);
            let expires_at_ms = expires_ms.map(|ms| add_delay_ms(ctx.now_ms, ms));
            let draft = CosDraft {
                approval_decision: None,
                approved_by: None,
                approved_digest: None,
                approver_principal: preview.approver_principal.clone(),
                client_op_id: Some(client_op_id),
                created_at_ms: ctx.now_ms,
                execution_door: DoorClass::OneWay,
                expires_at_ms,
                hwm_trust_class: next_run.hwm_trust_class,
                loop_run_id: ctx.run_id.to_string(),
                payload: preview.payload.clone(),
                payload_sha256: payload_sha256.clone(),
                preview_summary: preview.preview_summary.trim().to_string(),
                scope_id: next_run.scope_id.clone(),
                snoozed_until_ms: None,
                stage_policy,
                target_tool: preview.target_tool.clone(),
            };
            let cmd_params = build_draft_command_params(&draft_id, &draft);
            let params_sha256 = sha256_hex_json(&cmd_params);
            let pending = PendingHuman {
                draft_id: draft_id.clone(),
                inbox_id: inbox_id.clone(),
                command_id: command_id.clone(),
                payload_sha256: payload_sha256.clone(),
                params_sha256: params_sha256.clone(),
                on_approve: on_approve.clone(),
                on_reject: on_reject.clone(),
                on_edit: on_edit.clone(),
                expires_at_ms,
            };
            next_run.pending_draft_id = Some(draft_id.clone());
            next_run.next_due_at_ms = expires_at_ms;
            next_run.consecutive_errors = 0;
            next_run.last_error = None;
            next_run.pause_reason = None;
            next_run.updated_at_ms = ctx.now_ms;
            next_runtime.pending_wait = None;
            next_runtime.pre_pause_status = None;
            next_runtime.pending_human = Some(pending.clone());
            let actions = vec![Action::Emit {
                topic: EVENT_DRAFT_STAGED.to_string(),
                kind: EVENT_DRAFT_STAGED.to_string(),
                payload: json!({
                    "draft_id": draft_id,
                    "inbox_id": inbox_id,
                    "command_id": command_id,
                    "run_id": ctx.run_id,
                    "scope_id": next_run.scope_id,
                    "target_tool": draft.target_tool,
                    "payload_sha256": payload_sha256,
                    "approver_principal": draft.approver_principal,
                    "hwm_trust_class": draft.hwm_trust_class,
                }),
            }];
            Ok(TransitionDecision {
                next_status: LoopRunStatus::PausedHuman,
                next_run,
                next_ledger: base_ledger,
                next_runtime,
                arm_timer: None,
                staged_draft: Some(StagedDraftPlan {
                    draft_id,
                    draft,
                    inbox_id,
                    command_id,
                    cmd_params,
                    params_sha256,
                    pending,
                }),
                actions,
                emit_transition_event: false,
                quiet: false,
                reason: "pause_for_human".to_string(),
                rejection: None,
            })
        }
        LoopTransition::Done { outcome, summary } => {
            if !current.allow_done() {
                base_run.step_seq = base_run.step_seq.saturating_add(1);
                return Ok(check_and_apply_rejection(
                    ctx,
                    base_run,
                    base_ledger,
                    base_runtime,
                    TransitionRejection {
                        disposition: RejectionDisposition::Repairable,
                        reason: format!(
                            "step '{}' does not permit Done (allow_done = false)",
                            current.id()
                        ),
                    },
                ));
            }
            let mut next_run = base_run;
            let mut next_runtime = base_runtime;
            next_run.step_seq = next_run.step_seq.saturating_add(1);
            next_run.outcome = Some(*outcome);
            next_run.summary = (!summary.trim().is_empty())
                .then(|| truncate_text(summary.trim(), MAX_DESCRIPTION_BYTES));
            next_run.next_due_at_ms = None;
            next_run.pending_draft_id = None;
            next_run.pause_reason = None;
            next_run.last_error = None;
            next_run.consecutive_errors = 0;
            next_run.updated_at_ms = ctx.now_ms;
            next_runtime.pending_wait = None;
            next_runtime.pending_human = None;
            next_runtime.pre_pause_status = None;
            let reason = format!("done:{}", outcome.as_str());
            let actions = if quiet {
                Vec::new()
            } else {
                vec![make_transition_emit_action(
                    ctx,
                    &next_run,
                    LoopRunStatus::Done,
                    &reason,
                )]
            };
            Ok(TransitionDecision {
                next_status: LoopRunStatus::Done,
                next_run,
                next_ledger: base_ledger,
                next_runtime,
                arm_timer: None,
                staged_draft: None,
                actions,
                emit_transition_event: !quiet,
                quiet,
                reason,
                rejection: None,
            })
        }
    }
}
