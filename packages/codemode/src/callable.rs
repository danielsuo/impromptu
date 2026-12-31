//! Recursive `Callable = Program | Agent` contract, monotonic [`CallContext`]
//! narrowing, bounded `output_schema` validation, [`WhenVerdict`], and
//! [`CallableExecutor`] (`specs/automations.md` §§2–3).

use crate::bridge::{BoxFuture, HostToolClient};
use crate::contract::{
    CodeModeConfig, CodeModeError, ErrorCode, MAX_MAX_CALLS, MIN_MAX_CALLS, TOOL_AGENT_INVOKE,
};
use crate::sandbox::{run_program_sandbox, ProgramSandboxRequest};
use impromptu_core::agent::ReasoningEffort;
use impromptu_core::protocol::ScopeBudget;
use impromptu_core::rpc::{validate_json_schema, validate_schema_definition};
use impromptu_core::tool::{ContextToolExt, DoorClass, FuncToolExt};
use impromptu_core::{lock_or_recover, Context, Func, Input, Output};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

/// Host-owned `Context::trusted()` key carrying a serialized [`TrustedCallEnvelope`].
pub const TRUSTED_CALL_CONTEXT_KEY: &str = "call_context";
/// Default tool name for [`CallableExecutor::program_tool_func`].
pub const DEFAULT_PROGRAM_TOOL_NAME: &str = "callable.run_program";

/// Default root nesting depth (matches `specs/agentic-calculus.md` `OD-AC-05`).
pub const DEFAULT_CALL_DEPTH: u32 = 2;
/// Hard ceiling on [`CallContext::remaining_depth`].
pub const MAX_CALL_DEPTH: u32 = 16;
/// Default wall-clock timeout per callable hop in seconds.
pub const DEFAULT_CALL_TIMEOUT_S: u64 = 60;
/// Minimum allowed wall-clock timeout in seconds.
pub const MIN_CALL_TIMEOUT_S: u64 = 1;
/// Maximum allowed wall-clock timeout in seconds (1 hour).
pub const MAX_CALL_TIMEOUT_S: u64 = 3_600;
/// Maximum UTF-8 byte length for `trace_id`, `run_id`, and `origin_automation_id`.
pub const MAX_CALL_ID_LEN: usize = 128;
/// Maximum UTF-8 byte length for a tool name inside `allowed_tools`.
pub const MAX_TOOL_NAME_LEN: usize = 128;
/// Maximum serialized byte size for `output_schema` (`OD-AC-02`).
pub const MAX_OUTPUT_SCHEMA_BYTES: usize = 12_288;
/// Maximum nesting depth for `output_schema` (`OD-AC-02`).
pub const MAX_OUTPUT_SCHEMA_DEPTH: usize = 16;
/// Maximum adaptive backoff for [`WhenVerdict::next_check_after_s`] (30 days).
pub const MAX_NEXT_CHECK_AFTER_S: u64 = 30 * 24 * 60 * 60;

const RUN_ID_PREFIX_MAX_BYTES: usize = 96;
static NEXT_RUN_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn epoch_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Mints a deterministic-format, process-unique `run_id` strictly within [`MAX_CALL_ID_LEN`].
pub(crate) fn next_run_id(trace_id: &str) -> String {
    let seq = NEXT_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let end = trace_id.floor_char_boundary(RUN_ID_PREFIX_MAX_BYTES.min(trace_id.len()));
    format!("{}:r{seq}", &trace_id[..end])
}

/// Discriminant for [`Callable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallableKind {
    Program,
    Agent,
}

/// Terminal execution status of a [`Callable`] hop or automation step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
    Skipped,
}

/// Closed error codes emitted by the recursive [`Callable`] boundary.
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

    pub const fn to_error_code(self) -> ErrorCode {
        match self {
            Self::InvalidArguments => ErrorCode::InvalidArguments,
            Self::DepthLimitExceeded => ErrorCode::DepthLimitExceeded,
            Self::CapabilityEscalation => ErrorCode::CapabilityEscalation,
            Self::BudgetExceeded => ErrorCode::BudgetExceeded,
            Self::InvalidSchema => ErrorCode::InvalidSchema,
            Self::SchemaValidationFailed => ErrorCode::SchemaValidationFailed,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::Timeout => ErrorCode::Timeout,
            Self::Cancelled => ErrorCode::Cancelled,
            Self::InvokerUnavailable => ErrorCode::InternalError,
            Self::ExecutionFailed => ErrorCode::ToolError,
        }
    }
}

