//! Public contract types, validated configuration bounds, structured error codes,
//! deterministic output truncation, and RPC method catalog for `packages/codemode/`.

use impromptu_core::plugin::{
    core_contract_methods,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{find_contract_method, MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt;

pub const PLUGIN_NAME: &str = "codemode";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const TOOL_SEARCH: &str = "tool_search";
pub const TOOL_EXECUTE: &str = "tool_execute";
pub const TOOL_AGENT_INVOKE: &str = "agent.invoke";
pub const CODEMODE_TOOL_NAMES: &[&str] = &[TOOL_SEARCH, TOOL_EXECUTE];

pub const TOOL_SEARCH_DESCRIPTION: &str =
    "Search and filter active authorized session tools by keyword, glob, door level, tags, \
     parameter name, or a bounded read-only JS predicate over `tool` \
     ({name, description, door, tags, plugin, parameters}).";

pub const TOOL_EXECUTE_DESCRIPTION: &str =
    "Execute a bounded, sandboxed JavaScript snippet with zero filesystem, network, or ambient \
     host access. Exposes only synchronous `search(filter?)` and `call(tool_name, args?)` \
     bindings routed through the normal tool bus (RBAC, door gating, blocking hooks, and audit \
     trace). `call()` returns parsed JSON when a tool outputs valid JSON, or the raw string \
     otherwise. Recursive calls to `tool_execute` (and `tool_search`) are rejected.";

pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MIN_TIMEOUT_MS: u64 = 1;
pub const MAX_TIMEOUT_MS: u64 = 60_000;

pub const DEFAULT_MAX_CALLS: u32 = 32;
pub const MIN_MAX_CALLS: u32 = 1;
pub const MAX_MAX_CALLS: u32 = 100;

pub const DEFAULT_MAX_SEARCHES: u32 = 32;
pub const MIN_MAX_SEARCHES: u32 = 1;
pub const MAX_MAX_SEARCHES: u32 = 100;

pub const DEFAULT_MAX_LOOP_ITERATIONS: u64 = 50_000;
pub const MIN_MAX_LOOP_ITERATIONS: u64 = 1;
pub const MAX_MAX_LOOP_ITERATIONS: u64 = 5_000_000;

pub const DEFAULT_MAX_RECURSION_DEPTH: usize = 64;
pub const MIN_MAX_RECURSION_DEPTH: usize = 1;
pub const MAX_MAX_RECURSION_DEPTH: usize = 512;

pub const DEFAULT_MAX_STACK_SIZE: usize = 4_096;
pub const MIN_MAX_STACK_SIZE: usize = 64;
pub const MAX_MAX_STACK_SIZE: usize = 65_536;

pub const DEFAULT_MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024;
pub const MIN_MAX_MEMORY_BYTES: usize = 64 * 1024;
pub const MAX_MAX_MEMORY_BYTES: usize = 64 * 1024 * 1024;

pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024;
pub const MIN_MAX_OUTPUT_BYTES: usize = 256;
pub const MAX_MAX_OUTPUT_BYTES: usize = 64 * 1024;

pub const DEFAULT_MAX_CODE_BYTES: usize = 64 * 1024;
pub const MIN_MAX_CODE_BYTES: usize = 1;
pub const MAX_MAX_CODE_BYTES: usize = 256 * 1024;

pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 100;

pub const PREDICATE_MAX_LOOP_ITERATIONS: u64 = 10_000;
pub const PREDICATE_MAX_TIMEOUT_MS: u64 = 1_000;
pub const PREDICATE_MAX_BYTES: usize = 8 * 1024;

/// Returns `true` for tools reserved by `packages/codemode/` that cannot be invoked via `call()`.
#[inline]
pub fn is_reserved_tool(name: &str) -> bool {
    matches!(name.trim(), TOOL_SEARCH | TOOL_EXECUTE | TOOL_AGENT_INVOKE)
}

/// Operator-configured sandbox limits for `packages/codemode/`.
///
/// Per-call arguments on [`ToolExecuteArgs`] may only tighten these bounds, never widen them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CodeModeConfig {
    /// Maximum wall-clock execution time per `tool_execute` call in milliseconds.
    pub timeout_ms: u64,
    /// Maximum number of `call(tool_name, args)` host invocations per `tool_execute` run.
    pub max_calls: u32,
    /// Maximum number of `search(filter?)` host invocations per `tool_execute` run.
    pub max_searches: u32,
    /// Maximum loop iterations allowed per JS call frame before aborting.
    pub max_loop_iterations: u64,
    /// Maximum JS call-stack recursion depth.
    pub max_recursion_depth: usize,
    /// Maximum JS VM operand stack size.
    pub max_stack_size: usize,
    /// Memory budget in bytes enforced on `ArrayBuffer`/`SharedArrayBuffer`, bounded
    /// string/array growth builtins, and cumulative host-bridge JSON payloads.
    pub max_memory_bytes: usize,
    /// Maximum UTF-8 byte length of the JSON response returned to the model context.
    pub max_output_bytes: usize,
    /// Maximum UTF-8 byte length of an input `tool_execute` script.
    pub max_code_bytes: usize,
}

impl Default for CodeModeConfig {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_calls: DEFAULT_MAX_CALLS,
            max_searches: DEFAULT_MAX_SEARCHES,
            max_loop_iterations: DEFAULT_MAX_LOOP_ITERATIONS,
            max_recursion_depth: DEFAULT_MAX_RECURSION_DEPTH,
            max_stack_size: DEFAULT_MAX_STACK_SIZE,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_code_bytes: DEFAULT_MAX_CODE_BYTES,
        }
    }
}

