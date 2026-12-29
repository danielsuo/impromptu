//! Pure single-agent model invocation, message, streaming, and token-job wire types.

use crate::plugin::lifecycle::{
    ConfigReloadParams, ConfigReloadResult, EventParams, HelloParams, HelloReply, PingResult,
    ShutdownParams, StateGetParams, StateGetResult, ToolCallParams, ToolsListParams,
    ToolsListResult,
};
use crate::plugin::{
    EmitMsg, RuntimeBridge, METHOD_AGENT_PING, METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_STATE_GET, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use crate::rpc::{validate_hello_methods_against, MethodSpec, RpcError, RpcErrorCode};
use crate::tool::{
    check_shared_turn_tool_call_in_ctx, cross_store_read_one_way_reason,
    cross_store_read_source_from_value, current_tool_auth_context,
    filter_shared_turn_tool_names_for_specs, is_cross_store_one_way_confirmed,
    scope_tool_auth_context, scope_tool_auth_context_sync, sort_tool_specs, ContextToolExt,
    FuncToolExt, ToolAuthState, ToolCallAuthGate, ToolOutputDirective, ToolParts, TrustedConfig,
    POLICY_TAINT_STATE_KEY,
};
use crate::{state_get, Context, Event, Func, Input, Output, RefFut, StateFn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelReply {
    pub thought: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    pub calls: Vec<ToolCall>,
    pub ms: u64,
    pub ttft_ms: Option<u64>,
    #[serde(flatten, default, skip_serializing_if = "Map::is_empty")]
    pub meta: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolResult {
    pub id: String,
    pub name: String,
    pub output: Result<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text { text: String },
    InlineData { mime_type: String, data_base64: String },
    FileUri { mime_type: String, uri: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Message {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub thought: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<ToolCall>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<ToolResult>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
}

impl Message {
    pub fn user(c: impl Into<String>) -> Self { Self { role: "user".into(), content: c.into(), ..Default::default() } }
    pub fn assistant(c: impl Into<String>) -> Self { Self { role: "model".into(), content: c.into(), ..Default::default() } }
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        let m = model.into();
        let trimmed = m.trim();
        self.model = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "text", rename_all = "snake_case")]
pub enum StreamChunk { Thought(String), Text(String) }

impl StreamChunk {
    pub fn is_empty(&self) -> bool { match self { Self::Thought(s) | Self::Text(s) => s.is_empty() } }
}

pub type ChunkSink<'a> = &'a mut (dyn FnMut(StreamChunk) + Send);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamDeadline { pub total: Option<Duration>, pub idle: Option<Duration> }

impl StreamDeadline {
    pub const fn from_secs(total_secs: u64, idle_secs: u64) -> Self {
        Self {
            total: if total_secs == 0 { None } else { Some(Duration::from_secs(total_secs)) },
            idle: if idle_secs == 0 { None } else { Some(Duration::from_secs(idle_secs)) },
        }
    }
}

#[derive(Debug, Default)]
pub struct StreamActivity { notify: tokio::sync::Notify }

impl StreamActivity {
    pub fn touch(&self) { self.notify.notify_one(); }
}

const STREAM_TOTAL_TIMEOUT_PREFIX: &str = "model response deadline exceeded after ";
const STREAM_IDLE_TIMEOUT_PREFIX: &str = "model stream idle timeout after ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamDeadlineError { Total(Duration), Idle(Duration) }

impl StreamDeadlineError {
    pub fn is_timeout_message(msg: &str) -> bool {
        msg.contains(STREAM_TOTAL_TIMEOUT_PREFIX) || msg.contains(STREAM_IDLE_TIMEOUT_PREFIX)
    }
    pub fn format_structured(self) -> String { format!("{} {self}", Self::structured_prefix()) }
    pub fn structured_prefix() -> &'static str { "[model_error status=408 error_kind=timeout retryable=true]" }
}

fn format_deadline_duration(d: Duration) -> String {
    if d.subsec_millis() == 0 && d.as_secs() > 0 { format!("{}s", d.as_secs()) } else { format!("{}ms", d.as_millis()) }
}

impl fmt::Display for StreamDeadlineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Total(d) => write!(f, "{STREAM_TOTAL_TIMEOUT_PREFIX}{}", format_deadline_duration(d)),
            Self::Idle(d) => write!(f, "{STREAM_IDLE_TIMEOUT_PREFIX}{} with no non-empty chunks", format_deadline_duration(d)),
        }
    }
}

impl std::error::Error for StreamDeadlineError {}

async fn wait_stream_idle(idle: Duration, activity: &StreamActivity) {
    let Some(first_deadline) = tokio::time::Instant::now().checked_add(idle) else {
        return std::future::pending().await;
    };
    let sleep = tokio::time::sleep_until(first_deadline);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            biased;
            () = activity.notify.notified() => {
                let Some(next) = tokio::time::Instant::now().checked_add(idle) else {
                    return std::future::pending().await;
                };
                sleep.as_mut().reset(next);
            }
            () = &mut sleep => return,
        }
    }
}

pub async fn run_with_stream_deadline<T, F>(
    deadline: StreamDeadline,
    activity: &StreamActivity,
    fut: F,
) -> Result<T, StreamDeadlineError>
where
    F: Future<Output = T>,
{
    let total_fut = async {
        match deadline.total {
            Some(d) => { tokio::time::sleep(d).await; d }
            None => std::future::pending().await,
        }
    };
    let idle_fut = async {
        match deadline.idle {
            Some(d) => { wait_stream_idle(d, activity).await; d }
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        out = fut => Ok(out),
        d = total_fut => Err(StreamDeadlineError::Total(d)),
        d = idle_fut => Err(StreamDeadlineError::Idle(d)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort { Low, Medium, High }

impl ReasoningEffort {
    pub const fn as_str(self) -> &'static str {
        match self { Self::Low => "low", Self::Medium => "medium", Self::High => "high" }
    }
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low), "medium" => Ok(Self::Medium), "high" => Ok(Self::High),
            other => Err(format!("invalid reasoning effort '{other}'; expected low, medium, or high")),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenJob {
    Scouting, Coding, Review, Verify, Triage, Memory, Interactive,
    #[default]
    Other,
}

impl TokenJob {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scouting => "scouting", Self::Coding => "coding", Self::Review => "review",
            Self::Verify => "verify", Self::Triage => "triage", Self::Memory => "memory",
            Self::Interactive => "interactive", Self::Other => "other",
        }
    }
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "scouting" => Ok(Self::Scouting), "coding" => Ok(Self::Coding), "review" => Ok(Self::Review),
            "verify" => Ok(Self::Verify), "triage" => Ok(Self::Triage), "memory" => Ok(Self::Memory),
            "interactive" => Ok(Self::Interactive), "other" => Ok(Self::Other),
            other => Err(format!(
                "invalid token_job '{other}'; expected scouting, coding, review, verify, triage, memory, interactive, or other"
            )),
        }
    }
    pub fn infer_from_role(role: Option<&str>) -> Self {
        let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) else { return Self::Other; };
        let low = r.to_ascii_lowercase();
        if low.contains("scout") || low.contains("explor") || low.contains("research") { Self::Scouting }
        else if low.contains("review") || low.contains("audit") { Self::Review }
        else if low.contains("verify") || low.contains("test") { Self::Verify }
        else if low.contains("triage") || low.contains("lead") || low.contains("coord") { Self::Triage }
        else if low.contains("memory") || low.contains("dream") || low.contains("compact") || low.contains("knowledge") { Self::Memory }
        else if low.contains("chat") || low.contains("interactiv") || low == "cos" { Self::Interactive }
        else if low.contains("worker") || low.contains("code") || low.contains("coder") || low.contains("dev") { Self::Coding }
        else { Self::Other }
    }
    pub fn infer_from_role_or_agent(role: Option<&str>, agent_id: Option<&str>) -> Self {
        let by_role = Self::infer_from_role(role);
        if by_role != Self::Other { by_role } else { Self::infer_from_role(agent_id) }
    }
}

/// Shared mutable active-model override slot for runtime model failover.
#[derive(Debug, Clone, Default)]
pub struct ActiveModelSlot(Arc<std::sync::RwLock<Option<String>>>);

impl ActiveModelSlot {
    pub fn new(initial: Option<String>) -> Self {
        Self(Arc::new(std::sync::RwLock::new(initial.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))))
    }
    pub fn get(&self) -> Option<String> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone().filter(|s| !s.is_empty())
    }
    pub fn set(&self, model: Option<String>) {
        let norm = model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = norm;
    }
}

/// Pure single-attempt model completion contract (`RefFut`-backed, zero `async_trait`).
pub trait Model: Send + Sync {
    fn complete<'a>(&'a self, messages: &'a [Message], tools: &'a [Value], on_chunk: ChunkSink<'a>) -> RefFut<'a, Result<ModelReply, String>>;

