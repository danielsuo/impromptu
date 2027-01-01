//! Wire-compatible `Callable = Program | Agent`, [`CallContext`], [`WhenVerdict`],
//! [`RunBudgetLedger`], and [`CallableDispatcher`] seam (`specs/automations.md` §§2, 3.3, 6).
//!
//! Kept local to `impromptu_automations` to preserve `oss_l2_sibling_dep_edges = 0` without editing
//! `impromptu_core`; all JSON shapes match `packages/codemode/src/callable.rs` verbatim.

use impromptu_core::agent::ReasoningEffort;
use impromptu_core::plugin::{
    PluginPeerSlot, ToolCallParams, ToolCallResult, METHOD_TOOLS_CALL,
};
use impromptu_core::protocol::ScopeBudget;
use impromptu_core::rpc::{
    validate_json_schema, validate_schema_definition, RpcError, RpcErrorCode,
};
use impromptu_core::tool::ContextToolExt;
use impromptu_core::{lock_or_recover, Context, RefFut};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Host-owned `Context::trusted()` key carrying a serialized [`TrustedCallEnvelope`].
pub const TRUSTED_CALL_CONTEXT_KEY: &str = "call_context";
/// Host tool name invoked by [`PeerCallableDispatcher`] for `Callable::Agent`.
pub const TOOL_AGENT_INVOKE: &str = "agent.invoke";
/// Host tool name invoked by [`PeerCallableDispatcher`] for `Callable::Program`.
pub const TOOL_CALLABLE_RUN_PROGRAM: &str = "callable.run_program";

/// Default root nesting depth (`OD-AC-05`).
pub const DEFAULT_CALL_DEPTH: u32 = 2;
/// Hard ceiling on [`CallContext::remaining_depth`] and `Guardrails.max_depth`.
pub const MAX_CALL_DEPTH: u32 = 16;
/// Default wall-clock timeout per callable hop in seconds.
pub const DEFAULT_CALL_TIMEOUT_S: u64 = 60;
/// Minimum wall-clock timeout in seconds.
pub const MIN_CALL_TIMEOUT_S: u64 = 1;
/// Maximum wall-clock timeout in seconds.
pub const MAX_CALL_TIMEOUT_S: u64 = 3_600;
/// Maximum identifier length in bytes.
pub const MAX_CALL_ID_LEN: usize = 128;
/// Maximum tool name length in bytes.
pub const MAX_TOOL_NAME_LEN: usize = 128;
/// Maximum serialized `output_schema` size in bytes.
pub const MAX_OUTPUT_SCHEMA_BYTES: usize = 12_288;
/// Maximum `output_schema` nesting depth.
pub const MAX_OUTPUT_SCHEMA_DEPTH: usize = 16;
/// Maximum `WhenVerdict.next_check_after_s` (30 days).
pub const MAX_NEXT_CHECK_AFTER_S: u64 = 30 * 24 * 60 * 60;
/// Minimum `ProgramSpec.max_calls`.
pub const MIN_MAX_CALLS: u32 = 1;
/// Maximum `ProgramSpec.max_calls`.
pub const MAX_MAX_CALLS: u32 = 100;
/// Default maximum idle `(trace_id, run_id)` entries retained by [`RunBudgetLedger`].
pub const DEFAULT_MAX_LEDGER_RUNS: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallableKind {
    Program,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
    Skipped,
}

impl CallStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallErrorCode {
    InvalidArguments,
    DepthLimitExceeded,
    CapabilityEscalation,
    BudgetExceeded,
    InvalidSchema,
    SchemaValidationFailed,
    Forbidden,
    Timeout,
    Cancelled,
    InvokerUnavailable,
    ExecutionFailed,
}

impl CallErrorCode {
    pub const fn to_status(self) -> CallStatus {
        match self {
            Self::Timeout => CallStatus::TimedOut,
            Self::Cancelled => CallStatus::Cancelled,
            _ => CallStatus::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallError {
    pub code: CallErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_tools: Vec<String>,
}

impl CallError {
    pub fn new(code: CallErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            denied_tools: Vec::new(),
        }
    }

    pub fn capability_escalation(mut denied_tools: Vec<String>) -> Self {
        denied_tools.sort();
        denied_tools.dedup();
        let message = format!(
            "allowed_tools escalation denied: requested tools outside parent scope: {}",
            denied_tools.join(", ")
        );
        Self {
            code: CallErrorCode::CapabilityEscalation,
            message,
            denied_tools,
        }
    }

    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self)
            .unwrap_or_else(|_| format!("{:?}: {}", self.code, self.message))
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_json_string())
    }
}

impl std::error::Error for CallError {}

/// Deterministic sandboxed JavaScript program specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProgramSpec {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub allowed_tools: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ScopeBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_calls: Option<u32>,
}

impl ProgramSpec {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            input: None,
            output_schema: None,
            allowed_tools: BTreeSet::new(),
            timeout_s: None,
            budget: None,
            max_calls: None,
        }
    }

    pub fn validate(&self) -> Result<(), CallError> {
        if self.code.trim().is_empty() {
            return Err(CallError::new(
                CallErrorCode::InvalidArguments,
                "ProgramSpec.code must be non-empty",
            ));
        }
        if let Some(mc) = self.max_calls {
            if !(MIN_MAX_CALLS..=MAX_MAX_CALLS).contains(&mc) {
                return Err(CallError::new(
                    CallErrorCode::InvalidArguments,
                    format!("max_calls ({mc}) must be within {MIN_MAX_CALLS}..={MAX_MAX_CALLS}"),
                ));
            }
        }
        validate_common_spec(
            self.output_schema.as_ref(),
            &self.allowed_tools,
            self.timeout_s,
            self.budget.as_ref(),
        )
    }
}

