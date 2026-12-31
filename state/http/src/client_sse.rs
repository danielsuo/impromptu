//! Outbound SSE framing decoder, bounded jittered reconnect backoff, and
//! resilient `GET /api/v1/events` streaming loop using
//! `reqwest::Response::chunk().await` (no `reqwest` `stream` feature).

use crate::client::{ClientInner, HttpStoreError};
use crate::config::PROTOCOL_VERSION_HEADER;
use crate::sse::{parse_last_event_id, validate_sse_topic, ResyncReason, LAST_EVENT_ID_HEADER};
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    Handle, StoreEvent, WatchFilter, MAX_STORE_FILE_ACTION_BYTES, MAX_WATCH_FILTER_ENTRIES,
};
use impromptu_store::generate_store_secret;
use reqwest::header::{self, HeaderValue};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Default initial reconnect/retry backoff delay (50 ms).
pub const DEFAULT_BACKOFF_INITIAL_MS: u64 = 50;
/// Default maximum reconnect/retry backoff delay (5 s).
pub const DEFAULT_BACKOFF_MAX_MS: u64 = 5_000;
/// Default jitter fraction applied to reconnect/retry backoff (`0.25`).
pub const DEFAULT_BACKOFF_JITTER_RATIO: f64 = 0.25;
/// Hard ceiling on configured backoff delays (5 min).
pub const MAX_BACKOFF_MS: u64 = 300_000;

const MAX_SSE_FRAME_BYTES: usize = MAX_STORE_FILE_ACTION_BYTES + 64 * 1024;
const MAX_SSE_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(crate) const EVENT_STREAM_CHANNEL_CAPACITY: usize = 256;

/// Bounded exponential backoff with jitter for SSE reconnects and idempotent
/// HTTP retries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReconnectBackoff {
    pub initial_ms: u64,
    pub max_ms: u64,
    /// Fractional jitter in `0.0..=1.0` applied symmetrically around the
    /// capped exponential delay and clamped to `1..=max_ms`.
    pub jitter_ratio: f64,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            initial_ms: DEFAULT_BACKOFF_INITIAL_MS,
            max_ms: DEFAULT_BACKOFF_MAX_MS,
            jitter_ratio: DEFAULT_BACKOFF_JITTER_RATIO,
        }
    }
}

impl ReconnectBackoff {
    /// Validates backoff bounds.
    pub fn validate(&self) -> Result<(), HttpStoreError> {
        if self.initial_ms == 0 || self.initial_ms > MAX_BACKOFF_MS {
            return Err(HttpStoreError::Config(format!(
                "backoff.initial_ms must be in 1..={MAX_BACKOFF_MS}"
            )));
        }
        if self.max_ms < self.initial_ms || self.max_ms > MAX_BACKOFF_MS {
            return Err(HttpStoreError::Config(format!(
                "backoff.max_ms must be in {}..={MAX_BACKOFF_MS}",
                self.initial_ms
            )));
        }
        if !self.jitter_ratio.is_finite() || !(0.0..=1.0).contains(&self.jitter_ratio) {
            return Err(HttpStoreError::Config(
                "backoff.jitter_ratio must be finite and in 0.0..=1.0".into(),
            ));
        }
        Ok(())
    }

    /// Computes a strictly bounded delay in `1..=max_ms` for `attempt`.
    pub(crate) fn delay_for(&self, attempt: u32, rng: &mut JitterRng) -> Duration {
        let factor = 1u64 << attempt.min(30);
        let base = self.initial_ms.saturating_mul(factor).min(self.max_ms);
        if self.jitter_ratio <= 0.0 {
            return Duration::from_millis(base.max(1));
        }
        // Map u64 -> [-1.0, 1.0] without external RNG dependencies.
        let unit = (rng.next_u64() >> 11) as f64 / ((1u64 << 53) as f64);
        let delta = (unit * 2.0 - 1.0) * self.jitter_ratio;
        let scaled = (base as f64 * (1.0 + delta)).round();
        let clamped = if scaled.is_finite() {
            scaled.clamp(1.0, self.max_ms as f64) as u64
        } else {
            base
        };
        Duration::from_millis(clamped.clamp(1, self.max_ms))
    }
}