    fn complete_cancellable<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        Box::pin(async move {
            if cancel.is_cancelled() { return Err("cancelled".into()); }
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err("cancelled".into()),
                res = self.complete(messages, tools, on_chunk) => res,
            }
        })
    }

    fn complete_with_effort<'a>(
        &'a self,
        messages: &'a [Message],
        tools: &'a [Value],
        effort: Option<ReasoningEffort>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        let _ = effort;
        self.complete_cancellable(messages, tools, cancel, on_chunk)
    }

    fn model_id(&self) -> Option<String> { None }
    fn active_model_slot(&self) -> Option<ActiveModelSlot> { None }
    fn fork(&self) -> Option<Arc<dyn Model>> { None }
    fn as_any(&self) -> Option<&dyn std::any::Any> { None }
}

/// Canonical streaming RPC method name for model completion.
pub const METHOD_MODEL_COMPLETE: &str = "model/complete";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelCompleteParams {
    pub model: String,
    #[schemars(with = "Vec<Value>")]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_specs: Vec<Value>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ModelCompleteResult {
    #[schemars(with = "Value")]
    pub reply: ModelReply,
}

/// Encodes a failed model completion (`error` + optional partial `ModelReply` carrying usage/meta)
/// into a standard [`RpcError`].
pub fn model_error_to_rpc(error: impl Into<String>, reply: Option<ModelReply>) -> RpcError {
    let msg = error.into();
    match reply {
        Some(r) => RpcError::with_data(RpcErrorCode::Upstream, msg, json!({ "reply": r })),
        None => RpcError::new(RpcErrorCode::Upstream, msg),
    }
}

/// Extracts `(message, Option<ModelReply>)` from an [`RpcError`] returned by `model/complete`.
pub fn rpc_error_to_model(err: RpcError) -> (String, Option<ModelReply>) {
    let reply = err
        .data
        .as_ref()
        .and_then(|d| d.get("reply"))
        .and_then(|r| serde_json::from_value::<ModelReply>(r.clone()).ok());
    (err.message, reply)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelErrorKind {
    InvalidConfig,
    RateLimited,
    Permanent,
    Transient,
    #[default]
    Upstream,
}

/// Typed `model/complete` error contract replacing provider string-prefix hacks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ModelRpcError {
    pub kind: ModelErrorKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub reply: Option<ModelReply>,
}

impl ModelRpcError {
    pub fn upstream(message: impl Into<String>) -> Self {
        Self { kind: ModelErrorKind::Upstream, message: message.into(), ..Default::default() }
    }

    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self { kind: ModelErrorKind::InvalidConfig, message: message.into(), ..Default::default() }
    }

    pub fn rate_limited(message: impl Into<String>, retry_after_ms: Option<i64>) -> Self {
        Self {
            kind: ModelErrorKind::RateLimited,
            message: message.into(),
            http_status: Some(429),
            retry_after_ms,
            ..Default::default()
        }
    }

    pub fn permanent(message: impl Into<String>, http_status: Option<u16>) -> Self {
        Self {
            kind: ModelErrorKind::Permanent,
            message: message.into(),
            http_status,
            ..Default::default()
        }
    }

    pub fn with_reply(mut self, reply: Option<ModelReply>) -> Self {
        self.reply = reply;
        self
    }

    pub fn into_rpc_error(self) -> RpcError {
        let code = match self.kind {
            ModelErrorKind::InvalidConfig => RpcErrorCode::InvalidParams,
            _ => RpcErrorCode::Upstream,
        };
        let msg = self.message.clone();
        let mut data = Map::new();
        if let Some(ref r) = self.reply {
            if let Ok(rv) = serde_json::to_value(r) {
                data.insert("reply".into(), rv);
            }
        }
        if let Ok(mv) = serde_json::to_value(&self) {
            data.insert("model_error".into(), mv);
        }
        RpcError::with_data(code, msg, Value::Object(data))
    }

    pub fn from_rpc_error(err: RpcError) -> Self {
        if let Some(mut me) = err
            .data
            .as_ref()
            .and_then(|d| d.get("model_error"))
            .and_then(|v| serde_json::from_value::<ModelRpcError>(v.clone()).ok())
        {
            if me.message.is_empty() {
                me.message = err.message;
            }
            if me.reply.is_none() {
                me.reply = err
                    .data
                    .as_ref()
                    .and_then(|d| d.get("reply"))
                    .and_then(|r| serde_json::from_value::<ModelReply>(r.clone()).ok());
            }
            return me;
        }
        let kind = if err.code == RpcErrorCode::InvalidParams.code() {
            ModelErrorKind::InvalidConfig
        } else {
            ModelErrorKind::Upstream
        };
        let (message, reply) = rpc_error_to_model(err);
        Self { kind, message, reply, ..Default::default() }
    }
}

/// Canonical active [`Model`] wrapper stored in `Context::extensions` and `Output::extensions`.
#[derive(Clone)]
pub struct ModelSlot(pub Arc<dyn Model>);

/// Read-only snapshot of the active turn's transcript and visible tool specs mirrored in
/// `Context::extensions` so `core`-only plugins can inspect them without depending on the turn
/// crate.
#[derive(Debug, Clone, Default)]
pub struct TurnTranscriptSnapshot {
    pub messages: Arc<Vec<Message>>,
    pub tool_specs: Arc<Vec<Value>>,
}

/// Parameters suspending an active turn step in memory until a matching event or timer wakes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TurnPark {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_after_ms: Option<u64>,
    /// Optional stagger delay in ms applied after waking on any pattern in [`Self::jitter_on`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter_ms: Option<u64>,
    /// Event patterns (e.g. shared broadcast wakes) that trigger [`Self::jitter_ms`] before retry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jitter_on: Vec<String>,
}

impl TurnPark {
    pub fn new<I, S>(reason: impl Into<String>, wake_on: I, wake_after_ms: Option<u64>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut deduped = Vec::new();
        for w in wake_on {
            let s = w.into();
            let t = s.trim();
            if !t.is_empty() && !deduped.iter().any(|x| x == t) {
                deduped.push(t.to_string());
            }
        }
        Self {
            reason: reason.into(),
            wake_on: deduped,
            wake_after_ms,
            jitter_ms: None,
            jitter_on: Vec::new(),
        }
    }

    pub fn with_jitter<I, S>(mut self, jitter_ms: u64, jitter_on: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.jitter_ms = (jitter_ms > 0).then_some(jitter_ms);
        let mut deduped = Vec::new();
        for p in jitter_on {
            let s = p.into();
            let t = s.trim();
            if !t.is_empty() && !deduped.iter().any(|x| x == t) {
                deduped.push(t.to_string());
            }
        }
        self.jitter_on = deduped;
        self
    }

    pub fn merge(lhs: &Self, rhs: &Self) -> Self {
        let reason = if !lhs.reason.trim().is_empty() {
            lhs.reason.clone()
        } else {
            rhs.reason.clone()
        };
        let mut wake_on = lhs.wake_on.clone();
        for w in &rhs.wake_on {
            if !w.trim().is_empty() && !wake_on.contains(w) {
                wake_on.push(w.clone());
            }
        }
        let wake_after_ms = match (lhs.wake_after_ms, rhs.wake_after_ms) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let jitter_ms = match (lhs.jitter_ms, rhs.jitter_ms) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let mut jitter_on = lhs.jitter_on.clone();
        for p in &rhs.jitter_on {
            if !p.trim().is_empty() && !jitter_on.contains(p) {
                jitter_on.push(p.clone());
            }
        }
        Self { reason, wake_on, wake_after_ms, jitter_ms, jitter_on }
    }
}