/// Structured error returned by [`Callable`] validation and execution.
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

impl From<CallError> for CodeModeError {
    fn from(err: CallError) -> Self {
        CodeModeError::for_tool(err.code.to_error_code(), TOOL_AGENT_INVOKE, err.message)
    }
}

impl From<CodeModeError> for CallError {
    fn from(err: CodeModeError) -> Self {
        let code = match err.code {
            ErrorCode::InvalidArguments | ErrorCode::CodeTooLarge => {
                CallErrorCode::InvalidArguments
            }
            ErrorCode::DepthLimitExceeded => CallErrorCode::DepthLimitExceeded,
            ErrorCode::CapabilityEscalation => CallErrorCode::CapabilityEscalation,
            ErrorCode::BudgetExceeded => CallErrorCode::BudgetExceeded,
            ErrorCode::InvalidSchema => CallErrorCode::InvalidSchema,
            ErrorCode::SchemaValidationFailed => CallErrorCode::SchemaValidationFailed,
            ErrorCode::Forbidden | ErrorCode::RecursiveCall => CallErrorCode::Forbidden,
            ErrorCode::Timeout => CallErrorCode::Timeout,
            ErrorCode::Cancelled => CallErrorCode::Cancelled,
            ErrorCode::UnknownTool
            | ErrorCode::ToolError
            | ErrorCode::CallLimitExceeded
            | ErrorCode::SearchLimitExceeded
            | ErrorCode::LoopLimitExceeded
            | ErrorCode::RecursionLimitExceeded
            | ErrorCode::StackLimitExceeded
            | ErrorCode::MemoryLimitExceeded
            | ErrorCode::ScriptError
            | ErrorCode::InternalError => CallErrorCode::ExecutionFailed,
        };
        CallError::new(code, err.message)
    }
}

/// Deterministic sandboxed JavaScript program specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProgramSpec {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    /// Explicit tool allowlist (defaults to empty / zero tools, default-deny).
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

/// Bounded agent invocation specification (also the argument to `await agent.invoke(...)`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentInvokeSpec {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    /// Explicit tool allowlist (defaults to empty / zero tools, default-deny).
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

    fn set_input(&mut self, input: Value) {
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
        if let Some(ref pid) = self.parent_run_id {
            validate_call_id("parent_run_id", pid)?;
        }
        if let Some(ref oid) = self.origin_automation_id {
            validate_call_id("origin_automation_id", oid)?;
        }
        validate_tool_set(&self.allowed_tools)?;
        validate_timeout_s(self.timeout_s)?;
        if let Some(ref b) = self.budget {
            b.validate()
                .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e))?;
        }
        Ok(())
    }

    /// Monotonically clamps `allowed_tools` to `self.allowed_tools ∩ ceiling` at a host boundary.
    pub fn intersect_tools(&self, ceiling: &BTreeSet<String>) -> Self {
        let mut next = self.clone();
        next.allowed_tools = self.allowed_tools.intersection(ceiling).cloned().collect();
        next
    }

    /// Tightens `self` for executing a root (non-nested) `callable` without decrementing depth.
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

/// Attaches a validated [`TrustedCallEnvelope`] to `ctx`'s host-owned trusted metadata map.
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

