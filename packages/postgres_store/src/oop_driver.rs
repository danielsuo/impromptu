//! Out-of-process [`PgDriver`] bridge (`impromptu-postgres-store driver`).
//!
//! Lets a host binary compiled without the `postgres-client` feature run a real
//! in-process [`crate::PostgresBackend`] (preserving `is_remote_rpc() == false`,
//! `is_distributed() == true`, `advance_after_cursor`, `STORE_PRINCIPAL` commits,
//! `StoreHooks`, `GraphSchemaRegistry`, and in-process store-scoped plugins) over
//! a single pooled, parent-bound `impromptu-postgres-store driver` subprocess.
//!
//! Credentials never appear in `argv`: the validated [`PostgresConfig`] travels
//! strictly in the initial `open` frame over the private stdin pipe, and all
//! errors are scrubbed with [`redact_uri_passwords_in_text`].

use crate::config::{ChannelBindingMode, PoolerMode, PostgresConfig, SecretPassword, SslMode};
use crate::driver::{
    PgDriver, PgError, PgIsolation, PgListener, PgNotification, PgRow, PgTx, PgValue,
    StatementCacheStats,
};
use async_trait::async_trait;
use crate::local_io::{arm_parent_death_signal, ChildProcessGroup};
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    redact_uri_passwords_in_text, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
    STORE_PLUGIN_ROOTS_ENV, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::{mpsc, oneshot, OnceCell};
use tokio_util::sync::CancellationToken;

/// Maximum rows emitted per streamed `rows` chunk frame (keeps pipe lines bounded
/// even when scanning large ORM tables).
const QUERY_ROW_CHUNK_SIZE: usize = 2_048;
/// Soft byte budget per streamed `rows` chunk (always emits at least one row).
const QUERY_CHUNK_SOFT_BYTES: usize = 2 * 1024 * 1024;
/// Hard ceiling on a single NDJSON line (accommodates a 16 MiB hex-encoded blob
/// plus JSON framing overhead).
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const IO_BUF_BYTES: usize = 64 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireFloat {
    N(f64),
    Bits(u64),
}

impl From<f64> for WireFloat {
    fn from(v: f64) -> Self {
        if v.is_finite() {
            Self::N(v)
        } else {
            Self::Bits(v.to_bits())
        }
    }
}

impl From<WireFloat> for f64 {
    fn from(w: WireFloat) -> Self {
        match w {
            WireFloat::N(v) => v,
            WireFloat::Bits(b) => f64::from_bits(b),
        }
    }
}

/// Compact, type-affinity-preserving wire encoding of [`PgValue`].
#[derive(Debug, Serialize, Deserialize)]
enum WireValue {
    #[serde(rename = "b")]
    Bool(Option<bool>),
    #[serde(rename = "i")]
    Int64(Option<i64>),
    #[serde(rename = "f")]
    Float64(Option<WireFloat>),
    #[serde(rename = "t")]
    Text(Option<String>),
    #[serde(rename = "x")]
    BytesHex(Option<String>),
    #[serde(rename = "j")]
    Jsonb(Option<Value>),
    #[serde(rename = "a")]
    TextArray(Vec<String>),
}

impl WireValue {
    fn from_pg(v: &PgValue) -> Self {
        match v {
            PgValue::Bool(b) => Self::Bool(*b),
            PgValue::Int64(i) => Self::Int64(*i),
            PgValue::Float64(f) => Self::Float64(f.map(WireFloat::from)),
            PgValue::Text(t) => Self::Text(t.clone()),
            PgValue::Bytes(b) => Self::BytesHex(b.as_deref().map(hex::encode)),
            PgValue::Jsonb(j) => Self::Jsonb(j.clone()),
            PgValue::TextArray(a) => Self::TextArray(a.clone()),
        }
    }

    fn from_pg_owned(v: PgValue) -> Self {
        match v {
            PgValue::Bool(b) => Self::Bool(b),
            PgValue::Int64(i) => Self::Int64(i),
            PgValue::Float64(f) => Self::Float64(f.map(WireFloat::from)),
            PgValue::Text(t) => Self::Text(t),
            PgValue::Bytes(b) => Self::BytesHex(b.map(hex::encode)),
            PgValue::Jsonb(j) => Self::Jsonb(j),
            PgValue::TextArray(a) => Self::TextArray(a),
        }
    }

    fn into_pg(self) -> Result<PgValue, PgError> {
        Ok(match self {
            Self::Bool(b) => PgValue::Bool(b),
            Self::Int64(i) => PgValue::Int64(i),
            Self::Float64(f) => PgValue::Float64(f.map(f64::from)),
            Self::Text(t) => PgValue::Text(t),
            Self::BytesHex(Some(h)) => {
                PgValue::Bytes(Some(hex::decode(h).map_err(|e| {
                    PgError::Query(format!("invalid hex bytes from driver: {e}"))
                })?))
            }
            Self::BytesHex(None) => PgValue::Bytes(None),
            Self::Jsonb(j) => PgValue::Jsonb(j),
            Self::TextArray(a) => PgValue::TextArray(a),
        })
    }

    fn approx_bytes(&self) -> usize {
        match self {
            Self::Bool(_) | Self::Int64(_) | Self::Float64(_) => 16,
            Self::Text(Some(s)) | Self::BytesHex(Some(s)) => s.len() + 8,
            Self::Text(None) | Self::BytesHex(None) | Self::Jsonb(None) => 8,
            Self::Jsonb(Some(v)) => approx_json_bytes(v) + 8,
            Self::TextArray(a) => a.iter().map(|s| s.len() + 4).sum::<usize>() + 8,
        }
    }
}