/// Generic domain-free step recovery directive returned by policy `Func`s on `model.call`,
/// `model.error`, `tool.error`, and `turn.error`.
///
/// Composes with strict precedence `Fail > Park > Retry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum StepDecision {
    Retry {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_ms: Option<u64>,
    },
    Park(TurnPark),
    Fail {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

impl StepDecision {
    pub fn retry(after_ms: Option<u64>) -> Self {
        Self::Retry { after_ms }
    }

    pub fn park(park: TurnPark) -> Self {
        Self::Park(park)
    }

    pub fn fail(reason: Option<String>) -> Self {
        Self::Fail {
            reason: reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty()),
        }
    }

    pub fn merge(lhs: &Self, rhs: &Self) -> Self {
        match (lhs, rhs) {
            (Self::Fail { reason: a }, Self::Fail { reason: b }) => Self::Fail {
                reason: a
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| b.clone().filter(|s| !s.trim().is_empty())),
            },
            (f @ Self::Fail { .. }, _) | (_, f @ Self::Fail { .. }) => f.clone(),
            (Self::Park(a), Self::Park(b)) => Self::Park(TurnPark::merge(a, b)),
            (p @ Self::Park(_), _) | (_, p @ Self::Park(_)) => p.clone(),
            (Self::Retry { after_ms: a }, Self::Retry { after_ms: b }) => Self::Retry {
                after_ms: match (*a, *b) {
                    (Some(x), Some(y)) => Some(x.max(y)),
                    (x, y) => x.or(y),
                },
            },
        }
    }

    pub fn merge_opt(lhs: Option<&Self>, rhs: Option<&Self>) -> Option<Self> {
        match (lhs, rhs) {
            (Some(a), Some(b)) => Some(Self::merge(a, b)),
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

mod arc_vec_serde {
    use super::Message;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(v: &Arc<Vec<Message>>, s: S) -> Result<S::Ok, S::Error> {
        v.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Arc<Vec<Message>>, D::Error> {
        Vec::<Message>::deserialize(d).map(Arc::new)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StatePatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub append_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepend_system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_tools: Option<Vec<String>>,
    /// Sets turn taint monotonically (`Some(true)` clamps to `Read`; `Some(false)` cannot untaint).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Vec<Value>>")]
    pub replace_messages: Option<Vec<Message>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub append_messages: Vec<Message>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_state_patch: BTreeMap<String, Value>,
}

fn join_trimmed_prompt(first: Option<&str>, second: Option<&str>) -> Option<String> {
    let a = first.map(str::trim).filter(|s| !s.is_empty());
    let b = second.map(str::trim).filter(|s| !s.is_empty());
    match (a, b) {
        (Some(x), Some(y)) => Some(format!("{x}\n{y}")),
        (Some(x), None) => Some(x.to_string()),
        (None, Some(y)) => Some(y.to_string()),
        (None, None) => None,
    }
}

impl StatePatch {
    /// Compose two sequential [`StatePatch`] values so applying `self.merge(rhs)` is equivalent to
    /// applying `self` followed by `rhs` via [`TurnState::apply_patch`].
    pub fn merge(&self, rhs: &Self) -> Self {
        let tainted = if self.tainted == Some(true) || rhs.tainted == Some(true) {
            Some(true)
        } else {
            rhs.tainted.or(self.tainted)
        };
        // `self` prepends A (`A\nS`), then `rhs` prepends B (`B\nA\nS`).
        let prepend_system =
            join_trimmed_prompt(rhs.prepend_system.as_deref(), self.prepend_system.as_deref());
        // `self` appends A (`S\nA`), then `rhs` appends B (`S\nA\nB`).
        let append_system =
            join_trimmed_prompt(self.append_system.as_deref(), rhs.append_system.as_deref());
        let allow_tools = match (&self.allow_tools, &rhs.allow_tools) {
            (Some(a), Some(b)) => {
                Some(a.iter().filter(|x| b.iter().any(|y| y == *x)).cloned().collect())
            }
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let deny_tools = match (&self.deny_tools, &rhs.deny_tools) {
            (Some(a), Some(b)) => {
                let mut u = a.clone();
                for x in b {
                    if !u.iter().any(|y| y == x) {
                        u.push(x.clone());
                    }
                }
                Some(u)
            }
            (Some(a), None) => Some(a.clone()),
            (None, Some(b)) => Some(b.clone()),
            (None, None) => None,
        };
        let (replace_messages, append_messages) = match &rhs.replace_messages {
            Some(rm) => (Some(rm.clone()), rhs.append_messages.clone()),
            None => {
                let mut app =
                    Vec::with_capacity(self.append_messages.len() + rhs.append_messages.len());
                app.extend(self.append_messages.iter().cloned());
                app.extend(rhs.append_messages.iter().cloned());
                (self.replace_messages.clone(), app)
            }
        };
        let mut plugin_state_patch = self.plugin_state_patch.clone();
        plugin_state_patch.extend(rhs.plugin_state_patch.iter().map(|(k, v)| (k.clone(), v.clone())));
        Self {
            prepend_system,
            append_system,
            allow_tools,
            deny_tools,
            tainted,
            replace_messages,
            append_messages,
            plugin_state_patch,
        }
    }

    pub fn merge_all<'a>(patches: impl IntoIterator<Item = &'a Self>) -> Option<Self> {
        let mut iter = patches.into_iter();
        let first = iter.next()?.clone();
        Some(iter.fold(first, |acc, p| acc.merge(p)))
    }
}

/// Agent conversation & turn state (stored in [`Context::extensions`]; wire-compatible with OOP v1
/// `event/handle` and persisted Tape JSONL headers/records).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnState {
    pub turns: u64,
    pub shutting_down: bool,
    /// Sticky untrusted-input taint flag: when `true`, `ToolPolicy` clamps `max_door` to `Read`.
    pub tainted: bool,
    /// When `true`, `apply_tool_policy_now` keeps wire `tool_specs` intact for KV-cache prefix
    /// parity while call-time authorization (`ToolAuthorizer` / `tool.call` hooks) still enforces
    /// all restrictions.
    #[serde(default, skip_serializing_if = "is_false")]
    pub preserve_wire_tool_specs: bool,
    #[serde(default, with = "arc_vec_serde")]
    pub messages: Arc<Vec<Message>>,
    pub plugin_state: BTreeMap<String, Value>,
    pub system_prompt: String,
    pub tool_specs: Vec<Value>,
}

impl TurnState {
    pub fn apply_patch(&mut self, patch: StatePatch) {
        if patch.tainted == Some(true) {
            self.tainted = true;
        }
        for (prepend, raw) in [(true, patch.prepend_system), (false, patch.append_system)] {
            if let Some(t) = raw.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                self.system_prompt = match (self.system_prompt.trim().is_empty(), prepend) {
                    (true, _) => t.to_string(),
                    (false, true) => format!("{t}\n{}", self.system_prompt),
                    (false, false) => format!("{}\n{t}", self.system_prompt),
                };
            }
        }
        if let Some(allow) = patch.allow_tools {
            self.tool_specs
                .retain(|v| v["name"].as_str().is_some_and(|n| allow.iter().any(|a| a == n)));
            sort_tool_specs(&mut self.tool_specs);
        }
        if let Some(deny) = patch.deny_tools {
            self.tool_specs
                .retain(|v| v["name"].as_str().is_none_or(|n| !deny.iter().any(|d| d == n)));
            sort_tool_specs(&mut self.tool_specs);
        }
        if let Some(msgs) = patch.replace_messages {
            self.messages = Arc::new(msgs);
        }
        if !patch.append_messages.is_empty() {
            Arc::make_mut(&mut self.messages).extend(patch.append_messages);
        }
        for (k, v) in patch.plugin_state_patch {
            self.plugin_state.insert(k, v);
        }
    }
}

/// Ordered state transformation recorded inside [`TurnDirective`].
#[derive(Debug, Clone, PartialEq)]
pub enum TurnMutation {
    Next(Box<TurnState>),
    Patch(StatePatch),
    StatePatch(BTreeMap<String, Option<Value>>),
}

/// Additive turn-control directive stored in [`Output::extensions`] and composed across multiple
/// [`Func`] handlers on the same event via [`TurnDirective::merge`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnDirective {
    pub mutations: Vec<TurnMutation>,
    pub retry: bool,
    pub compact: bool,
    pub decision: Option<StepDecision>,
}

impl TurnDirective {
    pub fn from_patch(patch: StatePatch) -> Self {
        Self {
            mutations: vec![TurnMutation::Patch(patch)],
            retry: false,
            compact: false,
            decision: None,
        }
    }

    pub fn from_next(next: TurnState) -> Self {
        Self {
            mutations: vec![TurnMutation::Next(Box::new(next))],
            retry: false,
            compact: false,
            decision: None,
        }
    }

    pub fn from_decision(decision: StepDecision) -> Self {
        let retry = matches!(decision, StepDecision::Retry { .. });
        Self { mutations: Vec::new(), retry, compact: false, decision: Some(decision) }
    }

    pub fn merge(lhs: &Self, rhs: &Self) -> Self {
        let mut mutations = Vec::with_capacity(lhs.mutations.len() + rhs.mutations.len());
        mutations.extend(lhs.mutations.iter().cloned());
        mutations.extend(rhs.mutations.iter().cloned());
        let decision = StepDecision::merge_opt(lhs.decision.as_ref(), rhs.decision.as_ref());
        let retry = (lhs.retry || rhs.retry)
            && !matches!(decision, Some(StepDecision::Park(_) | StepDecision::Fail { .. }));
        Self {
            mutations,
            retry,
            compact: lhs.compact || rhs.compact,
            decision,
        }
    }

    pub fn is_noop(&self) -> bool {
        self.mutations.is_empty() && !self.retry && !self.compact && self.decision.is_none()
    }

    pub fn retry_hint(&self) -> bool {
        if matches!(self.decision, Some(StepDecision::Park(_) | StepDecision::Fail { .. })) {
            return false;
        }
        matches!(self.decision, Some(StepDecision::Retry { .. }))
            || self.retry
            || self.mutations.iter().any(|m| match m {
                TurnMutation::Next(_) => true,
                TurnMutation::Patch(p) => p.replace_messages.is_some(),
                TurnMutation::StatePatch(_) => false,
            })
    }

    /// Resolve the effective [`StepDecision`] on an error/recovery hook, folding legacy
    /// `retry = true` / `replace_messages` rewrites into `StepDecision::Retry { after_ms: None }`.
    pub fn effective_decision(&self) -> Option<StepDecision> {
        self.decision
            .clone()
            .or_else(|| self.retry_hint().then_some(StepDecision::Retry { after_ms: None }))
    }

    pub fn has_taint(&self) -> bool {
        self.mutations.iter().any(|m| match m {
            TurnMutation::Next(s) => s.tainted,
            TurnMutation::Patch(p) => p.tainted == Some(true),
            TurnMutation::StatePatch(_) => false,
        })
    }

    pub fn last_next(&self) -> Option<&TurnState> {
        self.mutations.iter().rev().find_map(|m| match m {
            TurnMutation::Next(s) => Some(s.as_ref()),
            TurnMutation::Patch(_) | TurnMutation::StatePatch(_) => None,
        })
    }

    pub fn patches(&self) -> impl Iterator<Item = &StatePatch> {
        self.mutations.iter().filter_map(|m| match m {
            TurnMutation::Patch(p) => Some(p),
            TurnMutation::Next(_) | TurnMutation::StatePatch(_) => None,
        })
    }

    /// Collapse ordered [`TurnMutation::Next`] and [`TurnMutation::Patch`] entries into a single
    /// `(Option<TurnState>, Option<StatePatch>)` pair using [`StatePatch::merge_all`], preserving
    /// monotonic `tainted` across any earlier patch or snapshot.
    pub fn collapse_next_and_patch(&self) -> (Option<TurnState>, Option<StatePatch>) {
        let mut last_next: Option<TurnState> = None;
        let mut patches: Vec<&StatePatch> = Vec::new();
        let mut sticky_taint = false;
        for m in &self.mutations {
            match m {
                TurnMutation::Next(s) => {
                    sticky_taint |= s.tainted;
                    let mut snap = (**s).clone();
                    snap.tainted |= sticky_taint;
                    last_next = Some(snap);
                    patches.clear();
                }
                TurnMutation::Patch(p) => {
                    sticky_taint |= p.tainted == Some(true);
                    patches.push(p);
                }
                TurnMutation::StatePatch(sp) => {
                    if let Some(ref mut snap) = last_next {
                        if let Some(merged) = StatePatch::merge_all(patches.drain(..)) {
                            snap.apply_patch(merged);
                        }
                        for (k, v) in sp {
                            match v {
                                Some(val) => drop(snap.plugin_state.insert(k.clone(), val.clone())),
                                None => drop(snap.plugin_state.remove(k)),
                            }
                        }
                    }
                }
            }
        }
        (last_next, StatePatch::merge_all(patches))
    }

    /// Fold all ordered mutations onto `state` (enforcing monotonic `tainted`) and return any
    /// resulting `plugin_state` key-value diff (`Some` upsert, `None` delete from `Next`).
    pub fn apply_to(&self, state: &mut TurnState) -> BTreeMap<String, Option<Value>> {
        let mut kv_diff = BTreeMap::new();
        for m in &self.mutations {
            let was_tainted = state.tainted;
            match m {
                TurnMutation::Next(next) => {
                    let prev_keys: Vec<String> = state.plugin_state.keys().cloned().collect();
                    *state = (**next).clone();
                    for k in prev_keys {
                        if !state.plugin_state.contains_key(&k) {
                            kv_diff.insert(k, None);
                        }
                    }
                    for (k, v) in &state.plugin_state {
                        kv_diff.insert(k.clone(), Some(v.clone()));
                    }
                }
                TurnMutation::Patch(patch) => {
                    for (k, v) in &patch.plugin_state_patch {
                        kv_diff.insert(k.clone(), Some(v.clone()));
                    }
                    state.apply_patch(patch.clone());
                }
                TurnMutation::StatePatch(sp) => {
                    for (k, v) in sp {
                        match v {
                            Some(val) => {
                                state.plugin_state.insert(k.clone(), val.clone());
                                kv_diff.insert(k.clone(), Some(val.clone()));
                            }
                            None => {
                                state.plugin_state.remove(k);
                                kv_diff.insert(k.clone(), None);
                            }
                        }
                    }
                }
            }
            state.tainted |= was_tainted;
        }
        kv_diff
    }
}

/// Base system prompt configured on [`Context`] stored in [`Context::extensions`].
#[derive(Debug, Clone, Default)]
pub struct SystemPrompt(pub String);

/// Pinned wire `tool_specs` preserved across `app.start` / `turn.start` / `apply_tool_policy_now`
/// on warm prefix-forked contexts so call-time authorization enforces restrictions without
/// invalidating the parent's KV-cache tool schema prefix.
#[derive(Debug, Clone, Default)]
pub struct PinnedWireToolSpecs(pub Arc<Vec<Value>>);

/// Factory stored in [`Context::extensions`] producing fresh turn-wired [`RuntimeBridge`]
/// instances for `core`-only plugins constructing `ExecPlugins` on forked child contexts.
pub type RuntimeBridgeFactory = Arc<dyn Fn() -> Arc<dyn RuntimeBridge> + Send + Sync>;

/// Optional turn-aware tool-authorization hook stored in [`Context::extensions`].
///
/// Kept as a distinct `TypeId` from [`crate::tool::ToolAuthorizer`] (which carries the host's
/// outbound `net:<domain>` grant authorizer) and receives the full [`TurnState`] (including
/// `messages` for intent/taint-aware policy checks).
pub trait TurnToolAuthorizer: Send + Sync {
    fn filter_tool_names(
        &self,
        state: &TurnState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>>;

    /// Returns the prefix-stable subset of authorized tools exposed directly in top-level model
    /// `tool_specs` (defaults to [`TurnToolAuthorizer::filter_tool_names`]). Authorizers that
    /// defer secondary tools behind lazy discovery keep them in `filter_tool_names` while omitting
    /// them here.
    fn filter_visible_tool_names(
        &self,
        state: &TurnState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        self.filter_tool_names(state, doors)
    }

    fn check_call<'a>(
        &'a self,
        state: &'a TurnState,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>>;

    /// Side-effect-free preflight authorization check (defaults to
    /// [`TurnToolAuthorizer::check_call`]; implementations with interactive confirmation hooks
    /// override this to skip prompting).
    fn check_call_dry_run<'a>(
        &'a self,
        state: &'a TurnState,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        self.check_call(state, call, door)
    }
}

/// Baseline fail-closed [`TurnToolAuthorizer`] restricting tainted turns to `Read` tools +
/// `return_output` (and enforcing shared-Store clamping and cross-store-read confirmation) when
/// no richer `ToolPolicy` plugin is installed.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultTurnTaintAuthorizer;

impl TurnToolAuthorizer for DefaultTurnTaintAuthorizer {
    fn filter_tool_names(
        &self,
        state: &TurnState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        let base = if !state.tainted {
            None
        } else if state.tool_specs.is_empty() {
            Some(
                doors
                    .iter()
                    .filter(|(n, d)| *n == "return_output" || **d == DoorClass::Read)
                    .map(|(n, _)| n.clone())
                    .collect(),
            )
        } else {
            Some(
                state
                    .tool_specs
                    .iter()
                    .filter_map(|t| t["name"].as_str())
                    .filter(|n| {
                        *n == "return_output"
                            || doors.get(*n).copied().unwrap_or_default() == DoorClass::Read
                    })
                    .map(str::to_string)
                    .collect(),
            )
        };
        match current_tool_auth_context() {
            Some(ctx) => {
                filter_shared_turn_tool_names_for_specs(&ctx, &state.tool_specs, doors, base)
            }
            None => base,
        }
    }

    fn check_call<'a>(
        &'a self,
        state: &'a TurnState,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if let Some(ctx) = current_tool_auth_context() {
                check_shared_turn_tool_call_in_ctx(&ctx, &call.name, &call.args)?;
            }
            if state.tainted && door != DoorClass::Read && call.name != "return_output" {
                return Err(format!(
                    "tainted turn restricts '{}' ({}) to read-only tools",
                    call.name,
                    door.as_str()
                ));
            }
            if door == DoorClass::OneWay
                && call.name != "return_output"
                && !is_cross_store_one_way_confirmed()
            {
                if let Some(src) = cross_store_read_source_from_value(
                    state.plugin_state.get(POLICY_TAINT_STATE_KEY),
                    None,
                    state.turns,
                ) {
                    return Err(cross_store_read_one_way_reason(&call.name, &src));
                }
            }
            Ok(())
        })
    }
}