/// Lightweight xorshift64* PRNG strictly for non-cryptographic backoff jitter.
pub(crate) struct JitterRng {
    state: u64,
}

impl JitterRng {
    pub(crate) fn from_entropy() -> Self {
        let seed = generate_store_secret()
            .ok()
            .map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
            .unwrap_or(0x9e37_79b9_7f4a_7c15);
        Self::from_seed(seed)
    }

    pub(crate) fn from_seed(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9e37_79b9_7f4a_7c15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

/// RFC 3986 percent-encoding for URL path segments and query parameter values.
pub(crate) fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Initial `event: hello` payload emitted by `GET /api/v1/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseHello {
    pub store_uid: String,
    pub schema_version: u64,
    pub head_seq: u64,
    pub events_floor_seq: u64,
    pub rev_epoch: String,
}

/// Deterministic `event: resync` payload emitted when incremental SSE replay
/// cannot safely continue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseResync {
    pub store_uid: String,
    pub schema_version: u64,
    pub rev_epoch: String,
    pub requested_since: u64,
    pub head_seq: u64,
    pub events_floor_seq: u64,
    pub max_gap: u64,
    pub reason: ResyncReason,
}

#[derive(Debug, Deserialize)]
struct SseHeartbeatPayload {
    head_seq: u64,
}

/// Typed item yielded by [`HttpEventStream`].
#[derive(Debug, Clone, PartialEq)]
pub enum SseMessage {
    Hello(SseHello),
    Event(StoreEvent),
    Resync(SseResync),
    Heartbeat {
        head_seq: u64,
    },
    /// Terminal non-retryable error (for example `401`, `403`, `400`, `426`).
    Closed(HttpStoreError),
}

/// Options for opening a dedicated filtered SSE stream via
/// `HttpStoreBackend::watch_events`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpWatchOptions {
    pub since_seq: Option<u64>,
    pub store_uid: Option<String>,
    pub schema_version: Option<u64>,
    pub handles: Vec<Handle>,
    pub topics: Vec<String>,
    pub filter: Option<WatchFilter>,
}

impl HttpWatchOptions {
    pub(crate) fn validated(&self) -> Result<Self, HttpStoreError> {
        if self.handles.len() > MAX_WATCH_FILTER_ENTRIES {
            return Err(HttpStoreError::Validation(format!(
                "handles exceeds maximum {MAX_WATCH_FILTER_ENTRIES} entries"
            )));
        }
        if self.topics.len() > MAX_WATCH_FILTER_ENTRIES {
            return Err(HttpStoreError::Validation(format!(
                "topics exceeds maximum {MAX_WATCH_FILTER_ENTRIES} entries"
            )));
        }
        let topics = self
            .topics
            .iter()
            .map(|t| validate_sse_topic(t).map_err(HttpStoreError::Validation))
            .collect::<Result<Vec<_>, _>>()?;
        let store_uid = match self.store_uid.as_deref() {
            None => None,
            Some(raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    return Err(HttpStoreError::Validation(
                        "store_uid must not be empty".into(),
                    ));
                }
                Some(t.to_string())
            }
        };
        let filter = match self.filter.as_ref() {
            None => None,
            Some(f) if f.is_empty() => None,
            Some(f) => Some(f.normalized().map_err(HttpStoreError::Validation)?),
        };
        Ok(Self {
            since_seq: self.since_seq,
            store_uid,
            schema_version: self.schema_version,
            handles: self.handles.clone(),
            topics,
            filter,
        })
    }
}

/// Auto-reconnecting, `Last-Event-ID`-resuming SSE event stream handle.
///
/// Dropping this handle cancels its background streaming task.
pub struct HttpEventStream {
    rx: mpsc::Receiver<SseMessage>,
}

impl HttpEventStream {
    pub(crate) fn new(rx: mpsc::Receiver<SseMessage>) -> Self {
        Self { rx }
    }

    /// Awaits the next SSE message, or `None` once the stream terminates.
    pub async fn recv(&mut self) -> Option<SseMessage> {
        self.rx.recv().await
    }

    /// Returns the next buffered SSE message without blocking.
    pub fn try_recv(&mut self) -> Option<SseMessage> {
        self.rx.try_recv().ok()
    }
}

/// Diagnostics snapshot for the shared background SSE hub stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpSseStats {
    pub connects: u64,
    pub reconnects: u64,
    pub resyncs: u64,
    pub last_event_id: Option<u64>,
    pub last_resync: Option<SseResync>,
}

#[derive(Debug, PartialEq, Eq)]
struct RawSseFrame {
    id: Option<String>,
    event: String,
    data: String,
}

/// Incremental, byte-buffered SSE frame decoder safe against split UTF-8
/// sequences and split `\r\n` line endings across TCP chunks.
struct SseFrameDecoder {
    pending: Vec<u8>,
    cur_id: Option<String>,
    cur_event: Option<String>,
    cur_data: String,
    has_data: bool,
    max_frame_bytes: usize,
}

impl SseFrameDecoder {
    fn new(max_frame_bytes: usize) -> Self {
        Self {
            pending: Vec::new(),
            cur_id: None,
            cur_event: None,
            cur_data: String::new(),
            has_data: false,
            max_frame_bytes: max_frame_bytes.max(1024),
        }
    }

    fn buffered_len(&self) -> usize {
        self.pending
            .len()
            .saturating_add(self.cur_data.len())
            .saturating_add(self.cur_id.as_ref().map_or(0, String::len))
            .saturating_add(self.cur_event.as_ref().map_or(0, String::len))
    }

    fn push_chunk(&mut self, chunk: &[u8]) -> Result<Vec<RawSseFrame>, String> {
        if self.buffered_len().saturating_add(chunk.len()) > self.max_frame_bytes {
            return Err(format!(
                "SSE frame exceeds maximum {} bytes",
                self.max_frame_bytes
            ));
        }
        self.pending.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut start = 0usize;
        while start < self.pending.len() {
            let Some((line_end, next_start)) = find_line_break(&self.pending, start) else {
                break;
            };
            let line = std::str::from_utf8(&self.pending[start..line_end])
                .map_err(|_| "invalid UTF-8 in SSE frame".to_string())?;
            if let Some(frame) = apply_sse_line(
                line,
                &mut self.cur_id,
                &mut self.cur_event,
                &mut self.cur_data,
                &mut self.has_data,
            ) {
                frames.push(frame);
            }
            start = next_start;
        }
        if start > 0 {
            self.pending.drain(..start);
        }
        Ok(frames)
    }
}

fn find_line_break(buf: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut i = start;
    while i < buf.len() {
        match buf[i] {
            b'\n' => return Some((i, i + 1)),
            b'\r' => {
                if i + 1 >= buf.len() {
                    // Wait for the next byte in case `\r\n` straddles a chunk.
                    return None;
                }
                if buf[i + 1] == b'\n' {
                    return Some((i, i + 2));
                }
                return Some((i, i + 1));
            }
            _ => i += 1,
        }
    }
    None
}

fn apply_sse_line(
    line: &str,
    cur_id: &mut Option<String>,
    cur_event: &mut Option<String>,
    cur_data: &mut String,
    has_data: &mut bool,
) -> Option<RawSseFrame> {
    if line.is_empty() {
        let id = cur_id.take();
        let event = cur_event.take().unwrap_or_else(|| "message".to_string());
        let data = std::mem::take(cur_data);
        let emit = *has_data;
        *has_data = false;
        return emit.then_some(RawSseFrame { id, event, data });
    }
    if line.starts_with(':') {
        return None;
    }
    let (field, raw_val) = line.split_once(':').unwrap_or((line, ""));
    let val = raw_val.strip_prefix(' ').unwrap_or(raw_val);
    match field {
        "id" => {
            if !val.contains('\0') {
                *cur_id = Some(val.to_string());
            }
        }
        "event" => *cur_event = Some(val.to_string()),
        "data" => {
            if *has_data {
                cur_data.push('\n');
            }
            cur_data.push_str(val);
            *has_data = true;
        }
        _ => {}
    }
    None
}

fn decode_sse_frame(frame: RawSseFrame) -> Result<Option<SseMessage>, String> {
    let parsed_id = frame
        .id
        .as_deref()
        .map(parse_last_event_id)
        .transpose()
        .map_err(|e| format!("invalid SSE id field: {e}"))?;
    match frame.event.as_str() {
        "hello" => {
            let hello: SseHello = serde_json::from_str(&frame.data)
                .map_err(|e| format!("invalid SSE hello payload: {e}"))?;
            Ok(Some(SseMessage::Hello(hello)))
        }
        "store_event" => {
            let ev: StoreEvent = serde_json::from_str(&frame.data)
                .map_err(|e| format!("invalid SSE store_event payload: {e}"))?;
            if let Some(id) = parsed_id {
                if id != ev.seq {
                    return Err(format!(
                        "SSE store_event id {id} does not match payload seq {}",
                        ev.seq
                    ));
                }
            }
            Ok(Some(SseMessage::Event(ev)))
        }
        "resync" => {
            let resync: SseResync = serde_json::from_str(&frame.data)
                .map_err(|e| format!("invalid SSE resync payload: {e}"))?;
            Ok(Some(SseMessage::Resync(resync)))
        }
        "heartbeat" => {
            let hb: SseHeartbeatPayload = serde_json::from_str(&frame.data)
                .map_err(|e| format!("invalid SSE heartbeat payload: {e}"))?;
            Ok(Some(SseMessage::Heartbeat {
                head_seq: hb.head_seq,
            }))
        }
        // Ignore unknown forward-compatible SSE event kinds.
        _ => Ok(None),
    }
}

struct StreamCursor {
    last_event_id: Option<u64>,
    expected_uid: Option<String>,
    expected_schema: Option<u64>,
}

fn build_events_url(
    base_url: &str,
    api_prefix: &str,
    cursor: &StreamCursor,
    opts: &HttpWatchOptions,
    filter_json: Option<&str>,
) -> String {
    let mut url = format!("{base_url}{api_prefix}/events");
    let mut sep = '?';
    let mut push = |k: &str, v: &str| {
        url.push(sep);
        sep = '&';
        url.push_str(k);
        url.push('=');
        url.push_str(&percent_encode(v));
    };
    if let Some(ref uid) = cursor.expected_uid {
        push("store_uid", uid);
    }
    if let Some(schema) = cursor.expected_schema {
        push("schema_version", &schema.to_string());
    }
    for h in &opts.handles {
        push("handle", &h.to_string());
    }
    for t in &opts.topics {
        push("topic", t);
    }
    if let Some(fj) = filter_json {
        push("filter", fj);
    }
    url
}

pub(crate) enum SseSink {
    Hub,
    Channel(mpsc::Sender<SseMessage>),
}

impl SseSink {
    fn is_closed(&self) -> bool {
        match self {
            Self::Hub => false,
            Self::Channel(tx) => tx.is_closed(),
        }
    }

    async fn closed(&self) {
        match self {
            Self::Hub => std::future::pending().await,
            Self::Channel(tx) => tx.closed().await,
        }
    }

    async fn emit(&self, inner: &ClientInner, msg: SseMessage) -> bool {
        match self {
            Self::Hub => {
                match msg {
                    SseMessage::Hello(hello) => {
                        let mut stats = lock_or_recover(&inner.sse_stats);
                        if stats.connects > 0 {
                            stats.reconnects = stats.reconnects.saturating_add(1);
                        }
                        stats.connects = stats.connects.saturating_add(1);
                        if stats.last_event_id.is_none() {
                            stats.last_event_id = Some(hello.head_seq);
                        }
                    }
                    SseMessage::Event(ev) => {
                        {
                            let mut stats = lock_or_recover(&inner.sse_stats);
                            stats.last_event_id = Some(ev.seq);
                        }
                        inner.hub.notify_events(ev.seq, std::slice::from_ref(&ev));
                    }
                    SseMessage::Resync(resync) => {
                        let head_seq = resync.head_seq;
                        let reason = resync.reason;
                        {
                            let mut stats = lock_or_recover(&inner.sse_stats);
                            stats.resyncs = stats.resyncs.saturating_add(1);
                            stats.last_event_id = Some(head_seq);
                            stats.last_resync = Some(resync);
                        }
                        if matches!(
                            reason,
                            ResyncReason::StoreChanged | ResyncReason::SchemaChanged
                        ) {
                            inner.invalidate_ensured_tables();
                        }
                        inner.hub.notify(head_seq, &BTreeSet::new(), true);
                    }
                    SseMessage::Heartbeat { head_seq } => {
                        let mut stats = lock_or_recover(&inner.sse_stats);
                        stats.last_event_id =
                            Some(stats.last_event_id.map_or(head_seq, |c| c.max(head_seq)));
                    }
                    SseMessage::Closed(_) => {
                        inner.hub.close();
                        return false;
                    }
                }
                true
            }
            Self::Channel(tx) => tx.send(msg).await.is_ok(),
        }
    }
}

fn is_sse_retryable(err: &HttpStoreError) -> bool {
    err.is_retryable() || matches!(err, HttpStoreError::Server { status, .. } if *status >= 500)
}

async fn read_bounded_body(
    resp: &mut reqwest::Response,
    limit: usize,
    timeout: Duration,
) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < limit {
        let Ok(Ok(Some(chunk))) = tokio::time::timeout(timeout, resp.chunk()).await else {
            break;
        };
        let remaining = limit.saturating_sub(out.len());
        let take = chunk.len().min(remaining);
        out.extend_from_slice(&chunk[..take]);
        if chunk.len() > remaining {
            break;
        }
    }
    out
}

enum StreamPass {
    Retry { saw_hello: bool },
    Terminal(HttpStoreError),
    Stop,
}

async fn run_single_sse_pass(
    inner: &ClientInner,
    endpoint_idx: usize,
    api_prefix: &str,
    cursor: &mut StreamCursor,
    opts: &HttpWatchOptions,
    filter_json: Option<&str>,
    sink: &SseSink,
) -> StreamPass {
    let base_url = &inner.endpoints[endpoint_idx];
    let url = build_events_url(base_url, api_prefix, cursor, opts, filter_json);
    let mut req = inner
        .http
        .get(&url)
        .header(header::AUTHORIZATION, inner.auth_header.clone())
        .header(
            header::ACCEPT,
            HeaderValue::from_static("text/event-stream"),
        )
        .header(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"))
        .header(
            PROTOCOL_VERSION_HEADER,
            HeaderValue::from(inner.config.protocol_version),
        );
    if let Some(ref st_hdr) = inner.scope_token_header {
        req = req.header(crate::scopes::SCOPE_TOKEN_HEADER, st_hdr.clone());
    }
    if let Some(seq) = cursor.last_event_id {
        req = req.header(LAST_EVENT_ID_HEADER, HeaderValue::from(seq));
    }

    let send_res = tokio::select! {
        biased;
        () = inner.stop.cancelled() => return StreamPass::Stop,
        () = sink.closed() => return StreamPass::Stop,
        res = tokio::time::timeout(inner.config.request_timeout, req.send()) => res,
    };
    let mut resp = match send_res {
        Ok(Ok(r)) => r,
        Ok(Err(_)) | Err(_) => return StreamPass::Retry { saw_hello: false },
    };

    let status = resp.status();
    if status != StatusCode::OK {
        let body = read_bounded_body(
            &mut resp,
            MAX_SSE_ERROR_BODY_BYTES,
            inner.config.request_timeout,
        )
        .await;
        let err = inner.map_http_error(status, &body);
        return if is_sse_retryable(&err) {
            StreamPass::Retry { saw_hello: false }
        } else {
            StreamPass::Terminal(err)
        };
    }

    let mut decoder = SseFrameDecoder::new(MAX_SSE_FRAME_BYTES);
    let mut saw_hello = false;
    loop {
        let next = tokio::select! {
            biased;
            () = inner.stop.cancelled() => return StreamPass::Stop,
            () = sink.closed() => return StreamPass::Stop,
            res = tokio::time::timeout(inner.config.sse_idle_timeout, resp.chunk()) => res,
        };
        let chunk = match next {
            Ok(Ok(Some(bytes))) => bytes,
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => return StreamPass::Retry { saw_hello },
        };
        let frames = match decoder.push_chunk(&chunk) {
            Ok(f) => f,
            Err(msg) => {
                return StreamPass::Terminal(HttpStoreError::Protocol(inner.redact(&msg)));
            }
        };
        for raw in frames {
            let decoded = match decode_sse_frame(raw) {
                Ok(Some(msg)) => msg,
                Ok(None) => continue,
                Err(msg) => {
                    return StreamPass::Terminal(HttpStoreError::Protocol(inner.redact(&msg)));
                }
            };
            match &decoded {
                SseMessage::Hello(hello) => {
                    // `hello` omits `id:`: seed cursor only when uninitialized
                    // so a mid-replay disconnect never skips undelivered events,
                    // while a disconnect before the first event resumes cleanly.
                    if cursor.last_event_id.is_none() {
                        cursor.last_event_id = Some(hello.head_seq);
                    }
                    if cursor.expected_uid.is_none() {
                        cursor.expected_uid = Some(hello.store_uid.clone());
                    }
                    if cursor.expected_schema.is_none() {
                        cursor.expected_schema = Some(hello.schema_version);
                    }
                    saw_hello = true;
                    inner.set_active_endpoint(endpoint_idx);
                }
                SseMessage::Event(ev) => {
                    if cursor.last_event_id.is_some_and(|cur| ev.seq <= cur) {
                        continue;
                    }
                    cursor.last_event_id = Some(ev.seq);
                }
                SseMessage::Resync(resync) => {
                    cursor.last_event_id = Some(resync.head_seq);
                    cursor.expected_uid = Some(resync.store_uid.clone());
                    cursor.expected_schema = Some(resync.schema_version);
                }
                SseMessage::Heartbeat { head_seq } => {
                    cursor.last_event_id =
                        Some(cursor.last_event_id.map_or(*head_seq, |c| c.max(*head_seq)));
                }
                SseMessage::Closed(_) => {}
            }
            if !sink.emit(inner, decoded).await {
                return StreamPass::Stop;
            }
        }
    }
}

pub(crate) async fn run_sse_loop(inner: Arc<ClientInner>, opts: HttpWatchOptions, sink: SseSink) {
    let filter_json = match opts.filter.as_ref() {
        None => None,
        Some(f) => match serde_json::to_string(f) {
            Ok(s) => Some(s),
            Err(e) => {
                let _ = sink
                    .emit(
                        &inner,
                        SseMessage::Closed(HttpStoreError::Validation(
                            inner.redact(&e.to_string()),
                        )),
                    )
                    .await;
                return;
            }
        },
    };
    let mut cursor = StreamCursor {
        last_event_id: opts.since_seq,
        expected_uid: opts.store_uid.clone(),
        expected_schema: opts.schema_version,
    };
    let mut rng = JitterRng::from_entropy();
    let mut attempt = 0u32;
    let mut endpoint_idx = inner.active_endpoint();
    let endpoint_count = inner.endpoints.len();

    while !inner.stop.is_cancelled() && !sink.is_closed() {
        let hs = tokio::select! {
            biased;
            () = inner.stop.cancelled() => return,
            () = sink.closed() => return,
            res = inner.ensure_handshake() => res,
        };
        let api_prefix = match hs {
            Ok(state) => {
                if matches!(sink, SseSink::Hub) && cursor.last_event_id.is_none() {
                    if let Some((uid, seq)) = state.initial_sync {
                        cursor.last_event_id = Some(seq);
                        if cursor.expected_uid.is_none() && !uid.is_empty() {
                            cursor.expected_uid = Some(uid);
                        }
                    }
                }
                state.api_prefix
            }
            Err(err) if is_sse_retryable(&err) => {
                if inner.reconnect_stop.is_cancelled() {
                    return;
                }
                let delay = inner.config.backoff.delay_for(attempt, &mut rng);
                attempt = attempt.saturating_add(1);
                tokio::select! {
                    biased;
                    () = inner.stop.cancelled() => return,
                    () = inner.reconnect_stop.cancelled() => return,
                    () = sink.closed() => return,
                    () = tokio::time::sleep(delay) => continue,
                }
            }
            Err(err) => {
                let _ = sink.emit(&inner, SseMessage::Closed(err)).await;
                return;
            }
        };

        let pass_started = tokio::time::Instant::now();
        match run_single_sse_pass(
            &inner,
            endpoint_idx,
            &api_prefix,
            &mut cursor,
            &opts,
            filter_json.as_deref(),
            &sink,
        )
        .await
        {
            StreamPass::Stop => return,
            StreamPass::Terminal(err) => {
                let _ = sink.emit(&inner, SseMessage::Closed(err)).await;
                return;
            }
            StreamPass::Retry { saw_hello } => {
                if inner.stop.is_cancelled() || inner.reconnect_stop.is_cancelled() {
                    return;
                }
                let min_healthy = Duration::from_millis(inner.config.backoff.initial_ms);
                if saw_hello && pass_started.elapsed() >= min_healthy {
                    attempt = 0;
                }
                endpoint_idx = (endpoint_idx + 1) % endpoint_count;
                // Probe remaining failover replicas promptly once per cycle,
                // then sleep with bounded jittered backoff.
                let immediate_failover =
                    endpoint_count > 1 && (attempt as usize) < endpoint_count - 1;
                if !immediate_failover {
                    let delay = inner.config.backoff.delay_for(attempt, &mut rng);
                    tokio::select! {
                        biased;
                        () = inner.stop.cancelled() => return,
                        () = inner.reconnect_stop.cancelled() => return,
                        () = sink.closed() => return,
                        () = tokio::time::sleep(delay) => {}
                    }
                }
                attempt = attempt.saturating_add(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_handles_split_utf8_crlf_comments_and_multiline_data() {
        let payload = ": keepalive\r\nid: 7\r\nevent: note\r\ndata: {\"msg\":\"héllo\r\ndata: 世界\"}\r\n\r\n";
        let mut dec = SseFrameDecoder::new(4096);
        let mut out = Vec::new();
        for byte in payload.as_bytes() {
            match dec.push_chunk(std::slice::from_ref(byte)) {
                Ok(frames) => out.extend(frames),
                Err(e) => panic!("unexpected decode error: {e}"),
            }
        }
        assert_eq!(
            out,
            vec![RawSseFrame {
                id: Some("7".into()),
                event: "note".into(),
                data: "{\"msg\":\"héllo\n世界\"}".into(),
            }]
        );
    }

    #[test]
    fn decoder_rejects_oversized_frame() {
        let mut dec = SseFrameDecoder::new(1024);
        let big = vec![b'a'; 1025];
        assert!(dec.push_chunk(&big).is_err());
    }

    #[test]
    fn backoff_stays_strictly_bounded_across_attempts() {
        let backoff = ReconnectBackoff {
            initial_ms: 10,
            max_ms: 250,
            jitter_ratio: 0.5,
        };
        assert!(backoff.validate().is_ok());
        let mut rng = JitterRng::from_seed(42);
        for attempt in 0..64 {
            let d = backoff.delay_for(attempt, &mut rng);
            assert!(d >= Duration::from_millis(1));
            assert!(d <= Duration::from_millis(250));
        }
        let bad = ReconnectBackoff {
            initial_ms: 100,
            max_ms: 50,
            jitter_ratio: 0.0,
        };
        assert!(bad.validate().is_err());
        let nan = ReconnectBackoff {
            initial_ms: 10,
            max_ms: 50,
            jitter_ratio: f64::NAN,
        };
        assert!(nan.validate().is_err());
    }
}