/// Bounded agent invocation specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentInvokeSpec {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub allowed_tools: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ScopeBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
}

impl AgentInvokeSpec {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            input: None,
            output_schema: None,
            allowed_tools: BTreeSet::new(),
            timeout_s: None,
            budget: None,
            model: None,
            effort: None,
        }
    }

    pub fn validate(&self) -> Result<(), CallError> {
        if self.prompt.trim().is_empty() {
            return Err(CallError::new(
                CallErrorCode::InvalidArguments,
                "AgentInvokeSpec.prompt must be non-empty",
            ));
        }
        if let Some(ref model) = self.model {
            if model.trim().is_empty() {
                return Err(CallError::new(
                    CallErrorCode::InvalidArguments,
                    "AgentInvokeSpec.model must be non-empty when provided",
                ));
            }
        }
        validate_common_spec(
            self.output_schema.as_ref(),
            &self.allowed_tools,
            self.timeout_s,
            self.budget.as_ref(),
        )
    }
}

/// Symmetric, arbitrarily nestable execution primitive (`Program | Agent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[schemars(transform = super::normalize_tagged_enum_schema)]
pub enum Callable {
    Program(ProgramSpec),
    Agent(AgentInvokeSpec),
}

impl Callable {
    pub const fn kind(&self) -> CallableKind {
        match self {
            Self::Program(_) => CallableKind::Program,
            Self::Agent(_) => CallableKind::Agent,
        }
    }

    pub fn allowed_tools(&self) -> &BTreeSet<String> {
        match self {
            Self::Program(p) => &p.allowed_tools,
            Self::Agent(a) => &a.allowed_tools,
        }
    }

    pub const fn timeout_s(&self) -> Option<u64> {
        match self {
            Self::Program(p) => p.timeout_s,
            Self::Agent(a) => a.timeout_s,
        }
    }

    pub const fn budget(&self) -> Option<&ScopeBudget> {
        match self {
            Self::Program(p) => p.budget.as_ref(),
            Self::Agent(a) => a.budget.as_ref(),
        }
    }

    pub fn output_schema(&self) -> Option<&Value> {
        match self {
            Self::Program(p) => p.output_schema.as_ref(),
            Self::Agent(a) => a.output_schema.as_ref(),
        }
    }

    pub fn input(&self) -> Option<&Value> {
        match self {
            Self::Program(p) => p.input.as_ref(),
            Self::Agent(a) => a.input.as_ref(),
        }
    }

    pub fn set_input(&mut self, input: Value) {
        match self {
            Self::Program(p) => p.input = Some(input),
            Self::Agent(a) => a.input = Some(input),
        }
    }

    pub fn validate(&self) -> Result<(), CallError> {
        match self {
            Self::Program(p) => p.validate(),
            Self::Agent(a) => a.validate(),
        }
    }
}

/// Host-authoritative execution envelope propagated and tightened across every nested hop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallContext {
    pub remaining_depth: u32,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_automation_id: Option<String>,
    #[serde(default)]
    pub allowed_tools: BTreeSet<String>,
    pub timeout_s: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ScopeBudget>,
}

impl CallContext {
    pub fn root(trace_id: impl Into<String>) -> Self {
        Self {
            remaining_depth: DEFAULT_CALL_DEPTH,
            trace_id: trace_id.into(),
            parent_run_id: None,
            origin_automation_id: None,
            allowed_tools: BTreeSet::new(),
            timeout_s: DEFAULT_CALL_TIMEOUT_S,
            budget: None,
        }
    }