fn approx_json_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 5,
        Value::Number(_) => 16,
        Value::String(s) => s.len() + 2,
        Value::Array(items) => {
            items
                .iter()
                .map(|x| approx_json_bytes(x) + 1)
                .sum::<usize>()
                + 2
        }
        Value::Object(map) => {
            map.iter()
                .map(|(k, x)| k.len() + approx_json_bytes(x) + 4)
                .sum::<usize>()
                + 2
        }
    }
}

struct WireSecret(zeroize::Zeroizing<String>);

impl Serialize for WireSecret {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0.as_str())
    }
}

impl<'de> Deserialize<'de> for WireSecret {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|s| Self(zeroize::Zeroizing::new(s)))
    }
}

/// Private wire mirror of [`PostgresConfig`] sent solely over the child driver's
/// stdin pipe so [`PostgresConfig`] itself never exposes a public `Serialize`
/// impl that could accidentally emit `password` into logs or UI JSON.
#[derive(Serialize, Deserialize)]
struct WireConfig {
    host: String,
    port: u16,
    user: Option<String>,
    password: Option<WireSecret>,
    dbname: Option<String>,
    options: Option<String>,
    application_name: String,
    ssl_mode: SslMode,
    ssl_root_cert: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_insecure_tls: bool,
    channel_binding: ChannelBindingMode,
    pooler_mode: PoolerMode,
    statement_cache_capacity: usize,
    max_connections: usize,
    connect_timeout_ms: u64,
    keepalive_idle_ms: u64,
    pg_schema: String,
    scope: String,
    notify_channel: String,
    listen_enabled: bool,
    listen_direct_url: Option<String>,
    listen_reconnect_base_ms: u64,
    listen_reconnect_max_ms: u64,
    catchup_poll_ms: Option<u64>,
}

impl From<&PostgresConfig> for WireConfig {
    fn from(c: &PostgresConfig) -> Self {
        let ms = |d: std::time::Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        Self {
            host: c.host.clone(),
            port: c.port,
            user: c.user.clone(),
            password: c
                .password()
                .map(|p| WireSecret(zeroize::Zeroizing::new(p.to_string()))),
            dbname: c.dbname.clone(),
            options: c.options.clone(),
            application_name: c.application_name.clone(),
            ssl_mode: c.ssl_mode,
            ssl_root_cert: c.ssl_root_cert.clone(),
            allow_insecure_tls: c.allow_insecure_tls,
            channel_binding: c.channel_binding,
            pooler_mode: c.pooler_mode,
            statement_cache_capacity: c.statement_cache_capacity,
            max_connections: c.max_connections,
            connect_timeout_ms: ms(c.connect_timeout),
            keepalive_idle_ms: ms(c.keepalive_idle),
            pg_schema: c.pg_schema.clone(),
            scope: c.scope.clone(),
            notify_channel: c.notify_channel.clone(),
            listen_enabled: c.listen_enabled,
            listen_direct_url: c.listen_direct_url.clone(),
            listen_reconnect_base_ms: ms(c.listen_reconnect_base),
            listen_reconnect_max_ms: ms(c.listen_reconnect_max),
            catchup_poll_ms: c.catchup_poll_interval.map(ms),
        }
    }
}

