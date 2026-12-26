use async_trait::async_trait;
pub use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
    pub fn user(c: impl Into<String>) -> Self {
        Self { role: "user".into(), content: c.into(), ..Default::default() }
    }

    pub fn assistant(c: impl Into<String>) -> Self {
        Self { role: "model".into(), content: c.into(), ..Default::default() }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        let m = model.into();
        let trimmed = m.trim();
        self.model = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "text", rename_all = "snake_case")]
pub enum StreamChunk {
    Thought(String),
    Text(String),
}

impl StreamChunk {
    /// Returns `true` when the chunk carries zero bytes of thought or text.
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Thought(s) | Self::Text(s) => s.is_empty(),
        }
    }
}

pub type ChunkSink<'a> = &'a mut (dyn FnMut(StreamChunk) + Send);

/// Bounded total and idle-chunk response deadlines for a single streaming model call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamDeadline {
    /// Total wall-clock ceiling for the response (`None` disables).
    pub total: Option<Duration>,
    /// Maximum silence between non-empty streamed chunks (`None` disables).
    pub idle: Option<Duration>,
}

impl StreamDeadline {
    /// Builds a [`StreamDeadline`] from second-granularity settings (`0` disables each bound).
    pub const fn from_secs(total_secs: u64, idle_secs: u64) -> Self {
        Self {
            total: if total_secs == 0 { None } else { Some(Duration::from_secs(total_secs)) },
            idle: if idle_secs == 0 { None } else { Some(Duration::from_secs(idle_secs)) },
        }
    }
}

/// Shared progress signal bumped whenever a non-empty [`StreamChunk`] arrives.
#[derive(Debug, Default)]
pub struct StreamActivity {
    notify: tokio::sync::Notify,
}

impl StreamActivity {
    /// Records forward progress on the active stream, resetting the idle-chunk deadline.
    pub fn touch(&self) {
        self.notify.notify_one();
    }
}

const STREAM_TOTAL_TIMEOUT_PREFIX: &str = "model response deadline exceeded after ";
const STREAM_IDLE_TIMEOUT_PREFIX: &str = "model stream idle timeout after ";

/// Timeout reason returned by [`run_with_stream_deadline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamDeadlineError {
    Total(Duration),
    Idle(Duration),
}

impl StreamDeadlineError {
    /// Returns `true` when `msg` contains a formatted [`StreamDeadlineError`] reason.
    pub fn is_timeout_message(msg: &str) -> bool {
        msg.contains(STREAM_TOTAL_TIMEOUT_PREFIX) || msg.contains(STREAM_IDLE_TIMEOUT_PREFIX)
    }

    /// Formats a retryable `[model_error status=408 error_kind=timeout retryable=true]` message.
    pub fn format_structured(self) -> String {
        format!("{} {self}", Self::structured_prefix())
    }

    /// Returns the `[model_error ...]` prefix recognized as retryable by `StructuredModelError`.
    pub fn structured_prefix() -> String {
        crate::policy::StructuredModelError {
            status: Some(408),
            retry_after_ms: None,
            error_kind: Some("timeout".into()),
            retryable: true,
        }
        .format_prefix()
    }
}

fn format_deadline_duration(d: Duration) -> String {
    if d.subsec_millis() == 0 && d.as_secs() > 0 {
        format!("{}s", d.as_secs())
    } else {
        format!("{}ms", d.as_millis())
    }
}

impl fmt::Display for StreamDeadlineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Total(d) => {
                write!(f, "{STREAM_TOTAL_TIMEOUT_PREFIX}{}", format_deadline_duration(d))
            }
            Self::Idle(d) => write!(
                f,
                "{STREAM_IDLE_TIMEOUT_PREFIX}{} with no non-empty chunks",
                format_deadline_duration(d)
            ),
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

/// Runs `fut` under `deadline`, resetting the idle timer whenever `activity.touch()` is called.
///
/// On expiry, `fut` is dropped immediately (triggering RPC drop-cancellation guards) and the
/// corresponding [`StreamDeadlineError`] is returned.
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
            Some(d) => {
                tokio::time::sleep(d).await;
                d
            }
            None => std::future::pending().await,
        }
    };
    let idle_fut = async {
        match deadline.idle {
            Some(d) => {
                wait_stream_idle(d, activity).await;
                d
            }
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

/// Provider-neutral reasoning/thinking effort level ordered monotonically (`Low < Medium < High`)
/// so child spawns can only narrow (`min(requested, parent_ceiling)`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
}

impl ReasoningEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            other => {
                Err(format!("invalid reasoning effort '{other}'; expected low, medium, or high"))
            }
        }
    }
}