    pub fn validate(&self) -> Result<(), CallError> {
        if self.remaining_depth > MAX_CALL_DEPTH {
            return Err(CallError::new(
                CallErrorCode::InvalidArguments,
                format!(
                    "remaining_depth ({}) exceeds MAX_CALL_DEPTH ({MAX_CALL_DEPTH})",
                    self.remaining_depth
                ),
            ));
        }
        validate_call_id("trace_id", &self.trace_id)?;
        if let Some(ref p) = self.parent_run_id {
            validate_call_id("parent_run_id", p)?;
        }
        if let Some(ref o) = self.origin_automation_id {
            validate_call_id("origin_automation_id", o)?;
        }
        validate_tool_set(&self.allowed_tools)?;
        validate_timeout_s(self.timeout_s)?;
        if let Some(ref b) = self.budget {
            b.validate()
                .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e))?;
        }
        Ok(())
    }

    pub fn intersect_tools(&self, ceiling: &BTreeSet<String>) -> Self {
        let mut next = self.clone();
        next.allowed_tools = self.allowed_tools.intersection(ceiling).cloned().collect();
        next
    }

    /// Tightens `self` for executing a root `when` or `do` phase without decrementing depth.
    pub fn narrow_for_root(&self, callable: &Callable) -> Result<Self, CallError> {
        self.validate()?;
        callable.validate()?;
        let allowed_tools = narrow_allowed_tools(&self.allowed_tools, callable.allowed_tools())?;
        let timeout_s = clamp_timeout_s(self.timeout_s, callable.timeout_s())?;
        let budget = match (self.budget.as_ref(), callable.budget()) {
            (None, None) => None,
            (None, Some(req)) => {
                if req.max_depth > i64::from(self.remaining_depth) {
                    return Err(CallError::new(
                        CallErrorCode::BudgetExceeded,
                        "callable budget.max_depth exceeds remaining_depth",
                    ));
                }
                Some(*req)
            }
            (Some(parent), None) => Some(*parent),
            (Some(parent), Some(req)) => {
                let max_d = parent.max_depth.min(i64::from(self.remaining_depth));
                let _ = subtract_budget_slice(parent, req, max_d)?;
                Some(*req)
            }
        };
        Ok(Self {
            remaining_depth: self.remaining_depth,
            trace_id: self.trace_id.clone(),
            parent_run_id: self.parent_run_id.clone(),
            origin_automation_id: self.origin_automation_id.clone(),
            allowed_tools,
            timeout_s,
            budget,
        })
    }

    /// Derives a strictly tightened child [`CallContext`] for one nested hop, returning
    /// `(child_context, parent_remaining_budget)`.
    pub fn derive_child(
        &self,
        parent_run_id: &str,
        callable: &Callable,
    ) -> Result<(Self, Option<ScopeBudget>), CallError> {
        self.validate()?;
        validate_call_id("parent_run_id", parent_run_id)?;
        let Some(child_depth) = self.remaining_depth.checked_sub(1) else {
            return Err(CallError::new(
                CallErrorCode::DepthLimitExceeded,
                "callable remaining_depth is 0; nested invocation denied",
            ));
        };
        callable.validate()?;
        let allowed_tools = narrow_allowed_tools(&self.allowed_tools, callable.allowed_tools())?;
        let timeout_s = clamp_timeout_s(self.timeout_s, callable.timeout_s())?;
        let (child_budget, parent_rem) = split_child_budget(
            self.budget.as_ref(),
            callable.budget(),
            callable.kind(),
            child_depth,
        )?;
        Ok((
            Self {
                remaining_depth: child_depth,
                trace_id: self.trace_id.clone(),
                parent_run_id: Some(parent_run_id.to_string()),
                origin_automation_id: self.origin_automation_id.clone(),
                allowed_tools,
                timeout_s,
                budget: child_budget,
            },
            parent_rem,
        ))
    }
}

/// Out-of-band envelope stored under `Context::trusted()["call_context"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrustedCallEnvelope {
    pub run_id: String,
    pub context: CallContext,
}

impl TrustedCallEnvelope {
    pub fn validate(&self) -> Result<(), CallError> {
        validate_call_id("run_id", &self.run_id)?;
        self.context.validate()
    }
}

pub fn attach_trusted_call_context(
    ctx: &mut Context,
    run_id: impl Into<String>,
    context: CallContext,
) -> Result<(), CallError> {
    let env = TrustedCallEnvelope {
        run_id: run_id.into(),
        context,
    };
    env.validate()?;
    let val = serde_json::to_value(&env)
        .map_err(|e| CallError::new(CallErrorCode::ExecutionFailed, e.to_string()))?;
    ctx.set_trusted(TRUSTED_CALL_CONTEXT_KEY, val);
    Ok(())
}