impl From<WireConfig> for PostgresConfig {
    fn from(w: WireConfig) -> Self {
        use std::time::Duration;
        Self {
            host: w.host,
            port: w.port,
            user: w.user,
            password: w.password.map(|p| SecretPassword::new(p.0.as_str())),
            dbname: w.dbname,
            options: w.options,
            application_name: w.application_name,
            ssl_mode: w.ssl_mode,
            ssl_root_cert: w.ssl_root_cert,
            allow_insecure_tls: w.allow_insecure_tls,
            channel_binding: w.channel_binding,
            pooler_mode: w.pooler_mode,
            statement_cache_capacity: w.statement_cache_capacity,
            max_connections: w.max_connections,
            connect_timeout: Duration::from_millis(w.connect_timeout_ms),
            keepalive_idle: Duration::from_millis(w.keepalive_idle_ms),
            pg_schema: w.pg_schema,
            scope: w.scope,
            notify_channel: w.notify_channel,
            listen_enabled: w.listen_enabled,
            listen_direct_url: w.listen_direct_url,
            listen_reconnect_base: Duration::from_millis(w.listen_reconnect_base_ms),
            listen_reconnect_max: Duration::from_millis(w.listen_reconnect_max_ms),
            catchup_poll_interval: w.catchup_poll_ms.map(Duration::from_millis),
            // Kept off WireConfig to preserve driver-bridge wire JSON compatibility;
            // ListenState runs in-process inside the host.
            poll_ms_explicit: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireIsolation {
    ReadCommitted,
    RepeatableRead,
}

impl From<PgIsolation> for WireIsolation {
    fn from(i: PgIsolation) -> Self {
        match i {
            PgIsolation::ReadCommitted => Self::ReadCommitted,
            PgIsolation::RepeatableRead => Self::RepeatableRead,
        }
    }
}

impl From<WireIsolation> for PgIsolation {
    fn from(i: WireIsolation) -> Self {
        match i {
            WireIsolation::ReadCommitted => Self::ReadCommitted,
            WireIsolation::RepeatableRead => Self::RepeatableRead,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "msg", rename_all = "snake_case")]
enum WireError {
    UniqueViolation(String),
    SerializationFailure(String),
    UndefinedTable(String),
    ConnectionClosed(String),
    Query(String),
}

impl From<PgError> for WireError {
    fn from(e: PgError) -> Self {
        match e {
            PgError::UniqueViolation(m) => Self::UniqueViolation(redact_uri_passwords_in_text(&m)),
            PgError::SerializationFailure(m) => {
                Self::SerializationFailure(redact_uri_passwords_in_text(&m))
            }
            PgError::UndefinedTable(m) => Self::UndefinedTable(redact_uri_passwords_in_text(&m)),
            PgError::ConnectionClosed(m) => {
                Self::ConnectionClosed(redact_uri_passwords_in_text(&m))
            }
            PgError::Query(m) => Self::Query(redact_uri_passwords_in_text(&m)),
        }
    }
}

impl From<WireError> for PgError {
    fn from(e: WireError) -> Self {
        match e {
            WireError::UniqueViolation(m) => Self::UniqueViolation(m),
            WireError::SerializationFailure(m) => Self::SerializationFailure(m),
            WireError::UndefinedTable(m) => Self::UndefinedTable(m),
            WireError::ConnectionClosed(m) => Self::ConnectionClosed(m),
            WireError::Query(m) => Self::Query(m),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct DriverReq {
    id: u64,
    #[serde(flatten)]
    op: DriverOp,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum DriverOp {
    Open {
        config: Box<WireConfig>,
    },
    Query {
        sql: String,
        params: Vec<WireValue>,
    },
    Execute {
        sql: String,
        params: Vec<WireValue>,
    },
    BeginTx {
        isolation: WireIsolation,
    },
    TxQuery {
        tx_id: u64,
        sql: String,
        params: Vec<WireValue>,
    },
    TxExecute {
        tx_id: u64,
        sql: String,
        params: Vec<WireValue>,
    },
    TxBatch {
        tx_id: u64,
        sql: String,
    },
    TxCommit {
        tx_id: u64,
    },
    TxRollback {
        tx_id: u64,
    },
    Listen {
        listen_id: u64,
        channel: String,
    },
    Unlisten {
        listen_id: u64,
    },
    Close,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DriverResp {
    Ok {
        id: u64,
    },
    Count {
        id: u64,
        n: u64,
    },
    Handle {
        id: u64,
        handle: u64,
    },
    RowsChunk {
        id: u64,
        rows: Vec<Vec<WireValue>>,
    },
    RowsDone {
        id: u64,
    },
    Err {
        id: u64,
        error: WireError,
    },
    Notify {
        listen_id: u64,
        channel: String,
        payload: String,
    },
    ListenClosed {
        listen_id: u64,
        error: WireError,
    },
}

enum ClientReply {
    Ok,
    Count(u64),
    Handle(u64),
    Rows(Vec<PgRow>),
    Err(PgError),
}

struct PendingCall {
    rows: Vec<PgRow>,
    tx: oneshot::Sender<ClientReply>,
}

/// Cancel-safe bounded NDJSON line reader: appends to `buf` across `select!`
/// cancellations; callers MUST call `buf.clear()` after consuming `Ok(true)`.
async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
) -> Result<bool, String> {
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| format!("postgres driver pipe read error: {e}"))?;
        if available.is_empty() {
            return Ok(!buf.is_empty());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > MAX_FRAME_BYTES {
                return Err(format!(
                    "postgres driver frame exceeded {MAX_FRAME_BYTES} bytes"
                ));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return Ok(true);
        }
        let len = available.len();
        if buf.len() + len > MAX_FRAME_BYTES {
            return Err(format!(
                "postgres driver frame exceeded {MAX_FRAME_BYTES} bytes"
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

fn encode_line<T: Serialize>(msg: &T) -> Result<Vec<u8>, PgError> {
    let mut out = serde_json::to_vec(msg)
        .map_err(|e| PgError::Query(format!("encode postgres driver frame: {e}")))?;
    if out.len() > MAX_FRAME_BYTES {
        return Err(PgError::Query(format!(
            "postgres driver frame exceeds {MAX_FRAME_BYTES} bytes ({})",
            out.len()
        )));
    }
    out.push(b'\n');
    Ok(out)
}

fn decode_wire_row(raw: Vec<WireValue>) -> Result<PgRow, PgError> {
    let mut vals = Vec::with_capacity(raw.len());
    for v in raw {
        vals.push(v.into_pg()?);
    }
    Ok(PgRow::new(vals))
}

fn decode_wire_params(raw: Vec<WireValue>) -> Result<Vec<PgValue>, PgError> {
    raw.into_iter().map(WireValue::into_pg).collect()
}

type ListenerMap = HashMap<u64, mpsc::UnboundedSender<Result<PgNotification, PgError>>>;

struct DriverConn {
    out_tx: mpsc::UnboundedSender<Vec<u8>>,
    pending: Arc<Mutex<HashMap<u64, PendingCall>>>,
    listeners: Arc<Mutex<ListenerMap>>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
    group: Mutex<Option<ChildProcessGroup>>,
}

impl DriverConn {
    fn spawn_io<R, W>(reader: R, writer: W, group: Option<ChildProcessGroup>) -> Arc<Self>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let pending: Arc<Mutex<HashMap<u64, PendingCall>>> = Arc::new(Mutex::new(HashMap::new()));
        let listeners: Arc<Mutex<ListenerMap>> = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));

        tokio::spawn(async move {
            let mut bw = BufWriter::with_capacity(IO_BUF_BYTES, writer);
            while let Some(first) = out_rx.recv().await {
                if bw.write_all(&first).await.is_err() {
                    break;
                }
                while let Ok(more) = out_rx.try_recv() {
                    if bw.write_all(&more).await.is_err() {
                        return;
                    }
                }
                if bw.flush().await.is_err() {
                    break;
                }
            }
            let _ = bw.shutdown().await;
        });

        let p_rd = Arc::clone(&pending);
        let l_rd = Arc::clone(&listeners);
        let c_rd = Arc::clone(&closed);
        tokio::spawn(async move {
            let mut br = BufReader::with_capacity(IO_BUF_BYTES, reader);
            let mut buf = Vec::new();
            let reason = loop {
                match read_bounded_line(&mut br, &mut buf).await {
                    Ok(false) => break "out-of-process postgres driver closed stdout".to_string(),
                    Err(e) => break redact_uri_passwords_in_text(&e),
                    Ok(true) => {
                        if buf.iter().all(u8::is_ascii_whitespace) {
                            buf.clear();
                            continue;
                        }
                        let parsed = serde_json::from_slice::<DriverResp>(&buf);
                        buf.clear();
                        let resp = match parsed {
                            Ok(r) => r,
                            Err(e) => {
                                break format!("decode postgres driver response: {e}");
                            }
                        };
                        dispatch_client_resp(resp, &p_rd, &l_rd);
                    }
                }
            };
            c_rd.store(true, Ordering::Release);
            for (_, call) in lock_or_recover(&p_rd).drain() {
                let _ = call
                    .tx
                    .send(ClientReply::Err(PgError::ConnectionClosed(reason.clone())));
            }
            for (_, ltx) in lock_or_recover(&l_rd).drain() {
                let _ = ltx.send(Err(PgError::ConnectionClosed(reason.clone())));
            }
        });

        Arc::new(Self {
            out_tx,
            pending,
            listeners,
            next_id: AtomicU64::new(1),
            closed,
            group: Mutex::new(group),
        })
    }

    async fn call(&self, op: DriverOp) -> Result<ClientReply, PgError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let line = encode_line(&DriverReq { id, op })?;
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = lock_or_recover(&self.pending);
            if self.closed.load(Ordering::Acquire) {
                return Err(PgError::ConnectionClosed(
                    "out-of-process postgres driver is closed".into(),
                ));
            }
            guard.insert(
                id,
                PendingCall {
                    rows: Vec::new(),
                    tx,
                },
            );
        }
        if self.out_tx.send(line).is_err() {
            lock_or_recover(&self.pending).remove(&id);
            return Err(PgError::ConnectionClosed(
                "out-of-process postgres driver stdin closed".into(),
            ));
        }
        match rx.await {
            Ok(ClientReply::Err(e)) => Err(e),
            Ok(reply) => Ok(reply),
            Err(_) => Err(PgError::ConnectionClosed(
                "out-of-process postgres driver disconnected".into(),
            )),
        }
    }

    fn send_fire_and_forget(&self, op: DriverOp) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(line) = encode_line(&DriverReq { id: 0, op }) {
            let _ = self.out_tx.send(line);
        }
    }

    async fn shutdown(&self) {
        if !self.closed.load(Ordering::Acquire) {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                self.call(DriverOp::Close),
            )
            .await;
            self.closed.store(true, Ordering::Release);
        }
        let group = lock_or_recover(&self.group).take();
        if let Some(mut g) = group {
            g.signal_term();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
            while std::time::Instant::now() < deadline {
                if matches!(g.try_wait(), Ok(Some(_))) {
                    g.disarm();
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
            g.kill_group();
            let _ = g.wait();
            g.disarm();
        }
    }
}

fn dispatch_client_resp(
    resp: DriverResp,
    pending: &Mutex<HashMap<u64, PendingCall>>,
    listeners: &Mutex<ListenerMap>,
) {
    match resp {
        DriverResp::Ok { id } => {
            if let Some(c) = lock_or_recover(pending).remove(&id) {
                let _ = c.tx.send(ClientReply::Ok);
            }
        }
        DriverResp::Count { id, n } => {
            if let Some(c) = lock_or_recover(pending).remove(&id) {
                let _ = c.tx.send(ClientReply::Count(n));
            }
        }
        DriverResp::Handle { id, handle } => {
            if let Some(c) = lock_or_recover(pending).remove(&id) {
                let _ = c.tx.send(ClientReply::Handle(handle));
            }
        }
        DriverResp::RowsChunk { id, rows } => {
            let decoded: Result<Vec<PgRow>, PgError> =
                rows.into_iter().map(decode_wire_row).collect();
            let mut guard = lock_or_recover(pending);
            match decoded {
                Ok(mut chunk) => {
                    if let Some(c) = guard.get_mut(&id) {
                        c.rows.append(&mut chunk);
                    }
                }
                Err(err) => {
                    if let Some(c) = guard.remove(&id) {
                        let _ = c.tx.send(ClientReply::Err(err));
                    }
                }
            }
        }
        DriverResp::RowsDone { id } => {
            if let Some(c) = lock_or_recover(pending).remove(&id) {
                let _ = c.tx.send(ClientReply::Rows(c.rows));
            }
        }
        DriverResp::Err { id, error } => {
            if let Some(c) = lock_or_recover(pending).remove(&id) {
                let _ = c.tx.send(ClientReply::Err(error.into()));
            }
        }
        DriverResp::Notify {
            listen_id,
            channel,
            payload,
        } => {
            if let Some(tx) = lock_or_recover(listeners).get(&listen_id) {
                let _ = tx.send(Ok(PgNotification { channel, payload }));
            }
        }
        DriverResp::ListenClosed { listen_id, error } => {
            if let Some(tx) = lock_or_recover(listeners).remove(&listen_id) {
                let _ = tx.send(Err(error.into()));
            }
        }
    }
}

/// [`PgDriver`] backed by a single parent-bound `impromptu-postgres-store driver`
/// child process (spawned lazily on the owning [`crate::PostgresBackend`] runtime).
pub struct OopPgDriver {
    program: PathBuf,
    prefix_args: Vec<String>,
    cfg: PostgresConfig,
    conn: OnceCell<Arc<DriverConn>>,
}

impl OopPgDriver {
    /// Creates a driver targeting `program` (invoked as `<program> <prefix_args...> driver`).
    pub fn new(
        program: PathBuf,
        prefix_args: Vec<String>,
        cfg: PostgresConfig,
    ) -> Result<Self, String> {
        cfg.validate_tls_policy()?;
        if !program.is_file() {
            return Err(format!(
                "out-of-process postgres driver binary not found: '{}'",
                program.display()
            ));
        }
        Ok(Self {
            program,
            prefix_args,
            cfg,
            conn: OnceCell::new(),
        })
    }

    /// Connects an [`OopPgDriver`] over an arbitrary async duplex pair (for hermetic tests).
    pub async fn connect_io<R, W>(reader: R, writer: W, cfg: PostgresConfig) -> Result<Self, String>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let conn = DriverConn::spawn_io(reader, writer, None);
        open_handshake(&conn, &cfg).await.map_err(String::from)?;
        let cell = OnceCell::new();
        let _ = cell.set(conn);
        Ok(Self {
            program: PathBuf::new(),
            prefix_args: Vec::new(),
            cfg,
            conn: cell,
        })
    }

    async fn ensure_conn(&self) -> Result<&Arc<DriverConn>, PgError> {
        self.conn
            .get_or_try_init(|| async {
                spawn_driver_conn(&self.program, &self.prefix_args, &self.cfg).await
            })
            .await
    }
}

async fn open_handshake(conn: &DriverConn, cfg: &PostgresConfig) -> Result<(), PgError> {
    match conn
        .call(DriverOp::Open {
            config: Box::new(WireConfig::from(cfg)),
        })
        .await?
    {
        ClientReply::Ok => Ok(()),
        _ => Err(PgError::Query(
            "unexpected response to postgres driver open".into(),
        )),
    }
}

async fn spawn_driver_conn(
    program: &Path,
    prefix_args: &[String],
    cfg: &PostgresConfig,
) -> Result<Arc<DriverConn>, PgError> {
    let mut cmd = Command::new(program);
    cmd.args(prefix_args)
        .arg("driver")
        .env("IMP_DIE_WITH_PARENT", "1")
        .env_remove(STORE_SOCKET_ENV)
        .env_remove(STORE_SOCKET_BACKEND_ENV)
        .env_remove(STORE_AUTH_TOKEN_ENV)
        .env_remove(STORE_ADMIN_TOKEN_ENV)
        .env_remove(STORE_PLUGIN_ROOTS_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut group = ChildProcessGroup::spawn(cmd, true).map_err(|e| {
        PgError::ConnectionClosed(format!(
            "spawn postgres driver '{}': {e}",
            program.display()
        ))
    })?;
    let (stdin, stdout, _stderr) = group
        .take_tokio_pipes()
        .map_err(|e| PgError::ConnectionClosed(format!("take postgres driver pipes: {e}")))?;
    let stdin = stdin.ok_or_else(|| PgError::ConnectionClosed("missing driver stdin".into()))?;
    let stdout = stdout.ok_or_else(|| PgError::ConnectionClosed("missing driver stdout".into()))?;
    let conn = DriverConn::spawn_io(stdout, stdin, Some(group));
    if let Err(err) = open_handshake(&conn, cfg).await {
        conn.shutdown().await;
        return Err(err);
    }
    Ok(conn)
}

#[async_trait]
impl PgDriver for OopPgDriver {
    async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        let conn = self.ensure_conn().await?;
        match conn
            .call(DriverOp::Query {
                sql: sql.to_string(),
                params: params.iter().map(WireValue::from_pg).collect(),
            })
            .await?
        {
            ClientReply::Rows(rows) => Ok(rows),
            _ => Err(PgError::Query(
                "unexpected postgres driver query reply".into(),
            )),
        }
    }

    async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        let conn = self.ensure_conn().await?;
        match conn
            .call(DriverOp::Execute {
                sql: sql.to_string(),
                params: params.iter().map(WireValue::from_pg).collect(),
            })
            .await?
        {
            ClientReply::Count(n) => Ok(n),
            _ => Err(PgError::Query(
                "unexpected postgres driver execute reply".into(),
            )),
        }
    }

    async fn begin_tx(&self, isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError> {
        let conn = Arc::clone(self.ensure_conn().await?);
        match conn
            .call(DriverOp::BeginTx {
                isolation: isolation.into(),
            })
            .await?
        {
            ClientReply::Handle(tx_id) => Ok(Box::new(OopPgTx {
                conn,
                tx_id,
                finished: false,
            })),
            _ => Err(PgError::Query(
                "unexpected postgres driver begin_tx reply".into(),
            )),
        }
    }

    async fn listen(&self, channel: &str) -> Result<Box<dyn PgListener>, PgError> {
        let conn = Arc::clone(self.ensure_conn().await?);
        let listen_id = conn.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        {
            let mut lguard = lock_or_recover(&conn.listeners);
            if conn.closed.load(Ordering::Acquire) {
                return Err(PgError::ConnectionClosed(
                    "out-of-process postgres driver is closed".into(),
                ));
            }
            lguard.insert(listen_id, tx);
        }
        let res = conn
            .call(DriverOp::Listen {
                listen_id,
                channel: channel.to_string(),
            })
            .await;
        match res {
            Ok(ClientReply::Ok) => Ok(Box::new(OopPgListener {
                conn,
                listen_id,
                rx,
            })),
            Ok(_) => {
                lock_or_recover(&conn.listeners).remove(&listen_id);
                Err(PgError::Query(
                    "unexpected postgres driver listen reply".into(),
                ))
            }
            Err(err) => {
                lock_or_recover(&conn.listeners).remove(&listen_id);
                Err(err)
            }
        }
    }

    fn statement_cache_stats(&self) -> StatementCacheStats {
        StatementCacheStats {
            capacity: self.cfg.statement_cache_capacity,
            ..StatementCacheStats::default()
        }
    }

    async fn close(&self) {
        if let Some(conn) = self.conn.get() {
            conn.shutdown().await;
        }
    }
}

struct OopPgTx {
    conn: Arc<DriverConn>,
    tx_id: u64,
    finished: bool,
}

#[async_trait]
impl PgTx for OopPgTx {
    async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        match self
            .conn
            .call(DriverOp::TxQuery {
                tx_id: self.tx_id,
                sql: sql.to_string(),
                params: params.iter().map(WireValue::from_pg).collect(),
            })
            .await?
        {
            ClientReply::Rows(rows) => Ok(rows),
            _ => Err(PgError::Query(
                "unexpected postgres driver tx_query reply".into(),
            )),
        }
    }

    async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        match self
            .conn
            .call(DriverOp::TxExecute {
                tx_id: self.tx_id,
                sql: sql.to_string(),
                params: params.iter().map(WireValue::from_pg).collect(),
            })
            .await?
        {
            ClientReply::Count(n) => Ok(n),
            _ => Err(PgError::Query(
                "unexpected postgres driver tx_execute reply".into(),
            )),
        }
    }

    async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
        match self
            .conn
            .call(DriverOp::TxBatch {
                tx_id: self.tx_id,
                sql: sql.to_string(),
            })
            .await?
        {
            ClientReply::Ok => Ok(()),
            _ => Err(PgError::Query(
                "unexpected postgres driver tx_batch reply".into(),
            )),
        }
    }

    async fn commit(mut self: Box<Self>) -> Result<(), PgError> {
        self.finished = true;
        match self
            .conn
            .call(DriverOp::TxCommit { tx_id: self.tx_id })
            .await?
        {
            ClientReply::Ok => Ok(()),
            _ => Err(PgError::Query(
                "unexpected postgres driver tx_commit reply".into(),
            )),
        }
    }

    async fn rollback(mut self: Box<Self>) -> Result<(), PgError> {
        self.finished = true;
        match self
            .conn
            .call(DriverOp::TxRollback { tx_id: self.tx_id })
            .await?
        {
            ClientReply::Ok => Ok(()),
            _ => Err(PgError::Query(
                "unexpected postgres driver tx_rollback reply".into(),
            )),
        }
    }
}

impl Drop for OopPgTx {
    fn drop(&mut self) {
        if !self.finished {
            self.conn
                .send_fire_and_forget(DriverOp::TxRollback { tx_id: self.tx_id });
        }
    }
}

struct OopPgListener {
    conn: Arc<DriverConn>,
    listen_id: u64,
    rx: mpsc::UnboundedReceiver<Result<PgNotification, PgError>>,
}

#[async_trait]
impl PgListener for OopPgListener {
    async fn next_notification(&mut self) -> Result<PgNotification, PgError> {
        self.rx.recv().await.unwrap_or_else(|| {
            Err(PgError::ConnectionClosed(
                "postgres driver listener channel closed".into(),
            ))
        })
    }
}

impl Drop for OopPgListener {
    fn drop(&mut self) {
        lock_or_recover(&self.conn.listeners).remove(&self.listen_id);
        self.conn.send_fire_and_forget(DriverOp::Unlisten {
            listen_id: self.listen_id,
        });
    }
}

type SharedTx = Arc<tokio::sync::Mutex<Option<Box<dyn PgTx>>>>;

struct DriverServerState {
    driver: Mutex<Option<Arc<dyn PgDriver>>>,
    txs: Mutex<HashMap<u64, SharedTx>>,
    listeners: Mutex<HashMap<u64, CancellationToken>>,
    next_handle: AtomicU64,
    out_tx: mpsc::UnboundedSender<Vec<u8>>,
    shutdown: CancellationToken,
}

impl DriverServerState {
    fn send(&self, resp: &DriverResp) {
        if let Ok(line) = encode_line(resp) {
            let _ = self.out_tx.send(line);
        }
    }

    fn send_err(&self, id: u64, err: PgError) {
        if id != 0 {
            self.send(&DriverResp::Err {
                id,
                error: err.into(),
            });
        }
    }

    fn send_rows(&self, id: u64, rows: Vec<PgRow>) {
        if id == 0 {
            return;
        }
        let mut chunk = Vec::new();
        let mut chunk_bytes = 0usize;
        for row in rows {
            let wire_row: Vec<WireValue> = row
                .into_values()
                .into_iter()
                .map(WireValue::from_pg_owned)
                .collect();
            let row_bytes: usize = wire_row.iter().map(WireValue::approx_bytes).sum::<usize>() + 4;
            if !chunk.is_empty()
                && (chunk.len() >= QUERY_ROW_CHUNK_SIZE
                    || chunk_bytes.saturating_add(row_bytes) > QUERY_CHUNK_SOFT_BYTES)
            {
                match encode_line(&DriverResp::RowsChunk {
                    id,
                    rows: std::mem::take(&mut chunk),
                }) {
                    Ok(line) => {
                        let _ = self.out_tx.send(line);
                    }
                    Err(e) => {
                        self.send_err(id, e);
                        return;
                    }
                }
                chunk_bytes = 0;
            }
            chunk_bytes = chunk_bytes.saturating_add(row_bytes);
            chunk.push(wire_row);
        }
        if !chunk.is_empty() {
            match encode_line(&DriverResp::RowsChunk { id, rows: chunk }) {
                Ok(line) => {
                    let _ = self.out_tx.send(line);
                }
                Err(e) => {
                    self.send_err(id, e);
                    return;
                }
            }
        }
        self.send(&DriverResp::RowsDone { id });
    }

    fn get_driver(&self) -> Result<Arc<dyn PgDriver>, PgError> {
        lock_or_recover(&self.driver)
            .clone()
            .ok_or_else(|| PgError::Query("postgres driver not opened yet".into()))
    }

    fn get_tx(&self, tx_id: u64) -> Result<SharedTx, PgError> {
        lock_or_recover(&self.txs)
            .get(&tx_id)
            .cloned()
            .ok_or_else(|| PgError::Query(format!("unknown postgres driver tx_id {tx_id}")))
    }
}

async fn handle_driver_req<F>(state: Arc<DriverServerState>, make_driver: Arc<F>, req: DriverReq)
where
    F: Fn(PostgresConfig) -> Result<Arc<dyn PgDriver>, String> + Send + Sync + 'static,
{
    let id = req.id;
    match req.op {
        DriverOp::Open { config } => {
            if lock_or_recover(&state.driver).is_some() {
                state.send_err(id, PgError::Query("postgres driver already opened".into()));
                return;
            }
            match make_driver(PostgresConfig::from(*config)) {
                Ok(drv) => {
                    *lock_or_recover(&state.driver) = Some(drv);
                    state.send(&DriverResp::Ok { id });
                }
                Err(e) => state.send_err(id, PgError::Query(e)),
            }
        }
        DriverOp::Query { sql, params } => {
            let res = async {
                let drv = state.get_driver()?;
                let p = decode_wire_params(params)?;
                drv.query(&sql, &p).await
            }
            .await;
            match res {
                Ok(rows) => state.send_rows(id, rows),
                Err(e) => state.send_err(id, e),
            }
        }
        DriverOp::Execute { sql, params } => {
            let res = async {
                let drv = state.get_driver()?;
                let p = decode_wire_params(params)?;
                drv.execute(&sql, &p).await
            }
            .await;
            match res {
                Ok(n) => state.send(&DriverResp::Count { id, n }),
                Err(e) => state.send_err(id, e),
            }
        }
        DriverOp::BeginTx { isolation } => {
            let res = async {
                let drv = state.get_driver()?;
                drv.begin_tx(isolation.into()).await
            }
            .await;
            match res {
                Ok(tx) => {
                    let handle = state.next_handle.fetch_add(1, Ordering::Relaxed);
                    lock_or_recover(&state.txs)
                        .insert(handle, Arc::new(tokio::sync::Mutex::new(Some(tx))));
                    state.send(&DriverResp::Handle { id, handle });
                }
                Err(e) => state.send_err(id, e),
            }
        }
        DriverOp::TxQuery { tx_id, sql, params } => {
            let res = async {
                let slot = state.get_tx(tx_id)?;
                let p = decode_wire_params(params)?;
                let mut guard = slot.lock().await;
                let tx = guard
                    .as_mut()
                    .ok_or_else(|| PgError::Query(format!("tx_id {tx_id} already finished")))?;
                tx.query(&sql, &p).await
            }
            .await;
            match res {
                Ok(rows) => state.send_rows(id, rows),
                Err(e) => state.send_err(id, e),
            }
        }
        DriverOp::TxExecute { tx_id, sql, params } => {
            let res = async {
                let slot = state.get_tx(tx_id)?;
                let p = decode_wire_params(params)?;
                let mut guard = slot.lock().await;
                let tx = guard
                    .as_mut()
                    .ok_or_else(|| PgError::Query(format!("tx_id {tx_id} already finished")))?;
                tx.execute(&sql, &p).await
            }
            .await;
            match res {
                Ok(n) => state.send(&DriverResp::Count { id, n }),
                Err(e) => state.send_err(id, e),
            }
        }
        DriverOp::TxBatch { tx_id, sql } => {
            let res = async {
                let slot = state.get_tx(tx_id)?;
                let mut guard = slot.lock().await;
                let tx = guard
                    .as_mut()
                    .ok_or_else(|| PgError::Query(format!("tx_id {tx_id} already finished")))?;
                tx.batch_execute(&sql).await
            }
            .await;
            match res {
                Ok(()) => state.send(&DriverResp::Ok { id }),
                Err(e) => state.send_err(id, e),
            }
        }
        DriverOp::TxCommit { tx_id } => {
            let res = async {
                let slot = lock_or_recover(&state.txs)
                    .remove(&tx_id)
                    .ok_or_else(|| PgError::Query(format!("unknown tx_id {tx_id}")))?;
                let mut guard = slot.lock().await;
                let tx = guard
                    .take()
                    .ok_or_else(|| PgError::Query(format!("tx_id {tx_id} already finished")))?;
                tx.commit().await
            }
            .await;
            match res {
                Ok(()) => state.send(&DriverResp::Ok { id }),
                Err(e) => state.send_err(id, e),
            }
        }
        DriverOp::TxRollback { tx_id } => {
            let slot = lock_or_recover(&state.txs).remove(&tx_id);
            let res = match slot {
                Some(slot) => {
                    let mut guard = slot.lock().await;
                    match guard.take() {
                        Some(tx) => tx.rollback().await,
                        None => Ok(()),
                    }
                }
                None if id == 0 => Ok(()),
                None => Err(PgError::Query(format!("unknown tx_id {tx_id}"))),
            };
            if id != 0 {
                match res {
                    Ok(()) => state.send(&DriverResp::Ok { id }),
                    Err(e) => state.send_err(id, e),
                }
            }
        }
        DriverOp::Listen { listen_id, channel } => {
            let res = async {
                let drv = state.get_driver()?;
                drv.listen(&channel).await
            }
            .await;
            match res {
                Ok(mut listener) => {
                    let cancel = state.shutdown.child_token();
                    lock_or_recover(&state.listeners).insert(listen_id, cancel.clone());
                    state.send(&DriverResp::Ok { id });
                    tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                biased;
                                _ = cancel.cancelled() => break,
                                next = listener.next_notification() => match next {
                                    Ok(n) => state.send(&DriverResp::Notify {
                                        listen_id,
                                        channel: n.channel,
                                        payload: n.payload,
                                    }),
                                    Err(e) => {
                                        state.send(&DriverResp::ListenClosed {
                                            listen_id,
                                            error: e.into(),
                                        });
                                        break;
                                    }
                                }
                            }
                        }
                        lock_or_recover(&state.listeners).remove(&listen_id);
                    });
                }
                Err(e) => state.send_err(id, e),
            }
        }
        DriverOp::Unlisten { listen_id } => {
            if let Some(cancel) = lock_or_recover(&state.listeners).remove(&listen_id) {
                cancel.cancel();
            }
            if id != 0 {
                state.send(&DriverResp::Ok { id });
            }
        }
        DriverOp::Close => {
            if id != 0 {
                state.send(&DriverResp::Ok { id });
            }
            state.shutdown.cancel();
        }
    }
}