/// Optional callback stored in [`Context::extensions`] by the turn runtime to strip
/// runtime-private state (such as saved Store partitions) during [`light_turn_snapshot`].
pub type LightSnapshotScrubber = Arc<dyn Fn(&mut Context) + Send + Sync>;

/// Tool names known from [`ToolAuthState`] when [`TurnState::tool_specs`] was explicitly set,
/// pinned, or policy-filtered so newly registered `core::tool` specs still surface in
/// [`TurnState`].
#[derive(Debug, Clone, Default)]
struct TurnToolSpecsExplicit(BTreeSet<String>);

fn unmerged_core_tool_specs_iter<'a>(
    auth: Option<&'a ToolAuthState>,
    explicit: Option<&'a TurnToolSpecsExplicit>,
    st: &'a TurnState,
) -> impl Iterator<Item = &'a Value> + 'a {
    let skip_all = explicit.is_some() && st.preserve_wire_tool_specs;
    let specs = if skip_all { &[][..] } else { auth.map(|a| a.tool_specs.as_slice()).unwrap_or(&[]) };
    specs.iter().filter(move |spec| {
        let Some(name) = spec["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let known = explicit.is_some_and(|e| e.0.contains(name));
        !known && !st.tool_specs.iter().any(|v| v["name"].as_str() == Some(name))
    })
}

/// Returns `true` when `ctx`'s [`ToolAuthState`] carries taint or tool specs not yet folded into
/// `st`.
pub fn has_unmerged_core_tool_auth(ctx: &Context, st: &TurnState) -> bool {
    let auth = ctx.extensions.get::<ToolAuthState>();
    if auth.as_deref().is_some_and(|a| a.tainted && !st.tainted) {
        return true;
    }
    let explicit = ctx.extensions.get::<TurnToolSpecsExplicit>();
    let has =
        unmerged_core_tool_specs_iter(auth.as_deref(), explicit.as_deref(), st).next().is_some();
    has
}

/// Folds [`ToolAuthState`] taint and newly registered `core::tool` specs into `st`.
pub fn merge_core_tool_auth_specs(ctx: &Context, st: &mut TurnState) {
    let auth = ctx.extensions.get::<ToolAuthState>();
    if auth.as_deref().is_some_and(|a| a.tainted) {
        st.tainted = true;
    }
    let explicit = ctx.extensions.get::<TurnToolSpecsExplicit>();
    let missing: Vec<Value> =
        unmerged_core_tool_specs_iter(auth.as_deref(), explicit.as_deref(), st).cloned().collect();
    if !missing.is_empty() {
        st.tool_specs.extend(missing);
        sort_tool_specs(&mut st.tool_specs);
    }
}

/// Mirrors `tainted` onto `ctx`'s [`ToolAuthState`] without backfilling `tool_specs`.
pub fn sync_core_tool_auth_taint(ctx: &mut Context, tainted: bool) {
    if let Some(auth) = ctx.extensions.get::<ToolAuthState>() {
        if auth.tainted != tainted {
            let mut next = (*auth).clone();
            next.tainted = tainted;
            ctx.extensions.insert(next);
        }
    } else if tainted {
        ctx.extensions.insert(ToolAuthState { tainted: true, ..Default::default() });
    }
}

/// Snapshots the currently known [`ToolAuthState`] tool names as explicitly accounted for in
/// [`TurnState::tool_specs`].
pub fn mark_tool_specs_explicit(ctx: &mut Context) {
    let mut known = BTreeSet::new();
    if let Some(auth) = ctx.extensions.get::<ToolAuthState>() {
        for spec in &auth.tool_specs {
            if let Some(name) = spec["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                known.insert(name.to_string());
            }
        }
    }
    ctx.extensions.insert(TurnToolSpecsExplicit(known));
}

/// Records a single explicitly registered tool name when an explicit-spec snapshot is active.
pub fn record_explicit_tool_name(ctx: &mut Context, name: &str) {
    if let Some(existing) = ctx.extensions.get::<TurnToolSpecsExplicit>() {
        let mut next = (*existing).clone();
        next.0.insert(name.to_string());
        ctx.extensions.insert(next);
    }
}

/// Mirrors `st`'s transcript and visible `tool_specs` into [`TurnTranscriptSnapshot`].
pub fn sync_turn_transcript_snapshot(ctx: &mut Context, st: &TurnState) {
    let tool_specs = if let Some(prev) = ctx.extensions.get::<TurnTranscriptSnapshot>() {
        if prev.tool_specs.as_slice() == st.tool_specs.as_slice() {
            if Arc::ptr_eq(&prev.messages, &st.messages) {
                return;
            }
            Arc::clone(&prev.tool_specs)
        } else {
            Arc::new(st.tool_specs.clone())
        }
    } else {
        Arc::new(st.tool_specs.clone())
    };
    ctx.extensions.insert(TurnTranscriptSnapshot {
        messages: Arc::clone(&st.messages),
        tool_specs,
    });
}

/// Reads the effective [`TurnState`] from `ctx`, folding [`ToolAuthState`], in-memory
/// `plugin_state`, and any pending [`TurnDirective`].
pub fn read_turn_state(ctx: &Context) -> TurnState {
    let mut st = ctx.extensions.get::<TurnState>().map(|s| (*s).clone()).unwrap_or_default();
    merge_core_tool_auth_specs(ctx, &mut st);
    if ctx.has_state() && !ctx.has_external_state() {
        st.plugin_state = (**ctx.memory_kv()).clone();
    }
    st.shutting_down |= ctx.shutting_down;
    if let Some(dir) = ctx.extensions.get::<TurnDirective>() {
        let kv_diff = dir.apply_to(&mut st);
        if ctx.has_state() && !ctx.has_external_state() {
            let kv = ctx.memory_kv();
            for (k, v) in kv.iter() {
                if !matches!(kv_diff.get(k), Some(None)) {
                    st.plugin_state.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        st.shutting_down |= ctx.shutting_down;
    }
    st
}

/// Writes `state` into `ctx`, keeping [`ToolAuthState`] taint, in-memory `plugin_state`,
/// [`TurnTranscriptSnapshot`], and the explicit tool-spec snapshot synchronized.
pub fn write_turn_state(ctx: &mut Context, state: TurnState) {
    let prev_specs = ctx.extensions.get::<TurnState>().map(|s| {
        let mut st = (*s).clone();
        merge_core_tool_auth_specs(ctx, &mut st);
        st.tool_specs
    });
    let specs_explicit = state.preserve_wire_tool_specs
        || match prev_specs {
            Some(ref prev) => *prev != state.tool_specs,
            None => {
                !state.tool_specs.is_empty()
                    || ctx
                        .extensions
                        .get::<ToolAuthState>()
                        .is_some_and(|a| !a.tool_specs.is_empty())
            }
        };
    sync_core_tool_auth_taint(ctx, state.tainted);
    ctx.seq = state.turns;
    ctx.shutting_down = state.shutting_down;
    if !ctx.has_external_state() {
        if !state.plugin_state.is_empty() {
            ctx.enable_memory_state();
        }
        if ctx.has_state() {
            ctx.set_memory_kv(state.plugin_state.clone());
        }
    }
    sync_turn_transcript_snapshot(ctx, &state);
    ctx.extensions.insert(state);
    if specs_explicit {
        mark_tool_specs_explicit(ctx);
    }
}

/// Removes `name` from `ctx`'s stored [`TurnState::tool_specs`] when [`TurnState`] is already
/// present (without inserting a new [`TurnState`] on `core::tool`-only contexts).
pub fn remove_turn_tool_spec(ctx: &mut Context, name: &str) {
    if !ctx.extensions.contains::<TurnState>() {
        return;
    }
    let mut st = read_turn_state(ctx);
    st.tool_specs.retain(|v| v["name"].as_str() != Some(name));
    write_turn_state(ctx, st);
}

/// Registers (or replaces) a tool [`Func`] on `ctx`, keeping [`TurnState::tool_specs`],
/// [`TurnTranscriptSnapshot`], [`ToolAuthState::tool_specs`], and the explicit tool-spec snapshot
/// synchronized.
pub fn register_turn_tool(ctx: &mut Context, func: Func) {
    if let Some(spec) = func.tool_schema().filter(|_| !func.name.is_empty()).cloned() {
        let fname = func.name.clone();
        ctx.funcs.retain(|f| !f.is_tool() || f.name != fname);
        let mut st = ctx.extensions.get::<TurnState>().map(|s| (*s).clone()).unwrap_or_default();
        merge_core_tool_auth_specs(ctx, &mut st);
        st.tool_specs.retain(|v| v["name"].as_str() != Some(fname.as_str()));
        st.tool_specs.push(spec);
        sort_tool_specs(&mut st.tool_specs);
        sync_turn_transcript_snapshot(ctx, &st);
        ctx.extensions.insert(st);
        ctx.func(func);
        let mut auth_st = ContextToolExt::tool_auth_state(ctx);
        auth_st.tool_specs = ContextToolExt::base_tool_specs(ctx);
        ContextToolExt::set_tool_auth_state(ctx, auth_st);
        record_explicit_tool_name(ctx, &fname);
        return;
    }
    ctx.func(func);
}

/// Reads a single `plugin_state` entry from `ctx`'s in-memory KV or stored [`TurnState`].
pub fn read_turn_plugin_state(ctx: &Context, key: &str) -> Option<Value> {
    if ctx.has_state() && !ctx.has_external_state() {
        ctx.memory_kv().get(key).cloned()
    } else {
        ctx.extensions.get::<TurnState>().and_then(|s| s.plugin_state.get(key).cloned())
    }
}

/// Inserts a `plugin_state` entry into `ctx`'s in-memory KV (when no external state backend is
/// attached) and stored [`TurnState`].
pub fn insert_turn_plugin_state(ctx: &mut Context, key: impl Into<String>, value: Value) {
    let k = key.into();
    if !ctx.has_external_state() {
        ctx.enable_memory_state();
        ctx.memory_put(k.clone(), value.clone());
    }
    let mut st = ctx.extensions.get::<TurnState>().map(|s| (*s).clone()).unwrap_or_default();
    st.plugin_state.insert(k, value);
    ctx.extensions.insert(st);
}

/// Appends `patch` to `out`'s `state_patch` and merges it into `out`'s [`TurnDirective`].
pub fn push_turn_patch(mut out: Output, patch: StatePatch) -> Output {
    for (k, v) in &patch.plugin_state_patch {
        out.state_patch.insert(k.clone(), Some(v.clone()));
    }
    let dir = TurnDirective::from_patch(patch);
    let next = match out.extensions.get::<TurnDirective>() {
        Some(prev) => TurnDirective::merge(&prev, &dir),
        None => dir,
    };
    out.extensions.insert(next);
    out
}

/// Idempotently installs the turn-runtime [`ToolCallAuthGate`] into `ctx.extensions` so
/// `core`-only plugins invoke [`check_shared_turn_tool_call_in_ctx`] and the active
/// [`TurnToolAuthorizer`] inside [`scope_tool_auth_context`] without installing a default
/// authorizer.
pub fn ensure_tool_call_auth_gate(ctx: &mut Context) {
    if ctx.extensions.contains::<ToolCallAuthGate>() {
        return;
    }
    let gate: ToolCallAuthGate = Arc::new(|c, inv, door| {
        Box::pin(async move {
            check_shared_turn_tool_call_in_ctx(&c, &inv.name, &inv.args)?;
            if let Some(auth) = c.extensions.get::<Arc<dyn TurnToolAuthorizer>>() {
                let call = ToolCall {
                    id: inv.id,
                    name: inv.name,
                    args: inv.args,
                    signature: None,
                };
                let st = read_turn_state(&c);
                scope_tool_auth_context(Arc::clone(&c), async {
                    auth.check_call(&st, &call, door).await
                })
                .await?;
            }
            Ok(())
        })
    });
    ctx.extensions.insert(gate);
}

/// Clones `ctx` with a child cancellation token, ensuring [`ToolCallAuthGate`] is installed,
/// stripping transcript messages from [`TurnState`] and [`TurnTranscriptSnapshot`], and invoking
/// any registered [`LightSnapshotScrubber`].
pub fn light_turn_snapshot(ctx: &Context, stop: &CancellationToken) -> Arc<Context> {
    let mut cloned = ctx.clone();
    cloned.cancel = stop.child_token();
    ensure_tool_call_auth_gate(&mut cloned);
    if let Some(st) = cloned.extensions.get::<TurnState>() {
        if !st.messages.is_empty() {
            let mut stripped = (*st).clone();
            stripped.messages = Arc::default();
            cloned.extensions.insert(stripped);
        }
    }
    if let Some(snap) = cloned.extensions.get::<TurnTranscriptSnapshot>() {
        if !snap.messages.is_empty() {
            cloned.extensions.insert(TurnTranscriptSnapshot {
                messages: Arc::default(),
                tool_specs: Arc::clone(&snap.tool_specs),
            });
        }
    }
    let _ = TrustedConfig::take_pending_trace_turn_store(&mut cloned);
    if let Some(scrub) = cloned.extensions.get::<LightSnapshotScrubber>() {
        scrub(&mut cloned);
    }
    Arc::new(cloned)
}

/// Computes the authorized tool names on `ctx` using the active [`TurnToolAuthorizer`] (or
/// baseline read-only taint filtering) intersected with the shared-Store allowlist.
pub fn authorized_turn_tool_names(ctx: &Context) -> Option<Vec<String>> {
    let doors: BTreeMap<String, DoorClass> = ctx
        .funcs
        .iter()
        .filter(|f| f.is_tool() && !f.name.is_empty())
        .map(|f| (f.name.clone(), f.door()))
        .collect();
    let st = read_turn_state(ctx);
    let base = if let Some(auth) = ctx.extensions.get::<Arc<dyn TurnToolAuthorizer>>() {
        let snap = light_turn_snapshot(ctx, &ctx.cancel);
        scope_tool_auth_context_sync(snap, || auth.filter_tool_names(&st, &doors))
    } else if st.tainted {
        let allow = if st.tool_specs.is_empty() {
            ctx.funcs
                .iter()
                .filter(|f| f.is_tool() && !f.name.is_empty())
                .filter(|f| f.name == "return_output" || f.door() == DoorClass::Read)
                .map(|f| f.name.clone())
                .collect()
        } else {
            st.tool_specs
                .iter()
                .filter_map(|t| t["name"].as_str())
                .filter(|n| {
                    *n == "return_output"
                        || doors.get(*n).copied().unwrap_or_default() == DoorClass::Read
                })
                .map(str::to_string)
                .collect()
        };
        Some(allow)
    } else {
        None
    };
    filter_shared_turn_tool_names_for_specs(ctx, &st.tool_specs, &doors, base)
}

/// RPC method name for streaming prompt completion.
pub const METHOD_PROMPT: &str = "prompt";

/// Turn-domain `tools/call` RPC result carrying typed [`Part`]s.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ToolCallResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub parts: Vec<Part>,
    /// Optional additive own-namespace state updates (`Some(v)` upsert, `None` delete).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_patch: BTreeMap<String, Option<Value>>,
}

/// Parameters for the [`METHOD_PROMPT`] streaming RPC.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PromptParams {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub stream: bool,
}

/// Turn-domain `event/handle` RPC result carrying typed [`TurnState`], [`StatePatch`], and
/// [`StepDecision`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct EventHandleResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Value>")]
    pub next: Option<TurnState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<StatePatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_patch: BTreeMap<String, Option<Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit: Vec<EmitMsg>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub retry: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub compact: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<StepDecision>,
}

/// Returns all core host-exposed [`MethodSpec`] entries (inbound from plugins to host).
pub fn host_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::notify::<EmitMsg>(METHOD_EVENT_EMIT),
        MethodSpec::rpc::<StateGetParams, StateGetResult>(METHOD_STATE_GET),
    ]
}