/// Semantic token-purpose classification for telemetry attribution (`UsageEvent.token_job`).
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TokenJob {
    Scouting,
    Coding,
    Review,
    Verify,
    Triage,
    Memory,
    Interactive,
    #[default]
    Other,
}

impl TokenJob {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scouting => "scouting",
            Self::Coding => "coding",
            Self::Review => "review",
            Self::Verify => "verify",
            Self::Triage => "triage",
            Self::Memory => "memory",
            Self::Interactive => "interactive",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "scouting" => Ok(Self::Scouting),
            "coding" => Ok(Self::Coding),
            "review" => Ok(Self::Review),
            "verify" => Ok(Self::Verify),
            "triage" => Ok(Self::Triage),
            "memory" => Ok(Self::Memory),
            "interactive" => Ok(Self::Interactive),
            "other" => Ok(Self::Other),
            other => Err(format!(
                "invalid token_job '{other}'; expected scouting, coding, review, verify, triage, memory, interactive, or other"
            )),
        }
    }

    /// Deterministic fallback when no explicit `token_job` was configured.
    pub fn infer_from_role(role: Option<&str>) -> Self {
        let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::Other;
        };
        let low = r.to_ascii_lowercase();
        if low.contains("scout") || low.contains("explor") || low.contains("research") {
            Self::Scouting
        } else if low.contains("review") || low.contains("audit") {
            Self::Review
        } else if low.contains("verify") || low.contains("test") {
            Self::Verify
        } else if low.contains("triage") || low.contains("lead") || low.contains("coord") {
            Self::Triage
        } else if low.contains("memory")
            || low.contains("dream")
            || low.contains("compact")
            || low.contains("knowledge")
        {
            Self::Memory
        } else if low.contains("chat") || low.contains("interactiv") || low == "cos" {
            Self::Interactive
        } else if low.contains("worker")
            || low.contains("code")
            || low.contains("coder")
            || low.contains("dev")
        {
            Self::Coding
        } else {
            Self::Other
        }
    }

    /// Infer `TokenJob` from `role`, falling back to `agent_id` when `role` is absent or `Other`.
    pub fn infer_from_role_or_agent(role: Option<&str>, agent_id: Option<&str>) -> Self {
        let by_role = Self::infer_from_role(role);
        if by_role != Self::Other {
            return by_role;
        }
        Self::infer_from_role(agent_id)
    }
}

#[async_trait]
pub trait Model: Send + Sync {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[Value],
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String>;

    /// Cancellable variant of [`Model::complete`]; defaults to racing `complete` against `cancel`.
    async fn complete_cancellable(
        &self,
        messages: &[Message],
        tools: &[Value],
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err("cancelled".into()),
            res = self.complete(messages, tools, on_chunk) => res,
        }
    }

    /// Effort-aware variant of [`Model::complete_cancellable`]; defaults to forwarding to
    /// `complete_cancellable`.
    async fn complete_with_effort(
        &self,
        messages: &[Message],
        tools: &[Value],
        effort: Option<ReasoningEffort>,
        cancel: CancellationToken,
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let _ = effort;
        self.complete_cancellable(messages, tools, cancel, on_chunk).await
    }

    /// Optional canonical identifier of the currently active model served by this handle.
    fn model_id(&self) -> Option<String> {
        None
    }

    /// Optional shared mutable active-model slot bound to this model handle so [`TurnForkHook`]
    /// can bind a forked child's `ActiveModelSlot` extension to the exact same slot inside the
    /// forked [`Model`].
    fn active_model_slot(&self) -> Option<crate::plugin::ActiveModelSlot> {
        None
    }

    fn fork(&self) -> Option<Arc<dyn Model>> {
        None
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
}

pub fn schema_for<T: JsonSchema>() -> Value {
    let mut s = schemars::generate::SchemaSettings::draft07();
    (s.meta_schema, s.inline_subschemas) = (None, true);
    s.into_generator().into_root_schema_for::<T>().to_value()
}

/// Action reversibility class for tool governance and UI confirmation gates.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DoorClass {
    Read,
    #[default]
    TwoWay,
    OneWay,
}

impl DoorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::TwoWay => "two_way",
            Self::OneWay => "one_way",
        }
    }

    /// Parses a validated canonical door slug (`"read"`, `"two_way"`, `"one_way"`).
    pub fn from_slug(slug: &str) -> Result<Self, String> {
        match slug {
            "read" => Ok(Self::Read),
            "two_way" => Ok(Self::TwoWay),
            "one_way" => Ok(Self::OneWay),
            other => Err(format!(
                "invalid tool door '{other}' (expected one of: read, two_way, one_way)"
            )),
        }
    }
}