/// Serves the [`OopPgDriver`] protocol over `(reader, writer)` using `make_driver`.
pub async fn run_io_pg_driver_server<R, W, F>(
    reader: R,
    writer: W,
    make_driver: F,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
    F: Fn(PostgresConfig) -> Result<Arc<dyn PgDriver>, String> + Send + Sync + 'static,
{
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer_task = tokio::spawn(async move {
        let mut bw = BufWriter::with_capacity(IO_BUF_BYTES, writer);
        while let Some(first) = out_rx.recv().await {
            if bw.write_all(&first).await.is_err() {
                break;
            }
            while let Ok(more) = out_rx.try_recv() {
                if bw.write_all(&more).await.is_err() {
                    return;
                }
            }
            if bw.flush().await.is_err() {
                break;
            }
        }
        let _ = bw.flush().await;
    });

    let shutdown = CancellationToken::new();
    let state = Arc::new(DriverServerState {
        driver: Mutex::new(None),
        txs: Mutex::new(HashMap::new()),
        listeners: Mutex::new(HashMap::new()),
        next_handle: AtomicU64::new(1),
        out_tx,
        shutdown: shutdown.clone(),
    });
    let factory = Arc::new(make_driver);
    let mut br = BufReader::with_capacity(IO_BUF_BYTES, reader);
    let mut buf = Vec::new();
    let mut tasks = tokio::task::JoinSet::new();
    let mut fatal: Option<String> = None;

    while !shutdown.is_cancelled() {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            line = read_bounded_line(&mut br, &mut buf) => match line {
                Ok(false) => break,
                Err(e) => {
                    fatal = Some(redact_uri_passwords_in_text(&e));
                    break;
                }
                Ok(true) => {
                    if buf.iter().all(u8::is_ascii_whitespace) {
                        buf.clear();
                        continue;
                    }
                    let parsed = serde_json::from_slice::<DriverReq>(&buf);
                    buf.clear();
                    match parsed {
                        Ok(req) => {
                            tasks.spawn(handle_driver_req(
                                Arc::clone(&state),
                                Arc::clone(&factory),
                                req,
                            ));
                        }
                        Err(e) => {
                            fatal = Some(format!("decode postgres driver request: {e}"));
                            break;
                        }
                    }
                }
            }
        }
    }

    shutdown.cancel();
    for (_, tok) in lock_or_recover(&state.listeners).drain() {
        tok.cancel();
    }
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    tasks.abort_all();
    lock_or_recover(&state.txs).clear();
    let drv = lock_or_recover(&state.driver).take();
    if let Some(drv) = drv {
        drv.close().await;
    }
    drop(state);
    let _ = tokio::time::timeout(std::time::Duration::from_millis(500), writer_task).await;
    match fatal {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Serves the [`OopPgDriver`] protocol over process `stdin`/`stdout` (invoked via
/// `impromptu-postgres-store driver`). Fails closed without `postgres-client`.
pub async fn run_stdio_pg_driver_server() -> Result<(), String> {
    if !arm_parent_death_signal() {
        return Ok(());
    }
    let make_driver = |cfg: PostgresConfig| -> Result<Arc<dyn PgDriver>, String> {
        #[cfg(feature = "postgres-client")]
        {
            crate::tokio_driver::TokioPostgresDriver::new(cfg)
                .map(|d| Arc::new(d) as Arc<dyn PgDriver>)
        }
        #[cfg(not(feature = "postgres-client"))]
        {
            Err(format!(
                "cannot open driver for '{}': impromptu_postgres_store was {}postgres-client' driver feature",
                cfg.redacted_url(),
                impromptu_core::state::DRIVERLESS_BACKEND_ERR_MARKER,
            ))
        }
    };
    run_io_pg_driver_server(tokio::io::stdin(), tokio::io::stdout(), make_driver).await
}