/// Returns all core + turn/model plugin-exposed [`MethodSpec`] contracts.
pub fn plugin_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<HelloParams, HelloReply>(METHOD_PLUGIN_HELLO),
        MethodSpec::notify::<ShutdownParams>(METHOD_PLUGIN_SHUTDOWN),
        MethodSpec::rpc::<ConfigReloadParams, ConfigReloadResult>(METHOD_CONFIG_RELOAD),
        MethodSpec::rpc::<ToolsListParams, ToolsListResult>(METHOD_TOOLS_LIST),
        MethodSpec::rpc::<ToolCallParams, ToolCallResult>(METHOD_TOOLS_CALL),
        MethodSpec::stream::<ModelCompleteParams, StreamChunk, ModelCompleteResult>(
            METHOD_MODEL_COMPLETE,
        ),
        MethodSpec::stream::<PromptParams, StreamChunk, ModelCompleteResult>(METHOD_PROMPT),
        MethodSpec::rpc::<EventParams, EventHandleResult>(METHOD_EVENT_HANDLE),
        MethodSpec::notify::<EventParams>(METHOD_EVENT_OBSERVE),
        MethodSpec::rpc::<(), PingResult>(METHOD_AGENT_PING),
        MethodSpec::rpc::<(), Vec<MethodSpec>>(crate::rpc::RPC_METHODS_METHOD),
        MethodSpec::notify::<crate::rpc::CancelParams>(crate::rpc::RPC_CANCEL_METHOD),
    ]
}