pub fn extract_trusted_call_envelope(
    ctx: Option<&Context>,
) -> Result<Option<TrustedCallEnvelope>, CallError> {
    let Some(ctx) = ctx else {
        return Ok(None);
    };
    let trusted = ctx.trusted();
    let Some(raw) = trusted
        .get(TRUSTED_CALL_CONTEXT_KEY)
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    let env: TrustedCallEnvelope = serde_json::from_value(raw.clone()).map_err(|e| {
        CallError::new(
            CallErrorCode::InvalidArguments,
            format!("invalid trusted '{TRUSTED_CALL_CONTEXT_KEY}': {e}"),
        )
    })?;
    env.validate()?;
    Ok(Some(env))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct BudgetUsage {
    pub tokens: i64,
    pub cost_micros: i64,
    pub steps: i64,
    pub agents: i64,
    pub repairs: i64,
}

impl BudgetUsage {
    pub fn validate(&self) -> Result<(), CallError> {
        for (name, val) in [
            ("tokens", self.tokens),
            ("cost_micros", self.cost_micros),
            ("steps", self.steps),
            ("agents", self.agents),
            ("repairs", self.repairs),
        ] {
            if val < 0 {
                return Err(CallError::new(
                    CallErrorCode::InvalidArguments,
                    format!("BudgetUsage.{name} must be non-negative (got {val})"),
                ));
            }
        }
        Ok(())
    }

    pub fn saturating_add(&self, other: &Self) -> Self {
        Self {
            tokens: self.tokens.saturating_add(other.tokens),
            cost_micros: self.cost_micros.saturating_add(other.cost_micros),
            steps: self.steps.saturating_add(other.steps),
            agents: self.agents.saturating_add(other.agents),
            repairs: self.repairs.saturating_add(other.repairs),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallTraceEntry {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_automation_id: Option<String>,
    pub kind: CallableKind,
    pub remaining_depth: u32,
    pub status: CallStatus,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<CallErrorCode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<CallTraceEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CallResult {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_automation_id: Option<String>,
    pub kind: CallableKind,
    pub status: CallStatus,
    pub output: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_blobs: Vec<String>,
    pub duration_ms: u64,
    #[serde(default)]
    pub usage: BudgetUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_budget: Option<ScopeBudget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<CallTraceEntry>,
}

impl CallResult {
    pub fn to_trace_entry(&self, remaining_depth: u32) -> CallTraceEntry {
        CallTraceEntry {
            run_id: self.run_id.clone(),
            parent_run_id: self.parent_run_id.clone(),
            trace_id: self.trace_id.clone(),
            origin_automation_id: self.origin_automation_id.clone(),
            kind: self.kind,
            remaining_depth,
            status: self.status,
            duration_ms: self.duration_ms,
            error_code: None,
            children: self.children.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhenVerdict {
    pub fire: bool,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_after_s: Option<u64>,
}

impl WhenVerdict {
    pub fn validate(&self) -> Result<(), CallError> {
        if self.reason.trim().is_empty() {
            return Err(CallError::new(
                CallErrorCode::SchemaValidationFailed,
                "WhenVerdict.reason must be non-empty",
            ));
        }
        if let Some(secs) = self.next_check_after_s {
            if !(1..=MAX_NEXT_CHECK_AFTER_S).contains(&secs) {
                return Err(CallError::new(
                    CallErrorCode::SchemaValidationFailed,
                    format!(
                        "WhenVerdict.next_check_after_s ({secs}) must be within \
                         1..={MAX_NEXT_CHECK_AFTER_S}"
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn parse_value(val: &Value) -> Result<Self, CallError> {
        validate_output_value(&when_verdict_schema(), val)?;
        let verdict: Self = serde_json::from_value(val.clone()).map_err(|e| {
            CallError::new(
                CallErrorCode::SchemaValidationFailed,
                format!("invalid WhenVerdict: {e}"),
            )
        })?;
        verdict.validate()?;
        Ok(verdict)
    }
}

pub fn when_verdict_schema() -> Value {
    json!({
        "type": "object",
        "required": ["fire", "reason"],
        "additionalProperties": false,
        "properties": {
            "fire": { "type": "boolean" },
            "reason": { "type": "string" },
            "args": { "type": ["object", "null"] },
            "next_check_after_s": {
                "type": ["integer", "null"],
                "minimum": 1,
                "maximum": MAX_NEXT_CHECK_AFTER_S
            }
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WhenDecision {
    Fired,
    Skipped,
    SkippedSelfRun,
}

impl WhenDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fired => "fired",
            Self::Skipped => "skipped",
            Self::SkippedSelfRun => "skipped_self_run",
        }
    }
}

pub(crate) fn validate_call_id(field: &str, raw: &str) -> Result<(), CallError> {
    if raw.is_empty() || raw.len() > MAX_CALL_ID_LEN {
        return Err(CallError::new(
            CallErrorCode::InvalidArguments,
            format!("{field} must be 1..={MAX_CALL_ID_LEN} bytes"),
        ));
    }
    if raw.trim() != raw || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CallError::new(
            CallErrorCode::InvalidArguments,
            format!("{field} must not contain whitespace or control characters"),
        ));
    }
    Ok(())
}

pub(crate) fn validate_tool_set(tools: &BTreeSet<String>) -> Result<(), CallError> {
    for t in tools {
        if t == "*" {
            return Err(CallError::capability_escalation(vec!["*".to_string()]));
        }
        if t.is_empty()
            || t.len() > MAX_TOOL_NAME_LEN
            || t.trim() != t
            || t.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(CallError::new(
                CallErrorCode::InvalidArguments,
                format!("invalid tool name '{t}' in allowed_tools"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_timeout_s(timeout_s: u64) -> Result<(), CallError> {
    if !(MIN_CALL_TIMEOUT_S..=MAX_CALL_TIMEOUT_S).contains(&timeout_s) {
        return Err(CallError::new(
            CallErrorCode::InvalidArguments,
            format!(
                "timeout_s ({timeout_s}) must be within {MIN_CALL_TIMEOUT_S}..={MAX_CALL_TIMEOUT_S}"
            ),
        ));
    }
    Ok(())
}

fn clamp_timeout_s(parent: u64, requested: Option<u64>) -> Result<u64, CallError> {
    validate_timeout_s(parent)?;
    match requested {
        None => Ok(parent),
        Some(req) => {
            validate_timeout_s(req)?;
            Ok(parent.min(req))
        }
    }
}

fn validate_common_spec(
    output_schema: Option<&Value>,
    allowed_tools: &BTreeSet<String>,
    timeout_s: Option<u64>,
    budget: Option<&ScopeBudget>,
) -> Result<(), CallError> {
    validate_tool_set(allowed_tools)?;
    if let Some(ts) = timeout_s {
        validate_timeout_s(ts)?;
    }
    if let Some(b) = budget {
        b.validate()
            .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e))?;
    }
    if let Some(schema) = output_schema {
        validate_output_schema(schema)?;
    }
    Ok(())
}

/// Rejects `"*"` and any tool in `requested \ parent` with `CapabilityEscalation`.
pub fn narrow_allowed_tools(
    parent: &BTreeSet<String>,
    requested: &BTreeSet<String>,
) -> Result<BTreeSet<String>, CallError> {
    validate_tool_set(requested)?;
    let denied: Vec<String> = requested.difference(parent).cloned().collect();
    if !denied.is_empty() {
        return Err(CallError::capability_escalation(denied));
    }
    Ok(parent.intersection(requested).cloned().collect())
}

/// Validates an `output_schema` against the bounded `core::rpc::schema` subset (`OD-AC-02`).
pub fn validate_output_schema(schema: &Value) -> Result<(), CallError> {
    let encoded_len = serde_json::to_vec(schema)
        .map_err(|e| CallError::new(CallErrorCode::InvalidSchema, e.to_string()))?
        .len();
    if encoded_len > MAX_OUTPUT_SCHEMA_BYTES {
        return Err(CallError::new(
            CallErrorCode::InvalidSchema,
            format!("output_schema exceeds {MAX_OUTPUT_SCHEMA_BYTES} bytes (got {encoded_len})"),
        ));
    }
    check_schema_subset(schema, 0).map_err(|e| CallError::new(CallErrorCode::InvalidSchema, e))?;
    validate_schema_definition(schema).map_err(|e| CallError::new(CallErrorCode::InvalidSchema, e))
}

pub fn validate_output_value(schema: &Value, value: &Value) -> Result<(), CallError> {
    validate_json_schema(schema, value).map_err(|e| {
        CallError::new(
            CallErrorCode::SchemaValidationFailed,
            format!("output failed output_schema validation: {e}"),
        )
    })
}

fn check_schema_subset(node: &Value, depth: usize) -> Result<(), String> {
    if depth > MAX_OUTPUT_SCHEMA_DEPTH {
        return Err(format!(
            "output_schema exceeds maximum nesting depth ({MAX_OUTPUT_SCHEMA_DEPTH})"
        ));
    }
    let obj = match node {
        Value::Bool(_) => return Ok(()),
        Value::Object(obj) => obj,
        _ => return Err("JSON Schema node must be an object or boolean".into()),
    };
    for (k, v) in obj {
        match k.as_str() {
            "type" => {
                if let Value::Array(arr) = v {
                    if arr.is_empty() {
                        return Err("schema 'type' array must be non-empty".into());
                    }
                }
            }
            "enum" => {
                let arr = v.as_array().ok_or("schema 'enum' must be an array")?;
                if arr.is_empty() {
                    return Err("schema 'enum' array must be non-empty".into());
                }
            }
            "required" => {
                let arr = v.as_array().ok_or("schema 'required' must be an array")?;
                if !arr.iter().all(Value::is_string) {
                    return Err("schema 'required' entries must be strings".into());
                }
            }
            "properties" | "$defs" | "definitions" => {
                let map = v
                    .as_object()
                    .ok_or_else(|| format!("schema '{k}' must be an object"))?;
                for sub in map.values() {
                    check_schema_subset(sub, depth + 1)?;
                }
            }
            "additionalProperties" => check_schema_subset(v, depth + 1)?,
            "items" => {
                if let Some(arr) = v.as_array() {
                    for sub in arr {
                        check_schema_subset(sub, depth + 1)?;
                    }
                } else {
                    check_schema_subset(v, depth + 1)?;
                }
            }
            "prefixItems" | "anyOf" | "oneOf" | "allOf" => {
                let arr = v
                    .as_array()
                    .ok_or_else(|| format!("schema '{k}' must be an array"))?;
                if arr.is_empty() {
                    return Err(format!("schema '{k}' array must be non-empty"));
                }
                for sub in arr {
                    check_schema_subset(sub, depth + 1)?;
                }
            }
            "minItems" | "maxItems" => {
                if v.as_u64().is_none() {
                    return Err(format!("schema '{k}' must be a non-negative integer"));
                }
            }
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
                if v.as_f64().is_none() {
                    return Err(format!("schema '{k}' must be a finite number"));
                }
            }
            "$ref" => {
                if !v.is_string() {
                    return Err("schema '$ref' must be a string".into());
                }
            }
            "const" | "title" | "description" | "default" | "examples" | "$schema" | "$id"
            | "$comment" => {}
            other => return Err(format!("unsupported JSON Schema keyword '{other}'")),
        }
    }
    Ok(())
}

pub(crate) fn tighten_budget(a: &ScopeBudget, b: &ScopeBudget) -> ScopeBudget {
    ScopeBudget {
        tokens: a.tokens.min(b.tokens),
        cost_micros: a.cost_micros.min(b.cost_micros),
        steps: a.steps.min(b.steps),
        agents: a.agents.min(b.agents),
        global_repairs: a.global_repairs.min(b.global_repairs),
        deadline_ms: a.deadline_ms.min(b.deadline_ms),
        max_depth: a.max_depth.min(b.max_depth),
    }
}

fn subtract_budget_slice(
    parent: &ScopeBudget,
    child: &ScopeBudget,
    max_child_depth: i64,
) -> Result<ScopeBudget, CallError> {
    parent
        .validate()
        .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e))?;
    child
        .validate()
        .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e))?;
    if child.max_depth > max_child_depth {
        return Err(CallError::new(
            CallErrorCode::BudgetExceeded,
            format!(
                "child budget.max_depth ({}) exceeds allowed ceiling ({max_child_depth})",
                child.max_depth
            ),
        ));
    }
    if child.deadline_ms > parent.deadline_ms {
        return Err(CallError::new(
            CallErrorCode::BudgetExceeded,
            "child budget.deadline_ms exceeds parent deadline_ms",
        ));
    }
    let after = parent
        .try_debit(
            child.tokens,
            child.cost_micros,
            child.steps,
            child.global_repairs,
        )
        .map_err(|e| CallError::new(CallErrorCode::BudgetExceeded, e))?;
    let agents = after
        .agents
        .checked_sub(child.agents)
        .filter(|&v| v >= 0)
        .ok_or_else(|| {
            CallError::new(CallErrorCode::BudgetExceeded, "insufficient agents budget")
        })?;
    Ok(ScopeBudget { agents, ..after })
}

fn split_child_budget(
    parent: Option<&ScopeBudget>,
    requested: Option<&ScopeBudget>,
    kind: CallableKind,
    child_depth: u32,
) -> Result<(Option<ScopeBudget>, Option<ScopeBudget>), CallError> {
    let Some(parent_b) = parent else {
        let Some(req) = requested else {
            return Ok((None, None));
        };
        if req.max_depth > i64::from(child_depth) {
            return Err(CallError::new(
                CallErrorCode::BudgetExceeded,
                format!(
                    "child budget.max_depth ({}) exceeds child remaining_depth ({child_depth})",
                    req.max_depth
                ),
            ));
        }
        return Ok((Some(*req), None));
    };

    if parent_b.max_depth < 1 {
        return Err(CallError::new(
            CallErrorCode::DepthLimitExceeded,
            "parent ScopeBudget.max_depth < 1 cannot spawn nested callable",
        ));
    }
    let max_child_depth = (parent_b.max_depth - 1).min(i64::from(child_depth));

    match kind {
        CallableKind::Agent => {
            if parent_b.agents < 1 {
                return Err(CallError::new(
                    CallErrorCode::BudgetExceeded,
                    "insufficient agents budget for nested agent.invoke",
                ));
            }
            let child_b = match requested {
                Some(r) => *r,
                None => ScopeBudget {
                    agents: parent_b.agents - 1,
                    max_depth: max_child_depth,
                    ..*parent_b
                },
            };
            if child_b.max_depth > max_child_depth {
                return Err(CallError::new(
                    CallErrorCode::BudgetExceeded,
                    format!(
                        "child budget.max_depth ({}) exceeds allowed ceiling ({max_child_depth})",
                        child_b.max_depth
                    ),
                ));
            }
            let rem = parent_b
                .try_split(&child_b)
                .map_err(|e| CallError::new(CallErrorCode::BudgetExceeded, e))?;
            Ok((Some(child_b), Some(rem)))
        }
        CallableKind::Program => {
            let after_step = parent_b
                .try_debit(0, 0, 1, 0)
                .map_err(|e| CallError::new(CallErrorCode::BudgetExceeded, e))?;
            let child_b = match requested {
                Some(r) => *r,
                None => ScopeBudget {
                    max_depth: max_child_depth,
                    ..after_step
                },
            };
            let rem = subtract_budget_slice(&after_step, &child_b, max_child_depth)?;
            Ok((Some(child_b), Some(rem)))
        }
    }
}

pub fn debit_usage(budget: &ScopeBudget, usage: &BudgetUsage) -> Result<ScopeBudget, CallError> {
    usage.validate()?;
    let left = budget
        .try_debit(usage.tokens, usage.cost_micros, usage.steps, usage.repairs)
        .map_err(|e| CallError::new(CallErrorCode::BudgetExceeded, e))?;
    let agents = left
        .agents
        .checked_sub(usage.agents)
        .filter(|&v| v >= 0)
        .ok_or_else(|| CallError::new(CallErrorCode::BudgetExceeded, "agents budget exhausted"))?;
    Ok(ScopeBudget { agents, ..left })
}

pub fn settle_child_budget(
    parent_remainder: &ScopeBudget,
    child_reserved: &ScopeBudget,
    usage: &BudgetUsage,
) -> Result<ScopeBudget, CallError> {
    let left = debit_usage(child_reserved, usage)?;
    let add = |a: i64, b: i64, field: &str| {
        a.checked_add(b).ok_or_else(|| {
            CallError::new(
                CallErrorCode::BudgetExceeded,
                format!("budget.{field} settlement overflowed i64"),
            )
        })
    };
    Ok(ScopeBudget {
        tokens: add(parent_remainder.tokens, left.tokens, "tokens")?,
        cost_micros: add(parent_remainder.cost_micros, left.cost_micros, "cost_micros")?,
        steps: add(parent_remainder.steps, left.steps, "steps")?,
        agents: add(parent_remainder.agents, left.agents, "agents")?,
        global_repairs: add(
            parent_remainder.global_repairs,
            left.global_repairs,
            "global_repairs",
        )?,
        deadline_ms: parent_remainder.deadline_ms,
        max_depth: parent_remainder.max_depth,
    })
}

pub(crate) fn effective_deadline_duration(
    timeout_s: u64,
    budget: Option<&ScopeBudget>,
    now_ms: i64,
) -> Result<Duration, CallError> {
    let mut dur = Duration::from_secs(timeout_s);
    if let Some(b) = budget {
        let rem_ms = b.deadline_ms.saturating_sub(now_ms);
        if rem_ms <= 0 {
            return Err(CallError::new(
                CallErrorCode::Timeout,
                "ScopeBudget.deadline_ms already expired",
            ));
        }
        dur = dur.min(Duration::from_millis(rem_ms as u64));
    }
    Ok(dur)
}

#[derive(Debug, Clone)]
struct LedgerEntry {
    remaining: ScopeBudget,
    in_flight: usize,
    seq: u64,
}

#[derive(Debug)]
struct LedgerState {
    entries: BTreeMap<(String, String), LedgerEntry>,
    max_entries: usize,
    next_seq: u64,
}

impl LedgerState {
    fn evict_idle_if_full(&mut self) {
        while self.entries.len() >= self.max_entries {
            let oldest_idle = self
                .entries
                .iter()
                .filter(|(_, e)| e.in_flight == 0)
                .min_by_key(|(_, e)| e.seq)
                .map(|(k, _)| k.clone());
            match oldest_idle {
                Some(old_key) => {
                    self.entries.remove(&old_key);
                }
                None => break,
            }
        }
    }
}

/// Host-side mutable per-`(trace_id, run_id)` [`ScopeBudget`] ledger preventing sibling
/// `agent.invoke` / `callable.run_program` calls inside an automation run from double-spending.
#[derive(Debug, Clone)]
pub struct RunBudgetLedger {
    state: Arc<Mutex<LedgerState>>,
}

impl Default for RunBudgetLedger {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_LEDGER_RUNS)
    }
}

impl RunBudgetLedger {
    pub fn new(max_entries: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(LedgerState {
                entries: BTreeMap::new(),
                max_entries: max_entries.max(1),
                next_seq: 1,
            })),
        }
    }

    /// Seeds (or monotonically tightens) the root budget for an automation `(trace_id, run_id)`.
    pub fn seed_run(
        &self,
        trace_id: &str,
        run_id: &str,
        budget: ScopeBudget,
    ) -> Result<(), CallError> {
        validate_call_id("trace_id", trace_id)?;
        validate_call_id("run_id", run_id)?;
        budget
            .validate()
            .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e))?;
        let key = (trace_id.to_string(), run_id.to_string());
        let mut guard = lock_or_recover(&self.state);
        let seq = guard.next_seq;
        guard.next_seq = guard.next_seq.saturating_add(1);
        if let Some(entry) = guard.entries.get_mut(&key) {
            entry.remaining = tighten_budget(&entry.remaining, &budget);
            entry.seq = seq;
        } else {
            guard.evict_idle_if_full();
            guard.entries.insert(
                key,
                LedgerEntry {
                    remaining: budget,
                    in_flight: 0,
                    seq,
                },
            );
        }
        Ok(())
    }

    /// Atomically reserves a child [`ScopeBudget`] slice for `(parent_context.trace_id,
    /// parent_run_id)`.
    pub fn reserve_child(
        &self,
        parent_context: &CallContext,
        parent_run_id: &str,
        callable: &Callable,
    ) -> Result<(CallContext, Option<BudgetReservation>), CallError> {
        let Some(snapshot) = parent_context.budget else {
            let (child_ctx, _) = parent_context.derive_child(parent_run_id, callable)?;
            return Ok((child_ctx, None));
        };
        parent_context.validate()?;
        validate_call_id("parent_run_id", parent_run_id)?;
        let key = (parent_context.trace_id.clone(), parent_run_id.to_string());
        let mut guard = lock_or_recover(&self.state);
        let seq = guard.next_seq;
        guard.next_seq = guard.next_seq.saturating_add(1);

        let (child_ctx, reserved) = if let Some(entry) = guard.entries.get_mut(&key) {
            let effective_budget = tighten_budget(&entry.remaining, &snapshot);
            let mut effective_parent = parent_context.clone();
            effective_parent.budget = Some(effective_budget);
            let (child_ctx, eff_rem) = effective_parent.derive_child(parent_run_id, callable)?;
            let reserved = child_ctx.budget.ok_or_else(|| {
                CallError::new(CallErrorCode::BudgetExceeded, "missing derived child budget")
            })?;
            let new_rem = if entry.remaining == effective_budget {
                eff_rem
            } else {
                split_child_budget(
                    Some(&entry.remaining),
                    Some(&reserved),
                    callable.kind(),
                    child_ctx.remaining_depth,
                )?
                .1
            }
            .ok_or_else(|| {
                CallError::new(CallErrorCode::BudgetExceeded, "missing parent budget remainder")
            })?;
            entry.remaining = new_rem;
            entry.in_flight = entry.in_flight.saturating_add(1);
            entry.seq = seq;
            (child_ctx, reserved)
        } else {
            let (child_ctx, parent_rem) = parent_context.derive_child(parent_run_id, callable)?;
            let reserved = child_ctx.budget.ok_or_else(|| {
                CallError::new(CallErrorCode::BudgetExceeded, "missing derived child budget")
            })?;
            let remaining = parent_rem.ok_or_else(|| {
                CallError::new(CallErrorCode::BudgetExceeded, "missing parent budget remainder")
            })?;
            guard.evict_idle_if_full();
            guard.entries.insert(
                key.clone(),
                LedgerEntry {
                    remaining,
                    in_flight: 1,
                    seq,
                },
            );
            (child_ctx, reserved)
        };

        Ok((
            child_ctx,
            Some(BudgetReservation {
                state: Arc::clone(&self.state),
                key,
                reserved,
                settled: false,
            }),
        ))
    }

    pub fn remaining(&self, trace_id: &str, run_id: &str) -> Option<ScopeBudget> {
        let guard = lock_or_recover(&self.state);
        guard
            .entries
            .get(&(trace_id.to_string(), run_id.to_string()))
            .map(|e| e.remaining)
    }

    pub fn release_run(&self, trace_id: &str, run_id: &str) -> bool {
        let mut guard = lock_or_recover(&self.state);
        let key = (trace_id.to_string(), run_id.to_string());
        if guard.entries.get(&key).is_some_and(|e| e.in_flight == 0) {
            guard.entries.remove(&key);
            true
        } else {
            false
        }
    }
}

/// Active linear [`ScopeBudget`] reservation; dropping unsettled conservatively retains the hold.
#[derive(Debug)]
pub struct BudgetReservation {
    state: Arc<Mutex<LedgerState>>,
    key: (String, String),
    reserved: ScopeBudget,
    settled: bool,
}

impl BudgetReservation {
    pub const fn reserved(&self) -> ScopeBudget {
        self.reserved
    }

    pub fn settle(mut self, usage: &BudgetUsage) -> Result<(), CallError> {
        self.settled = true;
        let mut guard = lock_or_recover(&self.state);
        let Some(entry) = guard.entries.get_mut(&self.key) else {
            return Ok(());
        };
        entry.in_flight = entry.in_flight.saturating_sub(1);
        let next = settle_child_budget(&entry.remaining, &self.reserved, usage)?;
        entry.remaining = next;
        Ok(())
    }
}

impl Drop for BudgetReservation {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let mut guard = lock_or_recover(&self.state);
        if let Some(entry) = guard.entries.get_mut(&self.key) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
        }
    }
}

/// Request delivered to a host-supplied or OOP [`CallableDispatcher`].
#[derive(Debug, Clone)]
pub struct CallableDispatchRequest {
    /// Owning automation `run_id` (keyed alongside `context.trace_id` in `ledger`).
    pub run_id: String,
    pub callable: Callable,
    pub context: CallContext,
    pub ledger: RunBudgetLedger,
    pub origin_chain: Vec<String>,
}

/// Execution backend for `Callable::Program` and `Callable::Agent` phases (zero `async-trait`).
pub trait CallableDispatcher: Send + Sync + 'static {
    /// Returns `true` when this dispatcher is currently ready to execute `callable`
    /// for an autonomous (non-manual) daemon trigger without failing closed on a
    /// missing live model/invoker or missing host tool context.
    ///
    /// Checked before claiming `lease:cron:*` dedup/slot leases so a model-less or
    /// fallback-only daemon never steals leases from a live `Model`-capable host.
    /// Manual `automation.run_now` calls still proceed to dispatch and record their outcome.
    fn can_dispatch_callable(&self, _callable: &Callable) -> bool {
        true
    }

    fn dispatch<'a>(
        &'a self,
        req: CallableDispatchRequest,
        cancel: CancellationToken,
    ) -> RefFut<'a, Result<CallResult, CallError>>;
}

/// Out-of-process `core::rpc` [`CallableDispatcher`] forwarding only `AgentInvokeSpec` or
/// `ProgramSpec` (never a client-writable `CallContext`) to the host over `tools/call`.
#[derive(Clone)]
pub struct PeerCallableDispatcher {
    slot: PluginPeerSlot,
}

impl PeerCallableDispatcher {
    pub fn new(slot: PluginPeerSlot) -> Self {
        Self { slot }
    }
}

fn map_rpc_error(err: RpcError) -> CallError {
    if let Ok(parsed) = serde_json::from_str::<CallError>(&err.message) {
        return parsed;
    }
    let code = if err.code == RpcErrorCode::Forbidden.code()
        || err.code == RpcErrorCode::Unauthorized.code()
    {
        CallErrorCode::Forbidden
    } else if err.code == RpcErrorCode::InvalidParams.code() {
        CallErrorCode::InvalidArguments
    } else if err.code == RpcErrorCode::Timeout.code() {
        CallErrorCode::Timeout
    } else if err.code == RpcErrorCode::Cancelled.code() {
        CallErrorCode::Cancelled
    } else if err.code == RpcErrorCode::MethodNotFound.code() {
        CallErrorCode::InvokerUnavailable
    } else {
        CallErrorCode::ExecutionFailed
    };
    CallError::new(code, err.message)
}

impl CallableDispatcher for PeerCallableDispatcher {
    fn dispatch<'a>(
        &'a self,
        req: CallableDispatchRequest,
        cancel: CancellationToken,
    ) -> RefFut<'a, Result<CallResult, CallError>> {
        let slot = self.slot.clone();
        Box::pin(async move {
            // Forward the host-tightened capability, timeout, and budget slice on the spec itself
            // (still without embedding a client-writable CallContext in tool args).
            let (tool_name, args) = match &req.callable {
                Callable::Agent(spec) => {
                    let mut tightened = spec.clone();
                    tightened.allowed_tools = req.context.allowed_tools.clone();
                    tightened.timeout_s = Some(req.context.timeout_s);
                    tightened.budget = req.context.budget;
                    (
                        TOOL_AGENT_INVOKE,
                        serde_json::to_value(&tightened).map_err(|e| {
                            CallError::new(CallErrorCode::InvalidArguments, e.to_string())
                        })?,
                    )
                }
                Callable::Program(spec) => {
                    let mut tightened = spec.clone();
                    tightened.allowed_tools = req.context.allowed_tools.clone();
                    tightened.timeout_s = Some(req.context.timeout_s);
                    tightened.budget = req.context.budget;
                    (
                        TOOL_CALLABLE_RUN_PROGRAM,
                        serde_json::to_value(&tightened).map_err(|e| {
                            CallError::new(CallErrorCode::InvalidArguments, e.to_string())
                        })?,
                    )
                }
            };
            let peer = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(CallError::new(CallErrorCode::Cancelled, "callable dispatch cancelled"));
                }
                p = slot.wait() => p,
            }
            .ok_or_else(|| {
                CallError::new(
                    CallErrorCode::InvokerUnavailable,
                    format!("cron host RPC peer unavailable for {tool_name}"),
                )
            })?;
            let params = ToolCallParams {
                name: tool_name.to_string(),
                args,
                turn: 0,
            };
            let timeout = Duration::from_secs(req.context.timeout_s);
            let res: ToolCallResult = peer
                .call_typed(METHOD_TOOLS_CALL, &params, Some(timeout), Some(cancel))
                .await
                .map_err(map_rpc_error)?;
            let text = res.text.ok_or_else(|| {
                CallError::new(
                    CallErrorCode::SchemaValidationFailed,
                    format!("host {tool_name} returned empty response"),
                )
            })?;
            serde_json::from_str::<CallResult>(&text).map_err(|e| {
                CallError::new(
                    CallErrorCode::SchemaValidationFailed,
                    format!("host {tool_name} returned invalid CallResult JSON: {e}"),
                )
            })
        })
    }
}