/// Parses and validates `Context::trusted()["call_context"]` when present (fail-closed on
/// malformed payloads).
pub fn extract_trusted_call_envelope(
    ctx: Option<&Context>,
) -> Result<Option<TrustedCallEnvelope>, CallError> {
    let Some(ctx) = ctx else {
        return Ok(None);
    };
    let trusted = ctx.trusted();
    let Some(raw) = trusted.get(TRUSTED_CALL_CONTEXT_KEY).filter(|v| !v.is_null()) else {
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

/// Observed additive budget consumption for a single [`Callable`] hop (excluding the `1`
/// agent/step slot already debited by the parent's `derive_child` split).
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

    pub(crate) fn from_reserved(b: &ScopeBudget) -> Self {
        Self {
            tokens: b.tokens,
            cost_micros: b.cost_micros,
            steps: b.steps,
            agents: b.agents,
            repairs: b.global_repairs,
        }
    }

    pub(crate) fn checked_add_child_agent(&self, child: &Self) -> Result<Self, CallError> {
        let add = |a: i64, b: i64, field: &str| {
            a.checked_add(b).ok_or_else(|| {
                CallError::new(
                    CallErrorCode::BudgetExceeded,
                    format!("BudgetUsage.{field} overflowed i64"),
                )
            })
        };
        let child_agents = add(child.agents, 1, "agents")?;
        Ok(Self {
            tokens: add(self.tokens, child.tokens, "tokens")?,
            cost_micros: add(self.cost_micros, child.cost_micros, "cost_micros")?,
            steps: add(self.steps, child.steps, "steps")?,
            agents: add(self.agents, child_agents, "agents")?,
            repairs: add(self.repairs, child.repairs, "repairs")?,
        })
    }
}

/// Nested call-tree audit record persisted on `automation_run` nodes.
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

/// Structured result of a completed [`Callable`] invocation.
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

/// Structured predicate output returned by an automation's `when` [`Callable`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhenVerdict {
    pub fire: bool,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Map<String, Value>>,
    /// Optional adaptive backoff in seconds when `fire == false` (`1..=MAX_NEXT_CHECK_AFTER_S`).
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
        let schema = when_verdict_schema();
        validate_output_value(&schema, val)?;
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

/// Canonical bounded JSON Schema for [`WhenVerdict`] (strictly within the §2.4 subset).
pub fn when_verdict_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["fire", "reason"],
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

/// Outcome of evaluating an automation's `when` gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WhenDecision {
    Fired,
    Skipped,
    SkippedSelfRun,
}

/// Per-evaluation guardrail options for [`CallableExecutor::execute_when_do`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhenDoOptions {
    pub ignore_self_runs: bool,
    pub one_shot: bool,
    pub event_origin_automation_id: Option<String>,
}

impl Default for WhenDoOptions {
    fn default() -> Self {
        Self {
            ignore_self_runs: true,
            one_shot: false,
            event_origin_automation_id: None,
        }
    }
}

/// Request passed to [`CallableExecutor::execute_when_do`].
#[derive(Debug, Clone, PartialEq)]
pub struct WhenDoRequest<'a> {
    pub automation_id: &'a str,
    pub when: &'a Callable,
    pub action: &'a Callable,
    pub event: Value,
    pub context: &'a CallContext,
    pub options: WhenDoOptions,
}

/// Combined `when` + optional `do` outcome suitable for persisting an `automation_run` node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhenDoResult {
    pub run_id: String,
    pub automation_id: String,
    pub trace_id: String,
    pub decision: WhenDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<WhenVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_result: Option<CallResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub do_result: Option<CallResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub do_error: Option<CallError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_after_s: Option<u64>,
    pub disable_after_run: bool,
}

/// Request delivered to an [`AgentInvoker`] after depth, capability, schema, and budget checks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentInvokeRequest {
    pub run_id: String,
    pub spec: AgentInvokeSpec,
    pub context: CallContext,
}

/// Raw structured output returned by an [`AgentInvoker`] prior to schema and budget verification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentInvokeOutput {
    pub output: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_blobs: Vec<String>,
    #[serde(default)]
    pub usage: BudgetUsage,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<CallTraceEntry>,
}

impl AgentInvokeOutput {
    pub fn new(output: Value) -> Self {
        Self {
            output,
            evidence_blobs: Vec::new(),
            usage: BudgetUsage::default(),
            children: Vec::new(),
        }
    }