fn check_range<T: Ord + fmt::Display>(name: &str, val: T, min: T, max: T) -> Result<(), String> {
    if val < min || val > max {
        return Err(format!(
            "codemode config `{name}` ({val}) must be within {min}..={max}"
        ));
    }
    Ok(())
}

impl CodeModeConfig {
    /// Validates every limit against its allowed range, failing loudly on out-of-range values.
    pub fn validate(&self) -> Result<(), String> {
        check_range(
            "timeout_ms",
            self.timeout_ms,
            MIN_TIMEOUT_MS,
            MAX_TIMEOUT_MS,
        )?;
        check_range("max_calls", self.max_calls, MIN_MAX_CALLS, MAX_MAX_CALLS)?;
        check_range(
            "max_searches",
            self.max_searches,
            MIN_MAX_SEARCHES,
            MAX_MAX_SEARCHES,
        )?;
        check_range(
            "max_loop_iterations",
            self.max_loop_iterations,
            MIN_MAX_LOOP_ITERATIONS,
            MAX_MAX_LOOP_ITERATIONS,
        )?;
        check_range(
            "max_recursion_depth",
            self.max_recursion_depth,
            MIN_MAX_RECURSION_DEPTH,
            MAX_MAX_RECURSION_DEPTH,
        )?;
        check_range(
            "max_stack_size",
            self.max_stack_size,
            MIN_MAX_STACK_SIZE,
            MAX_MAX_STACK_SIZE,
        )?;
        check_range(
            "max_memory_bytes",
            self.max_memory_bytes,
            MIN_MAX_MEMORY_BYTES,
            MAX_MAX_MEMORY_BYTES,
        )?;
        check_range(
            "max_output_bytes",
            self.max_output_bytes,
            MIN_MAX_OUTPUT_BYTES,
            MAX_MAX_OUTPUT_BYTES,
        )?;
        check_range(
            "max_code_bytes",
            self.max_code_bytes,
            MIN_MAX_CODE_BYTES,
            MAX_MAX_CODE_BYTES,
        )?;
        Ok(())
    }

    pub fn effective_timeout_ms(&self, requested: Option<u64>) -> Result<u64, CodeModeError> {
        match requested {
            None => Ok(self.timeout_ms),
            Some(v) if (MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&v) => Ok(v.min(self.timeout_ms)),
            Some(v) => Err(CodeModeError::new(
                ErrorCode::InvalidArguments,
                format!("timeout_ms ({v}) must be within {MIN_TIMEOUT_MS}..={MAX_TIMEOUT_MS}"),
            )),
        }
    }

    pub fn effective_max_calls(&self, requested: Option<u32>) -> Result<u32, CodeModeError> {
        match requested {
            None => Ok(self.max_calls),
            Some(v) if (MIN_MAX_CALLS..=MAX_MAX_CALLS).contains(&v) => Ok(v.min(self.max_calls)),
            Some(v) => Err(CodeModeError::new(
                ErrorCode::InvalidArguments,
                format!("max_calls ({v}) must be within {MIN_MAX_CALLS}..={MAX_MAX_CALLS}"),
            )),
        }
    }

    pub fn effective_max_output_bytes(
        &self,
        requested: Option<usize>,
    ) -> Result<usize, CodeModeError> {
        match requested {
            None => Ok(self.max_output_bytes),
            Some(v) if (MIN_MAX_OUTPUT_BYTES..=MAX_MAX_OUTPUT_BYTES).contains(&v) => {
                Ok(v.min(self.max_output_bytes))
            }
            Some(v) => Err(CodeModeError::new(
                ErrorCode::InvalidArguments,
                format!(
                    "max_output_bytes ({v}) must be within \
                     {MIN_MAX_OUTPUT_BYTES}..={MAX_MAX_OUTPUT_BYTES}"
                ),
            )),
        }
    }
}

