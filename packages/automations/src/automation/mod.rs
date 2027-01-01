//! Store-backed `Automation` and `AutomationRun` persistence, push-based trigger daemon,
//! `automation.*` tools/RPCs, [`CommandHandler`] wiring, and CLI (`specs/automations.md` §§3–5).
//!
//! `Callable` wire types live locally in [`callable`] so `impromptu_automations` depends strictly on
//! `impromptu_core` with zero sibling package edges (`specs/automations.md` §6).

pub mod callable;
pub mod cli;
pub mod dispatch;
pub mod store;
pub mod tools;
pub mod types;

pub use callable::{
    attach_trusted_call_context, debit_usage, extract_trusted_call_envelope, narrow_allowed_tools,
    settle_child_budget, validate_output_schema, validate_output_value, when_verdict_schema,
    AgentInvokeSpec, BudgetReservation, BudgetUsage, CallContext, CallError, CallErrorCode,
    CallResult, CallStatus, CallTraceEntry, Callable, CallableDispatchRequest, CallableDispatcher,
    CallableKind, PeerCallableDispatcher, ProgramSpec, RunBudgetLedger, TrustedCallEnvelope,
    WhenDecision, WhenVerdict, DEFAULT_CALL_DEPTH, DEFAULT_CALL_TIMEOUT_S,
    DEFAULT_MAX_LEDGER_RUNS, MAX_CALL_DEPTH, MAX_CALL_ID_LEN, MAX_CALL_TIMEOUT_S,
    MAX_NEXT_CHECK_AFTER_S, MAX_OUTPUT_SCHEMA_BYTES, MAX_OUTPUT_SCHEMA_DEPTH, MAX_TOOL_NAME_LEN,
    MIN_CALL_TIMEOUT_S, TOOL_AGENT_INVOKE, TOOL_CALLABLE_RUN_PROGRAM, TRUSTED_CALL_CONTEXT_KEY,
};
pub use cli::{
    run_automation_cli, run_automation_cli_with_host, run_automation_cli_with_runtime,
};
pub use dispatch::{
    is_automation_store_event, matches_git_commit, matches_store_event, matches_webhook,
    next_cron_wake_ms, resolve_automation_dedup_key, AutomationSignal, DispatchOutcome, GateReason,
    GitCommitSignal, WebhookSignal,
};
pub use store::{
    store_create_automation, store_delete_automation, store_get_automation,
    store_list_automation_runs, store_list_automations, store_pause_automation,
    store_resume_automation, store_update_automation,
};
pub use tools::{
    automation_rpc_methods, automation_tool_funcs, register_automation_command_handlers,
    register_automation_rpcs,
};
pub use types::{
    automation_node_id, automation_run_node_id, automation_run_owner_tag, automation_run_tags,
    automation_tags, new_automation_id, new_run_id, parse_automation_node_id,
    register_automation_graph_schemas, validate_automation_id, validate_automation_title,
    Automation, AutomationCreateReq, AutomationDeleteReq, AutomationDeleteRes, AutomationGetReq,
    AutomationGetRes, AutomationListItem, AutomationListReq, AutomationListRes, AutomationPauseReq,
    AutomationResumeReq, AutomationRun, AutomationRunEdge, AutomationRunNowReq,
    AutomationRunNowRes, AutomationRunsReq, AutomationRunsRes, AutomationSource,
    AutomationSourceKind, AutomationStatus, AutomationStatusFilter, AutomationUpdateReq,
    AutomationVersionedRes, Guardrails,
};

use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{AgentCommandError, CommitError, PERMISSION_DENIED_PREFIX};
use serde_json::Value;
use std::fmt;

/// Rewrites derived internally-tagged `"const"` string discriminators into `type: "string"` +
/// single-value `"enum": [tag]` and `"oneOf"` into `"anyOf"` so tool schemas stay compatible with
/// OpenAPI 3.0 and strict LLM function-declaration validators while preserving `default`/`example`
/// subtrees and any non-string `const` values untouched.
pub(crate) fn normalize_tagged_enum_schema(schema: &mut schemars::Schema) {
    fn rewrite(val: &mut Value) {
        let Some(obj) = val.as_object_mut() else {
            return;
        };
        if let Some(tag) = obj.get("const").and_then(Value::as_str).map(str::to_owned) {
            obj.remove("const");
            obj.entry("type")
                .or_insert_with(|| Value::String("string".into()));
            obj.insert("enum".into(), serde_json::json!([tag]));
        }
        if let Some(variants) = obj.remove("oneOf") {
            obj.entry("anyOf").or_insert(variants);
        }
        for (key, child) in obj.iter_mut() {
            if matches!(key.as_str(), "default" | "example") {
                continue;
            }
            if key == "properties" {
                if let Value::Object(props) = child {
                    props.values_mut().for_each(rewrite);
                }
                continue;
            }
            match child {
                Value::Object(_) => rewrite(child),
                Value::Array(arr) => arr.iter_mut().for_each(rewrite),
                _ => {}
            }
        }
    }
    if let Some(obj) = schema.as_object_mut() {
        let mut val = Value::Object(std::mem::take(obj));
        rewrite(&mut val);
        if let Value::Object(next) = val {
            *obj = next;
        }
    }
}