    /// Parses raw agent text as JSON, failing closed with `SchemaValidationFailed` on
    /// unstructured/non-JSON output.
    pub fn from_json_text(raw: &str) -> Result<Self, CallError> {
        let output: Value = serde_json::from_str(raw).map_err(|e| {
            CallError::new(
                CallErrorCode::SchemaValidationFailed,
                format!("agent output is not valid JSON: {e}"),
            )
        })?;
        Ok(Self::new(output))
    }
}

/// Host seam executing one bounded `Agent` hop (in-process turn runner, OOP RPC, or test fake).
pub trait AgentInvoker: Send + Sync + 'static {
    fn invoke(
        &self,
        req: AgentInvokeRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<AgentInvokeOutput, CallError>>;
}

fn validate_call_id(field: &str, raw: &str) -> Result<(), CallError> {
    if raw.is_empty() || raw != raw.trim() {
        return Err(CallError::new(
            CallErrorCode::InvalidArguments,
            format!("{field} must be a non-empty trimmed string"),
        ));
    }
    if raw.len() > MAX_CALL_ID_LEN {
        return Err(CallError::new(
            CallErrorCode::InvalidArguments,
            format!("{field} exceeds {MAX_CALL_ID_LEN} bytes"),
        ));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CallError::new(
            CallErrorCode::InvalidArguments,
            format!("{field} must not contain whitespace or control characters"),
        ));
    }
    Ok(())
}

fn validate_tool_set(tools: &BTreeSet<String>) -> Result<(), CallError> {
    for name in tools {
        if name == "*" {
            return Err(CallError::capability_escalation(vec![name.clone()]));
        }
        if name.is_empty()
            || name != name.trim()
            || name.len() > MAX_TOOL_NAME_LEN
            || name.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(CallError::new(
                CallErrorCode::InvalidArguments,
                format!("invalid tool name '{name}' in allowed_tools"),
            ));
        }
    }
    Ok(())
}

fn validate_timeout_s(timeout_s: u64) -> Result<(), CallError> {
    if !(MIN_CALL_TIMEOUT_S..=MAX_CALL_TIMEOUT_S).contains(&timeout_s) {
        return Err(CallError::new(
            CallErrorCode::InvalidArguments,
            format!("timeout_s ({timeout_s}) must be within {MIN_CALL_TIMEOUT_S}..={MAX_CALL_TIMEOUT_S}"),
        ));
    }
    Ok(())
}

fn clamp_timeout_s(parent: u64, requested: Option<u64>) -> Result<u64, CallError> {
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
    if let Some(t) = timeout_s {
        validate_timeout_s(t)?;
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

/// Computes `parent ∩ requested`, failing closed with [`CallErrorCode::CapabilityEscalation`]
/// if `requested` contains `"*"` or any tool absent from `parent`.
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
            format!(
                "output_schema exceeds {MAX_OUTPUT_SCHEMA_BYTES} bytes (got {encoded_len})"
            ),
        ));
    }
    check_schema_subset(schema, 0).map_err(|e| CallError::new(CallErrorCode::InvalidSchema, e))?;
    validate_schema_definition(schema).map_err(|e| CallError::new(CallErrorCode::InvalidSchema, e))
}

/// Validates a JSON output value against a previously validated `output_schema`.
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
        .try_debit(child.tokens, child.cost_micros, child.steps, child.global_repairs)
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