/// Stable machine-readable error codes returned by `tool_search`, `tool_execute`, and `call()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidArguments,
    RecursiveCall,
    Forbidden,
    UnknownTool,
    ToolError,
    CallLimitExceeded,
    SearchLimitExceeded,
    LoopLimitExceeded,
    RecursionLimitExceeded,
    StackLimitExceeded,
    MemoryLimitExceeded,
    DepthLimitExceeded,
    CapabilityEscalation,
    BudgetExceeded,
    InvalidSchema,
    SchemaValidationFailed,
    CodeTooLarge,
    Timeout,
    Cancelled,
    ScriptError,
    InternalError,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArguments => "invalid_arguments",
            Self::RecursiveCall => "recursive_call",
            Self::Forbidden => "forbidden",
            Self::UnknownTool => "unknown_tool",
            Self::ToolError => "tool_error",
            Self::CallLimitExceeded => "call_limit_exceeded",
            Self::SearchLimitExceeded => "search_limit_exceeded",
            Self::LoopLimitExceeded => "loop_limit_exceeded",
            Self::RecursionLimitExceeded => "recursion_limit_exceeded",
            Self::StackLimitExceeded => "stack_limit_exceeded",
            Self::MemoryLimitExceeded => "memory_limit_exceeded",
            Self::DepthLimitExceeded => "depth_limit_exceeded",
            Self::CapabilityEscalation => "capability_escalation",
            Self::BudgetExceeded => "budget_exceeded",
            Self::InvalidSchema => "invalid_schema",
            Self::SchemaValidationFailed => "schema_validation_failed",
            Self::CodeTooLarge => "code_too_large",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::ScriptError => "script_error",
            Self::InternalError => "internal_error",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "invalid_arguments" => Some(Self::InvalidArguments),
            "recursive_call" => Some(Self::RecursiveCall),
            "forbidden" => Some(Self::Forbidden),
            "unknown_tool" => Some(Self::UnknownTool),
            "tool_error" => Some(Self::ToolError),
            "call_limit_exceeded" => Some(Self::CallLimitExceeded),
            "search_limit_exceeded" => Some(Self::SearchLimitExceeded),
            "loop_limit_exceeded" => Some(Self::LoopLimitExceeded),
            "recursion_limit_exceeded" => Some(Self::RecursionLimitExceeded),
            "stack_limit_exceeded" => Some(Self::StackLimitExceeded),
            "memory_limit_exceeded" => Some(Self::MemoryLimitExceeded),
            "depth_limit_exceeded" => Some(Self::DepthLimitExceeded),
            "capability_escalation" => Some(Self::CapabilityEscalation),
            "budget_exceeded" => Some(Self::BudgetExceeded),
            "invalid_schema" => Some(Self::InvalidSchema),
            "schema_validation_failed" => Some(Self::SchemaValidationFailed),
            "code_too_large" => Some(Self::CodeTooLarge),
            "timeout" => Some(Self::Timeout),
            "cancelled" => Some(Self::Cancelled),
            "script_error" => Some(Self::ScriptError),
            "internal_error" => Some(Self::InternalError),
            _ => None,
        }
    }

    /// Returns `true` for sandbox budget/lifecycle/security errors that JS `try/catch` must not swallow.
    pub const fn is_uncatchable(self) -> bool {
        matches!(
            self,
            Self::CallLimitExceeded
                | Self::SearchLimitExceeded
                | Self::LoopLimitExceeded
                | Self::RecursionLimitExceeded
                | Self::StackLimitExceeded
                | Self::MemoryLimitExceeded
                | Self::DepthLimitExceeded
                | Self::CapabilityEscalation
                | Self::BudgetExceeded
                | Self::Timeout
                | Self::Cancelled
        )
    }
}

/// Structured error surfaced both inside JS (for catchable tool errors) and on tool failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeModeError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

impl CodeModeError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            tool: None,
        }
    }

    pub fn for_tool(code: ErrorCode, tool: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            tool: Some(tool.into()),
        }
    }

    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self)
            .unwrap_or_else(|_| format!("{}: {}", self.code.as_str(), self.message))
    }
}

impl fmt::Display for CodeModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_json_string())
    }
}

impl std::error::Error for CodeModeError {}