/// Canonical `NodeKind` tag for persistent automation rules.
pub const AUTOMATION_KIND: &str = "automation";
/// Canonical node ID prefix for automation rules (`automation:<tenant_id>:<id>`).
pub const AUTOMATION_ID_PREFIX: &str = "automation:";
/// Canonical `NodeKind` tag for immutable automation evaluation/run audit records.
pub const AUTOMATION_RUN_KIND: &str = "automation_run";
/// Canonical node ID prefix for automation run records (`automation_run:<automation_id>:<run_id>`).
pub const AUTOMATION_RUN_ID_PREFIX: &str = "automation_run:";
/// Canonical `EdgeKind` linking `automation -> automation_run`.
pub const AUTOMATION_RUN_EDGE_KIND: &str = "automation.run";
/// Projected tag added when `guardrails.one_shot == true`.
pub const AUTOMATION_ONE_SHOT_TAG: &str = "one_shot";

/// Durable alert event emitted when `max_consecutive_failures` auto-pauses an automation.
pub const EVENT_CRON_AUTOMATION_ALERT: &str = "cron.automation_alert";
/// Canonical in-band Store event kind for `store.emit(topic, payload)`.
pub const EVENT_STORE_EMIT: &str = "store.emit";

/// Tool names matching `specs/automations.md` §5.1 and `packages/automations/plugin.toml`.
pub const TOOL_AUTOMATION_CREATE: &str = "automation.create";
pub const TOOL_AUTOMATION_LIST: &str = "automation.list";
pub const TOOL_AUTOMATION_GET: &str = "automation.get";
pub const TOOL_AUTOMATION_UPDATE: &str = "automation.update";
pub const TOOL_AUTOMATION_PAUSE: &str = "automation.pause";
pub const TOOL_AUTOMATION_RESUME: &str = "automation.resume";
pub const TOOL_AUTOMATION_DELETE: &str = "automation.delete";
pub const TOOL_AUTOMATION_RUN_NOW: &str = "automation.run_now";

/// Typed `cron/automation_*` RPC method names served by `impromptu-cron`.
pub const RPC_AUTOMATION_CREATE: &str = "cron/automation_create";
pub const RPC_AUTOMATION_LIST: &str = "cron/automation_list";
pub const RPC_AUTOMATION_GET: &str = "cron/automation_get";
pub const RPC_AUTOMATION_UPDATE: &str = "cron/automation_update";
pub const RPC_AUTOMATION_PAUSE: &str = "cron/automation_pause";
pub const RPC_AUTOMATION_RESUME: &str = "cron/automation_resume";
pub const RPC_AUTOMATION_DELETE: &str = "cron/automation_delete";
pub const RPC_AUTOMATION_RUN_NOW: &str = "cron/automation_run_now";
pub const RPC_AUTOMATION_RUNS: &str = "cron/automation_runs";

/// Maximum title length in Unicode scalar values (`specs/automations.md` §3.1).
pub const MAX_AUTOMATION_TITLE_CHARS: usize = 160;
/// Maximum `source.hint` length in Unicode scalar values for `conversation` rules
/// (`specs/automations.md` §3.2).
pub const MAX_CONVERSATION_HINT_CHARS: usize = 240;
/// Default `automation.list` page size.
pub const DEFAULT_LIST_LIMIT: usize = 50;
/// Maximum `automation.list` page size.
pub const MAX_LIST_LIMIT: usize = 200;
/// Default `automation.get` / `runs` limit.
pub const DEFAULT_RUNS_LIMIT: usize = 20;
/// Maximum `automation.get` / `runs` limit.
pub const MAX_RUNS_LIMIT: usize = 200;
/// Default `guardrails.max_fires_per_hour`.
pub const DEFAULT_MAX_FIRES_PER_HOUR: u32 = 60;
/// Default `guardrails.max_consecutive_failures`.
pub const DEFAULT_MAX_CONSECUTIVE_FAILURES: u32 = 3;
/// Bounded cross-automation hop chain cap (`A -> B -> C ...`).
pub const MAX_ORIGIN_CHAIN_LEN: usize = 8;
/// Sliding window duration for `max_fires_per_hour` in milliseconds.
pub const ONE_HOUR_MS: i64 = 3_600_000;