pub(crate) fn debit_usage(
    budget: &ScopeBudget,
    usage: &BudgetUsage,
) -> Result<ScopeBudget, CallError> {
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

/// Debits `usage` from `child_reserved` and returns unspent additive capacity to
/// `parent_remainder` (preserving the `1` agent/step slot already debited by `derive_child`).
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

pub(crate) struct AgentInvokeFailure {
    pub error: CallError,
    pub observed_usage: Option<BudgetUsage>,
    pub duration_ms: u64,
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Shared bounded execution path for `Callable::Agent` and JS `await agent.invoke(...)`.
pub(crate) async fn invoke_agent_bounded(
    invoker: &Arc<dyn AgentInvoker>,
    spec: AgentInvokeSpec,
    context: CallContext,
    run_id: String,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<CallResult, AgentInvokeFailure> {
    let started = Instant::now();
    let child_cancel = cancel.child_token();
    let _cancel_guard = child_cancel.clone().drop_guard();
    let schema = spec.output_schema.clone();
    let req = AgentInvokeRequest {
        run_id: run_id.clone(),
        spec,
        context: context.clone(),
    };

    let out = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            child_cancel.cancel();
            return Err(AgentInvokeFailure {
                error: CallError::new(CallErrorCode::Cancelled, "agent.invoke cancelled"),
                observed_usage: None,
                duration_ms: elapsed_ms(started),
            });
        }
        res = tokio::time::timeout(timeout, invoker.invoke(req, child_cancel.clone())) => match res {
            Ok(Ok(out)) => out,
            Ok(Err(error)) => {
                return Err(AgentInvokeFailure {
                    error,
                    observed_usage: None,
                    duration_ms: elapsed_ms(started),
                });
            }
            Err(_) => {
                child_cancel.cancel();
                return Err(AgentInvokeFailure {
                    error: CallError::new(
                        CallErrorCode::Timeout,
                        format!("agent.invoke timed out after {} ms", timeout.as_millis()),
                    ),
                    observed_usage: None,
                    duration_ms: elapsed_ms(started),
                });
            }
        }
    };

    let duration_ms = elapsed_ms(started);
    let remaining_budget = match context.budget.as_ref() {
        Some(b) => match debit_usage(b, &out.usage) {
            Ok(left) => Some(left),
            Err(error) => {
                return Err(AgentInvokeFailure {
                    error,
                    observed_usage: None,
                    duration_ms,
                });
            }
        },
        None => {
            if let Err(error) = out.usage.validate() {
                return Err(AgentInvokeFailure {
                    error,
                    observed_usage: None,
                    duration_ms,
                });
            }
            None
        }
    };

    if let Some(ref s) = schema {
        if let Err(error) = validate_output_value(s, &out.output) {
            return Err(AgentInvokeFailure {
                error,
                observed_usage: Some(out.usage),
                duration_ms,
            });
        }
    }

    Ok(CallResult {
        run_id,
        parent_run_id: context.parent_run_id,
        trace_id: context.trace_id,
        origin_automation_id: context.origin_automation_id,
        kind: CallableKind::Agent,
        status: CallStatus::Succeeded,
        output: out.output,
        evidence_blobs: out.evidence_blobs,
        duration_ms,
        usage: out.usage,
        remaining_budget,
        children: out.children,
    })
}

/// Default maximum number of idle `(trace_id, run_id)` entries retained by [`RunBudgetLedger`].
pub const DEFAULT_MAX_LEDGER_RUNS: usize = 4_096;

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

fn tighten_budget(a: &ScopeBudget, b: &ScopeBudget) -> ScopeBudget {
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

/// Shared, host-authoritative mutable [`ScopeBudget`] ledger keyed by `(trace_id, run_id)`.
///
/// Prevents sequential or concurrent sibling `agent.invoke` / `callable.run_program` calls that
/// carry the same immutable `Context::trusted()["call_context"]` snapshot from double-spending
/// `agents`, `steps`, or additive budget fields.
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

    /// Atomically derives a child [`CallContext`] against the live remaining budget for
    /// `(parent_context.trace_id, parent_run_id)` and holds the child's reserved slice until
    /// [`BudgetReservation::settle`] (or conservatively forever if dropped unsettled).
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
            while guard.entries.len() >= guard.max_entries {
                let oldest_idle = guard
                    .entries
                    .iter()
                    .filter(|(_, e)| e.in_flight == 0)
                    .min_by_key(|(_, e)| e.seq)
                    .map(|(k, _)| k.clone());
                match oldest_idle {
                    Some(old_key) => {
                        guard.entries.remove(&old_key);
                    }
                    None => break,
                }
            }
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

    /// Returns the currently tracked remaining [`ScopeBudget`] for `(trace_id, run_id)`.
    pub fn remaining(&self, trace_id: &str, run_id: &str) -> Option<ScopeBudget> {
        let guard = lock_or_recover(&self.state);
        guard
            .entries
            .get(&(trace_id.to_string(), run_id.to_string()))
            .map(|e| e.remaining)
    }

    /// Removes a completed `(trace_id, run_id)` entry once no sibling reservations remain
    /// in flight. Returns `true` when removed.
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

/// Active linear [`ScopeBudget`] reservation inside a [`RunBudgetLedger`].
///
/// Dropping without calling [`Self::settle`] conservatively keeps the reserved slice debited.
#[derive(Debug)]
pub struct BudgetReservation {
    state: Arc<Mutex<LedgerState>>,
    key: (String, String),
    reserved: ScopeBudget,
    settled: bool,
}

impl BudgetReservation {
    /// Returns the reserved child [`ScopeBudget`] slice.
    pub const fn reserved(&self) -> ScopeBudget {
        self.reserved
    }

    /// Debits observed `usage` from the reservation and returns unspent additive capacity to the
    /// parent run's live remainder.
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

/// Symmetric executor driving nested `Callable::Program` and `Callable::Agent` hops.
pub struct CallableExecutor {
    cfg: CodeModeConfig,
    tools: Arc<dyn HostToolClient>,
    invoker: Arc<dyn AgentInvoker>,
    ledger: RunBudgetLedger,
}

impl CallableExecutor {
    pub fn new(
        cfg: CodeModeConfig,
        tools: Arc<dyn HostToolClient>,
        invoker: Arc<dyn AgentInvoker>,
    ) -> Result<Self, CallError> {
        cfg.validate()
            .map_err(|e| CallError::new(CallErrorCode::InvalidArguments, e))?;
        Ok(Self {
            cfg,
            tools,
            invoker,
            ledger: RunBudgetLedger::default(),
        })
    }

    /// Shares an explicit host-owned [`RunBudgetLedger`] across sibling executors or tool calls.
    pub fn with_budget_ledger(mut self, ledger: RunBudgetLedger) -> Self {
        self.ledger = ledger;
        self
    }

    /// Returns the shared [`RunBudgetLedger`] tracking per-`(trace_id, run_id)` sibling budgets.
    pub fn budget_ledger(&self) -> &RunBudgetLedger {
        &self.ledger
    }

    /// Releases a finished `(trace_id, run_id)` budget entry once no child hops remain in flight.
    pub fn release_run_budget(&self, trace_id: &str, run_id: &str) -> bool {
        self.ledger.release_run(trace_id, run_id)
    }

    /// Executes a root (or pre-derived) [`Callable`] under `context` without decrementing
    /// `remaining_depth`.
    pub async fn execute(
        &self,
        callable: &Callable,
        context: &CallContext,
        cancel: CancellationToken,
    ) -> Result<CallResult, CallError> {
        let effective_ctx = context.narrow_for_root(callable)?;
        self.execute_prepared(callable.clone(), effective_ctx, cancel)
            .await
            .map_err(|(err, _)| err)
    }

    /// Derives a strictly tightened child [`CallContext`] (decrementing `remaining_depth` by 1),
    /// reserves its [`ScopeBudget`] slice in the shared [`RunBudgetLedger`] for
    /// `(parent_context.trace_id, parent_run_id)`, and executes `callable`.
    pub async fn execute_child(
        &self,
        callable: &Callable,
        parent_context: &CallContext,
        parent_run_id: &str,
        cancel: CancellationToken,
    ) -> Result<CallResult, CallError> {
        let (child_ctx, reservation) =
            self.ledger
                .reserve_child(parent_context, parent_run_id, callable)?;
        match self
            .execute_prepared(callable.clone(), child_ctx, cancel)
            .await
        {
            Ok(res) => {
                if let Some(r) = reservation {
                    r.settle(&res.usage)?;
                }
                Ok(res)
            }
            Err((err, observed_usage)) => {
                if let (Some(r), Some(usage)) = (reservation, observed_usage) {
                    let _ = r.settle(&usage);
                }
                Err(err)
            }
        }
    }

    async fn execute_prepared(
        &self,
        callable: Callable,
        context: CallContext,
        cancel: CancellationToken,
    ) -> Result<CallResult, (CallError, Option<BudgetUsage>)> {
        let timeout = effective_deadline_duration(
            context.timeout_s,
            context.budget.as_ref(),
            epoch_now_ms(),
        )
        .map_err(|e| (e, Some(BudgetUsage::default())))?;
        let run_id = next_run_id(&context.trace_id);
        match callable {
            Callable::Agent(spec) => {
                invoke_agent_bounded(&self.invoker, spec, context, run_id, timeout, &cancel)
                    .await
                    .map_err(|f| (f.error, f.observed_usage))
            }
            Callable::Program(spec) => {
                let started = Instant::now();
                let schema = spec.output_schema.clone();
                let max_calls = self
                    .cfg
                    .effective_max_calls(spec.max_calls)
                    .map_err(|e| (CallError::from(e), Some(BudgetUsage::default())))?;
                let prog_out = run_program_sandbox(ProgramSandboxRequest {
                    code: spec.code,
                    input: Some(spec.input.unwrap_or(Value::Null)),
                    cfg: self.cfg.clone(),
                    timeout,
                    max_calls,
                    client: self.tools.clone(),
                    invoker: self.invoker.clone(),
                    run_id: run_id.clone(),
                    context: context.clone(),
                    cancel,
                })
                .await
                .map_err(|e| (CallError::from(e), None))?;
                if let Some(ref s) = schema {
                    if let Err(err) = validate_output_value(s, &prog_out.outcome.result) {
                        return Err((err, Some(prog_out.usage)));
                    }
                }
                Ok(CallResult {
                    run_id,
                    parent_run_id: context.parent_run_id,
                    trace_id: context.trace_id,
                    origin_automation_id: context.origin_automation_id,
                    kind: CallableKind::Program,
                    status: CallStatus::Succeeded,
                    output: prog_out.outcome.result,
                    evidence_blobs: prog_out.evidence_blobs,
                    duration_ms: elapsed_ms(started),
                    usage: prog_out.usage,
                    remaining_budget: prog_out.remaining_budget,
                    children: prog_out.children,
                })
            }
        }
    }

    /// Evaluates an automation's `when` predicate and invokes `action` only when `fire == true`.
    ///
    /// Both phases run via [`Self::execute`] (so `when` debits only its reported `usage` with no
    /// extra `1` agent/step slot). When `context.budget` is `None`, each phase gets a fresh
    /// `context.timeout_s` (up to `2 * timeout_s` total); `budget.deadline_ms` caps both together.
    pub async fn execute_when_do(
        &self,
        req: WhenDoRequest<'_>,
        cancel: CancellationToken,
    ) -> Result<WhenDoResult, CallError> {
        validate_call_id("automation_id", req.automation_id)?;
        if let Some(ref origin) = req.options.event_origin_automation_id {
            validate_call_id("event_origin_automation_id", origin)?;
        }
        req.context.validate()?;
        let run_id = next_run_id(&req.context.trace_id);

        if req.options.ignore_self_runs
            && req.options.event_origin_automation_id.as_deref() == Some(req.automation_id)
        {
            return Ok(WhenDoResult {
                run_id,
                automation_id: req.automation_id.to_string(),
                trace_id: req.context.trace_id.clone(),
                decision: WhenDecision::SkippedSelfRun,
                verdict: None,
                when_result: None,
                do_result: None,
                do_error: None,
                next_check_after_s: None,
                disable_after_run: false,
            });
        }

        let mut base_ctx = req.context.clone();
        base_ctx.origin_automation_id = Some(req.automation_id.to_string());
        base_ctx.parent_run_id = Some(run_id.clone());

        let mut when_callable = req.when.clone();
        let when_input = match when_callable.input() {
            None => req.event.clone(),
            Some(extra) => json!({ "event": req.event, "input": extra }),
        };
        when_callable.set_input(when_input);
        if let Callable::Agent(ref mut spec) = when_callable {
            if spec.output_schema.is_none() {
                spec.output_schema = Some(when_verdict_schema());
            }
        }

        let when_result = self
            .execute(&when_callable, &base_ctx, cancel.clone())
            .await?;
        let verdict = WhenVerdict::parse_value(&when_result.output)?;

        if !verdict.fire {
            let next_check_after_s = verdict.next_check_after_s;
            return Ok(WhenDoResult {
                run_id,
                automation_id: req.automation_id.to_string(),
                trace_id: base_ctx.trace_id,
                decision: WhenDecision::Skipped,
                verdict: Some(verdict),
                when_result: Some(when_result),
                do_result: None,
                do_error: None,
                next_check_after_s,
                disable_after_run: false,
            });
        }

        if let Some(ref root_budget) = base_ctx.budget {
            base_ctx.budget = Some(debit_usage(root_budget, &when_result.usage)?);
        }

        let mut do_callable = req.action.clone();
        let args_val = Value::Object(verdict.args.clone().unwrap_or_default());
        let do_input = match do_callable.input() {
            None => json!({
                "event": req.event,
                "reason": verdict.reason,
                "args": args_val,
            }),
            Some(extra) => json!({
                "event": req.event,
                "reason": verdict.reason,
                "args": args_val,
                "input": extra,
            }),
        };
        do_callable.set_input(do_input);

        let (do_result, do_error, disable_after_run) =
            match self.execute(&do_callable, &base_ctx, cancel).await {
                Ok(res) => {
                    let disable = req.options.one_shot && res.status == CallStatus::Succeeded;
                    (Some(res), None, disable)
                }
                Err(err) => (None, Some(err), false),
            };

        Ok(WhenDoResult {
            run_id,
            automation_id: req.automation_id.to_string(),
            trace_id: base_ctx.trace_id,
            decision: WhenDecision::Fired,
            verdict: Some(verdict),
            when_result: Some(when_result),
            do_result,
            do_error,
            next_check_after_s: None,
            disable_after_run,
        })
    }

    /// Builds a host-side [`Func`] tool letting an `Agent` invoke a nested [`ProgramSpec`]
    /// using the host-authoritative `Context::trusted()["call_context"]` envelope.
    pub fn program_tool_func(self: &Arc<Self>, name: &str) -> Func {
        let exec = Arc::clone(self);
        Func::tool_typed_with_door(
            name,
            "Execute a bounded nested sandboxed JavaScript Program callable under the active \
             host-authoritative CallContext.",
            DoorClass::TwoWay,
            move |spec: ProgramSpec, inp: Input| {
                let exec = Arc::clone(&exec);
                async move { dispatch_callable_tool(&exec, Callable::Program(spec), &inp).await }
            },
        )
    }

    /// Builds the host-side `agent.invoke` [`Func`] tool reading `CallContext` exclusively from
    /// `Context::trusted()["call_context"]` (never from model-writable arguments).
    pub fn agent_invoke_tool_func(self: &Arc<Self>) -> Func {
        let exec = Arc::clone(self);
        Func::tool_typed_with_door(
            TOOL_AGENT_INVOKE,
            "Invoke a bounded nested Agent callable under the active host-authoritative \
             CallContext and return a schema-validated CallResult.",
            DoorClass::TwoWay,
            move |spec: AgentInvokeSpec, inp: Input| {
                let exec = Arc::clone(&exec);
                async move { dispatch_callable_tool(&exec, Callable::Agent(spec), &inp).await }
            },
        )
    }
}

async fn dispatch_callable_tool(
    exec: &CallableExecutor,
    callable: Callable,
    inp: &Input,
) -> Result<Output, String> {
    let env = extract_trusted_call_envelope(inp.ctx())
        .map_err(|e| e.to_json_string())?
        .ok_or_else(|| {
            CallError::new(
                CallErrorCode::Forbidden,
                format!("missing host-authoritative '{TRUSTED_CALL_CONTEXT_KEY}' in trusted metadata"),
            )
            .to_json_string()
        })?;
    let cancel = inp
        .ctx()
        .map(|c| c.cancel.child_token())
        .unwrap_or_default();
    let res = exec
        .execute_child(&callable, &env.context, &env.run_id, cancel)
        .await
        .map_err(|e| e.to_json_string())?;
    let text = serde_json::to_string(&res)
        .map_err(|e| CallError::new(CallErrorCode::ExecutionFailed, e.to_string()).to_json_string())?;
    Ok(Output::text(text))
}