/// Validates live `MethodSpec` entries advertised in [`HelloReply::methods`] against the combined
/// [`plugin_methods`] + [`host_methods`] contract catalog (also accepting `core::plugin`'s
/// LLM-free `ToolCallResult` / `EventHandleResult` wire schemas).
pub fn validate_hello_methods(plugin: &str, methods: &[MethodSpec]) -> Result<(), String> {
    let mut contracts = plugin_methods();
    contracts.extend(host_methods());
    if let Err(strict_err) = validate_hello_methods_against(
        plugin,
        methods,
        &contracts,
        &[METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN],
    ) {
        let mut core_contracts = contracts;
        let core_overrides = [
            MethodSpec::rpc::<ToolCallParams, crate::plugin::ToolCallResult>(METHOD_TOOLS_CALL),
            MethodSpec::rpc::<EventParams, crate::plugin::EventHandleResult>(METHOD_EVENT_HANDLE),
        ];
        for override_spec in core_overrides {
            if let Some(slot) = core_contracts.iter_mut().find(|c| c.method == override_spec.method)
            {
                *slot = override_spec;
            }
        }
        return validate_hello_methods_against(
            plugin,
            methods,
            &core_contracts,
            &[METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN],
        )
        .map_err(|_| strict_err);
    }
    Ok(())
}

const META_PARTS_KEY: &str = "parts";