/// Closed error classification for automation CRUD, dispatch, and RPC/tool handlers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutomationError {
    InvalidArguments(String),
    NotFound(String),
    Conflict(String),
    Forbidden(String),
    CapabilityEscalation(CallError),
    InvokerUnavailable(String),
    StoreUnavailable(String),
    Internal(String),
}

impl AutomationError {
    pub const fn code_str(&self) -> &'static str {
        match self {
            Self::InvalidArguments(_) => "invalid_arguments",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::Forbidden(_) => "forbidden",
            Self::CapabilityEscalation(_) => "capability_escalation",
            Self::InvokerUnavailable(_) => "invoker_unavailable",
            Self::StoreUnavailable(_) => "store_unavailable",
            Self::Internal(_) => "internal_error",
        }
    }

    pub fn from_store_msg(msg: String) -> Self {
        if msg.starts_with(PERMISSION_DENIED_PREFIX) {
            Self::Forbidden(msg)
        } else if msg.starts_with("CAS conflict") {
            Self::Conflict(msg)
        } else {
            Self::Internal(msg)
        }
    }

    pub fn from_commit_error(err: CommitError) -> Self {
        match err {
            CommitError::PreconditionFailed(msg) | CommitError::IdempotencyConflict(msg) => {
                Self::Conflict(msg)
            }
            CommitError::PermissionDenied(msg) => Self::Forbidden(msg),
            other => Self::Internal(other.to_string()),
        }
    }

    pub fn to_rpc_error(&self) -> RpcError {
        let code = match self {
            Self::InvalidArguments(_) => RpcErrorCode::InvalidParams,
            Self::NotFound(_) => RpcErrorCode::NotFound,
            Self::Conflict(_) => RpcErrorCode::PreconditionFailed,
            Self::Forbidden(_) | Self::CapabilityEscalation(_) => RpcErrorCode::Forbidden,
            Self::InvokerUnavailable(_) => RpcErrorCode::Upstream,
            Self::StoreUnavailable(_) | Self::Internal(_) => RpcErrorCode::InternalError,
        };
        RpcError::new(code, self.to_string())
    }

    pub fn to_command_error(&self) -> AgentCommandError {
        let retryable = matches!(self, Self::Conflict(_) | Self::StoreUnavailable(_));
        AgentCommandError::new(self.code_str(), self.to_string())
            .with_retryable(retryable)
            .bounded()
    }
}

impl From<CallError> for AutomationError {
    fn from(err: CallError) -> Self {
        match err.code {
            CallErrorCode::CapabilityEscalation => Self::CapabilityEscalation(err),
            CallErrorCode::Forbidden => Self::Forbidden(err.message),
            CallErrorCode::InvokerUnavailable => Self::InvokerUnavailable(err.message),
            CallErrorCode::InvalidArguments
            | CallErrorCode::InvalidSchema
            | CallErrorCode::SchemaValidationFailed
            | CallErrorCode::DepthLimitExceeded
            | CallErrorCode::BudgetExceeded => Self::InvalidArguments(err.message),
            CallErrorCode::Timeout
            | CallErrorCode::Cancelled
            | CallErrorCode::ExecutionFailed => Self::Internal(err.message),
        }
    }
}

impl fmt::Display for AutomationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArguments(m) => f.write_str(m),
            Self::NotFound(m) => f.write_str(m),
            Self::Conflict(m) => write!(f, "409 Conflict: {m}"),
            Self::Forbidden(m) => f.write_str(m),
            Self::CapabilityEscalation(e) => f.write_str(&e.message),
            Self::InvokerUnavailable(m) => f.write_str(m),
            Self::StoreUnavailable(m) => f.write_str(m),
            Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for AutomationError {}

#[cfg(test)]
mod schema_transform_tests {
    use super::normalize_tagged_enum_schema;
    use serde_json::json;

    #[test]
    fn normalize_preserves_default_example_and_non_string_const() {
        let mut schema = schemars::Schema::try_from(json!({
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "kind": { "const": "cron" },
                        "version": { "type": "integer", "const": 2 },
                        "note": {
                            "type": "object",
                            "default": { "const": "literal-default", "oneOf": [1] },
                            "example": { "const": "literal-example", "oneOf": [2] }
                        }
                    }
                }
            ]
        }))
        .expect("valid schema");

        normalize_tagged_enum_schema(&mut schema);
        let out = serde_json::to_value(&schema).expect("serialize");

        assert!(out.get("oneOf").is_none());
        let props = &out["anyOf"][0]["properties"];
        assert_eq!(props["kind"], json!({ "type": "string", "enum": ["cron"] }));
        assert_eq!(props["version"], json!({ "type": "integer", "const": 2 }));
        assert_eq!(
            props["note"]["default"],
            json!({ "const": "literal-default", "oneOf": [1] })
        );
        assert_eq!(
            props["note"]["example"],
            json!({ "const": "literal-example", "oneOf": [2] })
        );
    }
}
