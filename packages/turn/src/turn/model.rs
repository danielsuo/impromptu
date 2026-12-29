use async_trait::async_trait;
pub use impromptu_core::agent::model::{
    ChunkSink, Message, ModelReply, Part, ReasoningEffort, StreamChunk, TokenJob, ToolCall,
    ToolResult,
};
pub use impromptu_core::tool::DoorClass;
pub use schemars::JsonSchema;
use serde_json::Value;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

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