/// Full metadata record for a discoverable tool in the active session registry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    pub door: DoorClass,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    pub parameters: Value,
}

/// Projected tool record returned by `tool_search` and `search(...)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolSearchEntry {
    pub name: String,
    pub description: String,
    pub door: DoorClass,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
}

impl ToolSearchEntry {
    pub fn from_descriptor(desc: ToolDescriptor, include_schema: bool) -> Self {
        Self {
            name: desc.name,
            description: desc.description,
            door: desc.door,
            tags: desc.tags,
            plugin: desc.plugin,
            parameters: include_schema.then_some(desc.parameters),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Arguments for `tool_search` and the in-sandbox `search(filter?)` binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ToolSearchArgs {
    /// Case-insensitive whitespace-tokenized keywords matched across name, description, tags,
    /// plugin, and parameter property names/descriptions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Glob pattern matched against tool name (supports `*`, `?`, `[...]`, `{a,b}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_pattern: Option<String>,
    /// Exact tool names to include.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
    /// Restrict results to tools whose door level is in this list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doors: Option<Vec<DoorClass>>,
    /// Restrict results to tools at or below this door level (`read` < `two_way` < `one_way`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_door: Option<DoorClass>,
    /// Require every listed tag (case-insensitive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Require at least one listed tag (case-insensitive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any_tags: Option<Vec<String>>,
    /// Require `parameters.properties` to define this parameter name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_param: Option<String>,
    /// Optional bounded, read-only JS boolean expression evaluated with `tool` in scope
    /// (zero host bindings), e.g. `tool.door === "read" && tool.tags.includes("fs")`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicate: Option<String>,
    /// Include each tool's JSON Schema `parameters` object (defaults to `true`).
    #[serde(default = "default_true")]
    pub include_schema: bool,
    /// Maximum number of matching tools to return (`1..=100`, defaults to `20`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Number of matching tools to skip for pagination.
    #[serde(default)]
    pub offset: usize,
}

impl Default for ToolSearchArgs {
    fn default() -> Self {
        Self {
            query: None,
            name_pattern: None,
            names: None,
            doors: None,
            max_door: None,
            tags: None,
            any_tags: None,
            has_param: None,
            predicate: None,
            include_schema: true,
            limit: None,
            offset: 0,
        }
    }
}

impl ToolSearchArgs {
    pub fn effective_limit(&self) -> Result<usize, CodeModeError> {
        match self.limit {
            None => Ok(DEFAULT_SEARCH_LIMIT),
            Some(v) if (1..=MAX_SEARCH_LIMIT).contains(&v) => Ok(v),
            Some(v) => Err(CodeModeError::new(
                ErrorCode::InvalidArguments,
                format!("limit ({v}) must be within 1..={MAX_SEARCH_LIMIT}"),
            )),
        }
    }
}

/// Deterministic byte-count metadata attached whenever output is truncated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TruncationMeta {
    pub original_bytes: usize,
    pub returned_bytes: usize,
    pub omitted_bytes: usize,
    pub max_output_bytes: usize,
}

/// Response returned by `tool_search` and `search(...)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolSearchResult {
    pub tools: Vec<ToolSearchEntry>,
    pub total_matches: usize,
    pub total_available: usize,
    pub returned: usize,
    pub offset: usize,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation: Option<TruncationMeta>,
}

/// Arguments for `tool_execute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolExecuteArgs {
    /// JavaScript snippet to run. Supports either a final expression value or top-level `return`.
    pub code: String,
    /// Optional tighter wall-clock timeout in milliseconds (cannot exceed operator config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Optional tighter cap on `call(...)` invocations (cannot exceed operator config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_calls: Option<u32>,
    /// Optional tighter cap on returned JSON bytes (cannot exceed operator config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<usize>,
}

/// Raw execution outcome prior to output-byte bounding.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionOutcome {
    pub result: Value,
    pub calls: u32,
    pub searches: u32,
}

/// Bounded JSON envelope returned by `tool_execute`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolExecuteResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preview: Option<String>,
    pub calls: u32,
    pub searches: u32,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation: Option<TruncationMeta>,
}

fn build_preview(raw: &str, budget: usize) -> (String, usize) {
    if budget == 0 {
        return (String::new(), 0);
    }
    if budget >= raw.len() {
        return (raw.to_string(), raw.len());
    }
    let head_budget = budget / 2;
    let tail_budget = budget - head_budget;
    let head_end = raw.floor_char_boundary(head_budget);
    let tail_start = raw.ceil_char_boundary(raw.len().saturating_sub(tail_budget)).max(head_end);
    let head = &raw[..head_end];
    let tail = &raw[tail_start..];
    let kept = head.len() + tail.len();
    if kept == 0 {
        return (String::new(), 0);
    }
    (format!("{head}...{tail}"), kept)
}