/// Multimodal [`Part`] accessors stored in [`Event::meta`].
pub trait EventPartsExt {
    fn parts(&self) -> Vec<Part>;
    fn has_parts(&self) -> bool;
    fn take_parts(&mut self) -> Vec<Part>;
    fn set_parts(&mut self, parts: Vec<Part>);
    fn with_parts(self, parts: Vec<Part>) -> Self;
}

impl EventPartsExt for Event {
    fn parts(&self) -> Vec<Part> {
        self.meta
            .get(META_PARTS_KEY)
            .and_then(|v| serde_json::from_value::<Vec<Part>>(v.clone()).ok())
            .unwrap_or_default()
    }

    fn has_parts(&self) -> bool {
        self.meta.get(META_PARTS_KEY).and_then(Value::as_array).is_some_and(|a| !a.is_empty())
    }

    fn take_parts(&mut self) -> Vec<Part> {
        let Some(obj) = self.meta.as_object_mut() else {
            return Vec::new();
        };
        let out = obj
            .remove(META_PARTS_KEY)
            .and_then(|v| serde_json::from_value::<Vec<Part>>(v).ok())
            .unwrap_or_default();
        if obj.is_empty() {
            self.meta = Value::Null;
        }
        out
    }

    fn set_parts(&mut self, parts: Vec<Part>) {
        if parts.is_empty() {
            let _ = self.take_parts();
            return;
        }
        if !self.meta.is_object() {
            self.meta = Value::Object(Map::new());
        }
        if let (Ok(v), Some(obj)) = (serde_json::to_value(parts), self.meta.as_object_mut()) {
            obj.insert(META_PARTS_KEY.into(), v);
        }
    }

    fn with_parts(mut self, parts: Vec<Part>) -> Self {
        self.set_parts(parts);
        self
    }
}

/// Merges a non-noop [`TurnDirective`] into `out`'s extensions.
pub fn push_turn_directive(mut out: Output, dir: TurnDirective) -> Output {
    if dir.is_noop() {
        return out;
    }
    let next = match out.extensions.get::<TurnDirective>() {
        Some(prev) => TurnDirective::merge(&prev, &dir),
        None => dir,
    };
    out.extensions.insert(next);
    out
}

/// Replaces `out`'s turn state with `next`, syncing `out.state_patch` and [`TurnDirective`].
pub fn push_turn_next(mut out: Output, next: TurnState) -> Output {
    for (k, v) in &mut out.state_patch {
        if !next.plugin_state.contains_key(k) {
            *v = None;
        }
    }
    for (k, v) in &next.plugin_state {
        out.state_patch.insert(k.clone(), Some(v.clone()));
    }
    push_turn_directive(out, TurnDirective::from_next(next))
}

fn core_output_directive_to_turn(td: &ToolOutputDirective) -> TurnDirective {
    let mut dir = TurnDirective::default();
    let mut patch = StatePatch::default();
    let mut has_patch = false;
    if td.tainted {
        patch.tainted = Some(true);
        has_patch = true;
    }
    if !td.allow_tools.is_empty() {
        patch.allow_tools = Some(td.allow_tools.clone());
        has_patch = true;
    }
    if !td.deny_tools.is_empty() {
        patch.deny_tools = Some(td.deny_tools.clone());
        has_patch = true;
    }
    if has_patch {
        dir = TurnDirective::merge(&dir, &TurnDirective::from_patch(patch));
    }
    if td.retry {
        dir = TurnDirective::merge(&dir, &TurnDirective { retry: true, ..Default::default() });
    }
    if td.compact {
        dir = TurnDirective::merge(&dir, &TurnDirective { compact: true, ..Default::default() });
    }
    if let Some(ref reason) = td.fail_reason {
        dir = TurnDirective::merge(
            &dir,
            &TurnDirective::from_decision(StepDecision::fail(Some(reason.clone()))),
        );
    }
    dir
}

/// Reads the merged [`TurnDirective`] from `out`, folding [`ToolOutputDirective`] and
/// [`StepDecision`] extensions.
pub fn read_output_directive(out: &Output) -> Option<Arc<TurnDirective>> {
    let mut merged = out.extensions.get::<TurnDirective>();
    if let Some(td) = out.extensions.get::<ToolOutputDirective>() {
        let core_dir = core_output_directive_to_turn(&td);
        if !core_dir.is_noop() {
            merged = Some(Arc::new(match merged {
                Some(prev) => TurnDirective::merge(&prev, &core_dir),
                None => core_dir,
            }));
        }
    }
    if let Some(sd) = out.extensions.get::<StepDecision>() {
        let dec_dir = TurnDirective::from_decision((*sd).clone());
        merged = Some(Arc::new(match merged {
            Some(prev) => TurnDirective::merge(&prev, &dec_dir),
            None => dec_dir,
        }));
    }
    merged
}

/// Reads typed multimodal [`Part`]s stored in `out`'s canonical [`ToolParts`] extension.
pub fn read_output_parts(out: &Output) -> Vec<Part> {
    out.extensions
        .get::<ToolParts>()
        .map(|p| {
            p.0.iter().filter_map(|v| serde_json::from_value::<Part>(v.clone()).ok()).collect()
        })
        .unwrap_or_default()
}

/// Writes typed multimodal [`Part`]s into `out`'s canonical [`ToolParts`] extension (removing it
/// when `parts` is empty).
pub fn write_output_parts(out: &mut Output, parts: Vec<Part>) {
    if parts.is_empty() {
        let _ = out.extensions.remove::<ToolParts>();
    } else {
        let vals = parts.iter().filter_map(|p| serde_json::to_value(p).ok()).collect();
        out.extensions.insert(ToolParts(vals));
    }
}

/// Build the full ordered [`TurnDirective`] for a single [`Output`], appending any
/// `Output.state_patch` upserts/deletes (e.g. from [`Output::with_state_put`] /
/// [`Output::with_state_delete`]) not already matched by the directive's own trailing mutations.
pub fn effective_turn_directive(out: &Output) -> TurnDirective {
    let mut dir = read_output_directive(out).map(|d| (*d).clone()).unwrap_or_default();
    if out.state_patch.is_empty() {
        return dir;
    }
    let mut implied: BTreeMap<String, Option<Value>> = BTreeMap::new();
    let mut has_next = false;
    for m in &dir.mutations {
        match m {
            TurnMutation::Next(next) => {
                has_next = true;
                implied.clear();
                for (k, v) in &next.plugin_state {
                    implied.insert(k.clone(), Some(v.clone()));
                }
            }
            TurnMutation::Patch(patch) => {
                for (k, v) in &patch.plugin_state_patch {
                    implied.insert(k.clone(), Some(v.clone()));
                }
            }
            TurnMutation::StatePatch(sp) => {
                for (k, v) in sp {
                    implied.insert(k.clone(), v.clone());
                }
            }
        }
    }
    let mut trailing: BTreeMap<String, Option<Value>> = BTreeMap::new();
    for (k, v) in &out.state_patch {
        let already = match implied.get(k) {
            Some(prev) => prev == v,
            None => has_next && v.is_none(),
        };
        if !already {
            trailing.insert(k.clone(), v.clone());
        }
    }
    if !trailing.is_empty() {
        dir.mutations.push(TurnMutation::StatePatch(trailing));
    }
    dir
}

/// Overlay live keys from `state: Option<StateFn>` (including in-flight overlay upserts/deletes
/// and external backend keys) onto a [`TurnState`] snapshot.
pub async fn overlay_state_keys(
    base: &TurnState,
    state: &Option<StateFn>,
    keys: impl IntoIterator<Item = &str>,
) -> TurnState {
    let mut out = base.clone();
    if state.is_none() {
        return out;
    }
    let mut checked = HashSet::new();
    for k in keys {
        if checked.insert(k.to_string()) {
            if let Ok(val) = state_get(state, k).await {
                match val {
                    Some(v) => drop(out.plugin_state.insert(k.to_string(), v)),
                    None => drop(out.plugin_state.remove(k)),
                }
            }
        }
    }
    let existing: Vec<String> = out.plugin_state.keys().cloned().collect();
    for k in existing {
        if checked.insert(k.clone()) {
            if let Ok(val) = state_get(state, &k).await {
                match val {
                    Some(v) => drop(out.plugin_state.insert(k, v)),
                    None => drop(out.plugin_state.remove(&k)),
                }
            }
        }
    }
    out
}

/// Serialize a turn-aware [`Input`] with flat `kind`/`payload`/`turn`/`parts` fields for tape/trace.
pub fn turn_input_to_json(inp: &Input) -> Value {
    let mut map = Map::new();
    map.insert("name".into(), Value::String(inp.name.clone()));
    map.insert("kind".into(), Value::String(inp.event.kind.clone()));
    map.insert("payload".into(), inp.event.payload.clone());
    let parts = inp.event.parts();
    if !parts.is_empty() {
        map.insert("parts".into(), serde_json::to_value(parts).unwrap_or(Value::Null));
    }
    map.insert("turn".into(), Value::from(inp.seq));
    Value::Object(map)
}

/// Deserialize a turn-aware [`Input`] from the flat tape/trace shape.
pub fn turn_input_from_json(val: &Value) -> Result<Input, String> {
    let obj = val.as_object().ok_or_else(|| "expected Input object".to_string())?;
    let name = obj.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or_default().to_string();
    let payload = obj.get("payload").cloned().unwrap_or(Value::Null);
    let mut ev = Event::new(kind, payload);
    if let Some(pv) = obj.get("parts") {
        let parts: Vec<Part> = serde_json::from_value(pv.clone()).map_err(|e| e.to_string())?;
        ev.set_parts(parts);
    }
    let turn = obj.get("turn").and_then(Value::as_u64).unwrap_or(0);
    Ok(Input::new(name, ev, turn))
}

/// Serialize a turn-aware [`Output`] including [`TurnDirective`], `state_patch`, and multimodal
/// [`Part`]s.
pub fn turn_output_to_json(out: &Output) -> Value {
    let mut map = Map::new();
    match &out.value {
        Value::Null => {}
        Value::String(s) => drop(map.insert("text".into(), Value::String(s.clone()))),
        other => drop(map.insert("value".into(), other.clone())),
    }
    if let Some(dir) = read_output_directive(out) {
        let (next, patch) = dir.collapse_next_and_patch();
        if let Some(mut combined) = next {
            if let Some(p) = patch {
                combined.apply_patch(p);
            }
            if let Ok(v) = serde_json::to_value(&combined) {
                map.insert("next".into(), v);
            }
        } else if let Some(merged) = patch {
            if let Ok(v) = serde_json::to_value(&merged) {
                map.insert("patch".into(), v);
            }
        }
        if dir.retry {
            map.insert("retry".into(), Value::Bool(true));
        }
        if dir.compact {
            map.insert("compact".into(), Value::Bool(true));
        }
        if let Some(ref dec) = dir.decision {
            if let Ok(v) = serde_json::to_value(dec) {
                map.insert("decision".into(), v);
            }
        }
    }
    if !out.emit.is_empty() {
        if let Ok(v) = serde_json::to_value(&out.emit) {
            map.insert("emit".into(), v);
        }
    }
    if !out.state_patch.is_empty() {
        if let Ok(v) = serde_json::to_value(&out.state_patch) {
            map.insert("state_patch".into(), v);
        }
    }
    let parts = read_output_parts(out);
    if !parts.is_empty() {
        if let Ok(v) = serde_json::to_value(parts) {
            map.insert("parts".into(), v);
        }
    }
    Value::Object(map)
}

/// Deserialize a turn-aware [`Output`] from the JSON trace/tape wire representation.
pub fn turn_output_from_json(val: &Value) -> Result<Output, String> {
    let obj = val.as_object().ok_or_else(|| "expected Output object".to_string())?;
    let mut out = Output::default();
    if let Some(t) = obj.get("text").and_then(Value::as_str) {
        out.value = Value::String(t.to_string());
    } else if let Some(v) = obj.get("value") {
        out.value = v.clone();
    }
    if let Some(ev) = obj.get("emit") {
        out.emit = serde_json::from_value(ev.clone()).map_err(|e| e.to_string())?;
    }
    if let Some(nx) = obj.get("next").filter(|v| !v.is_null()) {
        let next: TurnState = serde_json::from_value(nx.clone()).map_err(|e| e.to_string())?;
        out = push_turn_next(out, next);
    }
    if let Some(pa) = obj.get("patch").filter(|v| !v.is_null()) {
        let patch: StatePatch = serde_json::from_value(pa.clone()).map_err(|e| e.to_string())?;
        out = push_turn_patch(out, patch);
    }
    if let Some(sp) = obj.get("state_patch") {
        let parsed: BTreeMap<String, Option<Value>> =
            serde_json::from_value(sp.clone()).map_err(|e| e.to_string())?;
        out.state_patch.extend(parsed);
    }
    if obj.get("retry").and_then(Value::as_bool) == Some(true) {
        out = push_turn_directive(out, TurnDirective { retry: true, ..Default::default() });
    }
    if obj.get("compact").and_then(Value::as_bool) == Some(true) {
        out = push_turn_directive(out, TurnDirective { compact: true, ..Default::default() });
    }
    if let Some(dv) = obj.get("decision").filter(|v| !v.is_null()) {
        let dec: StepDecision = serde_json::from_value(dv.clone()).map_err(|e| e.to_string())?;
        out = push_turn_directive(out, TurnDirective::from_decision(dec));
    }
    if let Some(pv) = obj.get("parts").filter(|v| !v.is_null()) {
        let parts: Vec<Part> = serde_json::from_value(pv.clone()).map_err(|e| e.to_string())?;
        write_output_parts(&mut out, parts);
    }
    Ok(out)
}

pub fn turn_output_result_to_json(res: &Result<Output, String>) -> Value {
    match res {
        Ok(o) => json!({"Ok": turn_output_to_json(o)}),
        Err(e) => json!({"Err": e}),
    }
}

pub fn turn_output_result_from_json(val: &Value) -> Result<Result<Output, String>, String> {
    if let Some(obj) = val.as_object() {
        if obj.len() == 1 {
            if let Some(ok) = obj.get("Ok") {
                return turn_output_from_json(ok).map(Ok);
            }
            if let Some(err) = obj.get("Err").and_then(Value::as_str) {
                return Ok(Err(err.to_string()));
            }
        }
    }
    turn_output_from_json(val).map(Ok)
}

/// Repairs any assistant/model `Message` carrying `calls` whose IDs are missing from an
/// immediately following `user` message's `results`.
///
/// Synthesizes deterministic `ToolResult` error entries (`[preempted: <reason>]`) for each
/// unmatched call ID (preserving any partial results already recorded) so subsequent turns
/// remain valid across OpenAI, Anthropic, and Gemini wire contracts. Returns the count of
/// synthesized `ToolResult` entries.
pub fn repair_unmatched_tool_calls(messages: &mut Vec<Message>, reason: &str) -> usize {
    repair_unmatched_tool_calls_collect(messages, reason).len()
}

/// Like [`repair_unmatched_tool_calls`], returning each synthesized `(ToolCall, ToolResult)` pair.
pub fn repair_unmatched_tool_calls_collect(
    messages: &mut Vec<Message>,
    reason: &str,
) -> Vec<(ToolCall, ToolResult)> {
    let mut synthesized = Vec::new();
    let mut i = 0usize;
    while i < messages.len() {
        let is_assistant_calls = matches!(messages[i].role.as_str(), "model" | "assistant")
            && !messages[i].calls.is_empty();
        if !is_assistant_calls {
            i += 1;
            continue;
        }
        for (call_idx, c) in messages[i].calls.iter_mut().enumerate() {
            if c.id.trim().is_empty() {
                c.id = format!("call_r_{i}_{}", call_idx + 1);
            }
        }
        let calls = messages[i].calls.clone();
        let next_has_results =
            messages.get(i + 1).is_some_and(|m| m.role == "user" && !m.results.is_empty());
        if next_has_results {
            let mut pos_cursor = 0usize;
            for r in &mut messages[i + 1].results {
                if r.id.trim().is_empty() && pos_cursor < calls.len() {
                    r.id = calls[pos_cursor].id.clone();
                    pos_cursor += 1;
                }
            }
        }
        let answered: HashSet<String> = if next_has_results {
            messages[i + 1].results.iter().map(|r| r.id.clone()).collect()
        } else {
            HashSet::new()
        };
        let err_msg = format!("[preempted: {reason}]");
        let missing_pairs: Vec<(ToolCall, ToolResult)> = calls
            .into_iter()
            .filter(|c| !answered.contains(&c.id))
            .map(|c| {
                let res = ToolResult {
                    id: c.id.clone(),
                    name: c.name.clone(),
                    output: Err(err_msg.clone()),
                    parts: Vec::new(),
                };
                (c, res)
            })
            .collect();
        if !missing_pairs.is_empty() {
            let missing: Vec<ToolResult> = missing_pairs.iter().map(|(_, r)| r.clone()).collect();
            synthesized.extend(missing_pairs);
            if next_has_results {
                messages[i + 1].results.extend(missing);
            } else {
                messages.insert(
                    i + 1,
                    Message { role: "user".into(), results: missing, ..Default::default() },
                );
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    synthesized
}

pub use crate::tool::DoorClass;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_turn_snapshot_scrubs_pending_trace_turn_store_without_scrubber() {
        let mut ctx = Context::new();
        TrustedConfig::set_pending_trace_turn_store(
            &mut ctx,
            json!({"origin_alias": "team-a", "origin_profile": "shared", "acl_hash": "sec"}),
        );
        assert_eq!(
            TrustedConfig::non_default_trace_partition(&ctx).unwrap(),
            Some(("team-a".to_string(), TrustedConfig::TRUST_TIER_SHARED, "sec".to_string()))
        );
        let snap = light_turn_snapshot(&ctx, &CancellationToken::new());
        assert!(TrustedConfig::pending_trace_turn_store(&snap).is_none());
        assert_eq!(TrustedConfig::non_default_trace_partition(&snap).unwrap(), None);
        assert!(TrustedConfig::pending_trace_turn_store(&ctx).is_some());
    }
}