/// Serializes an [`ExecutionOutcome`] into a deterministic, UTF-8-safe JSON string strictly
/// bounded to `max_output_bytes` (including JSON envelope and escaping overhead).
pub fn format_bounded_execute_result(
    outcome: ExecutionOutcome,
    max_output_bytes: usize,
) -> Result<String, String> {
    let cap = max_output_bytes.max(MIN_MAX_OUTPUT_BYTES);
    let raw_result = serde_json::to_string(&outcome.result).map_err(|e| e.to_string())?;
    let original_bytes = raw_result.len();

    let full = ToolExecuteResult {
        ok: true,
        result: Some(outcome.result),
        result_preview: None,
        calls: outcome.calls,
        searches: outcome.searches,
        truncated: false,
        output_bytes: Some(original_bytes),
        truncation: None,
    };
    let full_json = serde_json::to_string(&full).map_err(|e| e.to_string())?;
    if full_json.len() <= cap {
        return Ok(full_json);
    }

    let render = |budget: usize| -> Result<String, String> {
        let (preview, returned_bytes) = build_preview(&raw_result, budget);
        let env = ToolExecuteResult {
            ok: true,
            result: None,
            result_preview: Some(preview),
            calls: outcome.calls,
            searches: outcome.searches,
            truncated: true,
            output_bytes: None,
            truncation: Some(TruncationMeta {
                original_bytes,
                returned_bytes,
                omitted_bytes: original_bytes.saturating_sub(returned_bytes),
                max_output_bytes: cap,
            }),
        };
        serde_json::to_string(&env).map_err(|e| e.to_string())
    };

    let mut lo = 0usize;
    let mut hi = original_bytes.min(cap);
    let mut best = render(0)?;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let candidate = render(mid)?;
        if candidate.len() <= cap {
            best = candidate;
            if mid == hi {
                break;
            }
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    Ok(best)
}

/// Serializes a [`ToolSearchResult`] strictly within `max_output_bytes` by deterministically
/// dropping trailing tool entries when needed and recording [`TruncationMeta`] over `tools` bytes.
pub fn format_bounded_search_result(
    mut result: ToolSearchResult,
    max_output_bytes: usize,
) -> Result<String, String> {
    let cap = max_output_bytes.max(MIN_MAX_OUTPUT_BYTES);
    let full_json = serde_json::to_string(&result).map_err(|e| e.to_string())?;
    if full_json.len() <= cap {
        return Ok(full_json);
    }
    let original_bytes = serde_json::to_string(&result.tools)
        .map_err(|e| e.to_string())?
        .len();
    result.truncated = true;
    result.has_more = true;
    loop {
        result.returned = result.tools.len();
        let returned_bytes = serde_json::to_string(&result.tools)
            .map_err(|e| e.to_string())?
            .len();
        result.truncation = Some(TruncationMeta {
            original_bytes,
            returned_bytes,
            omitted_bytes: original_bytes.saturating_sub(returned_bytes),
            max_output_bytes: cap,
        });
        let encoded = serde_json::to_string(&result).map_err(|e| e.to_string())?;
        if encoded.len() <= cap || result.tools.is_empty() {
            return Ok(encoded);
        }
        result.tools.pop();
    }
}

fn require_contract_specs(names: &[&str]) -> Vec<MethodSpec> {
    let contracts = core_contract_methods();
    names
        .iter()
        .map(|name| {
            find_contract_method(&contracts, name)
                .cloned()
                .unwrap_or_else(|| panic!("missing host contract MethodSpec for '{name}'"))
        })
        .collect()
}

/// RPC methods exposed by the `impromptu-codemode` OOP plugin binary.
pub fn codemode_plugin_methods() -> Vec<MethodSpec> {
    require_contract_specs(&[
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ])
}

/// Host RPC methods invoked by `impromptu-codemode` under `Capability::ToolsInvoke`.
pub fn codemode_host_methods() -> Vec<MethodSpec> {
    require_contract_specs(&[METHOD_TOOLS_LIST, METHOD_TOOLS_CALL])
}

/// Deduplicated union of plugin-exposed and host-consumed [`MethodSpec`]s.
pub fn methods() -> Vec<MethodSpec> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for spec in codemode_plugin_methods()
        .into_iter()
        .chain(codemode_host_methods())
    {
        if seen.insert(spec.method.clone()) {
            out.push(spec);
        }
    }
    out
}
