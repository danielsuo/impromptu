//! Async full-duplex NDJSON transport (`RpcPeer`, `RpcRegistry`) for `core::rpc`.

mod loop_io;
mod registry;

pub use registry::{RawChunkSink, RawRpcHandler, RpcChunkSink, RpcRegistry};

use super::{
    validate_json_schema, MethodSpec, Request, Response, RpcError, RpcErrorCode, RpcFrame, RpcId,
    RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use loop_io::{reader_loop, writer_loop, PeerLoopCtx};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncWrite, BufReader};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const OUTBOUND_QUEUE_CAP: usize = 512;

pub(super) type PendingMap = Arc<Mutex<HashMap<RpcId, mpsc::UnboundedSender<Response>>>>;

pub(super) fn lock_or_recover<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn decode_params<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, format!("decode params: {e}")))
}

pub(super) fn encode_result<T: Serialize>(val: T, what: &str) -> Result<Value, RpcError> {
    serde_json::to_value(val)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, format!("encode {what}: {e}")))
}

pub(super) fn decode_typed<T: DeserializeOwned>(val: Value, what: &str) -> Result<T, RpcError> {
    serde_json::from_value(val)
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidResult, format!("decode {what}: {e}")))
}

struct OutboundGuard {
    id: RpcId,
    pending: PendingMap,
    tx_out: mpsc::Sender<RpcFrame>,
    armed: bool,
}

impl OutboundGuard {
    fn disarm(&mut self) {
        self.armed = false;
        lock_or_recover(&self.pending).remove(&self.id);
    }
}

impl Drop for OutboundGuard {
    fn drop(&mut self) {
        if self.armed {
            lock_or_recover(&self.pending).remove(&self.id);
            let _ = self.tx_out.try_send(RpcFrame::Request(Request::notify(
                RPC_CANCEL_METHOD,
                json!({ "id": self.id }),
            )));
        }
    }
}

/// Full-duplex JSON-RPC 2.0 / MCP endpoint supporting concurrent inbound & outbound calls.
#[derive(Clone)]
pub struct RpcPeer {
    next_id: Arc<AtomicU64>,
    pending: PendingMap,
    remote_specs: Arc<Mutex<BTreeMap<String, MethodSpec>>>,
    tx_out: mpsc::Sender<RpcFrame>,
    shutdown: CancellationToken,
    closed_rx: watch::Receiver<bool>,
}

impl RpcPeer {
    /// Spawns a full-duplex [`RpcPeer`] over line-delimited JSON reader and writer streams.
    pub fn spawn<R, W>(reader: R, writer: W, registry: RpcRegistry) -> Self
    where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (tx_out, rx_out) = mpsc::channel::<RpcFrame>(OUTBOUND_QUEUE_CAP);
        let (closed_tx, closed_rx) = watch::channel(false);
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let shutdown = CancellationToken::new();
        let writer_drain = CancellationToken::new();

        tokio::spawn(writer_loop(writer, rx_out, writer_drain.clone(), closed_tx));
        tokio::spawn(reader_loop(PeerLoopCtx {
            reader,
            registry: Arc::new(registry),
            pending: pending.clone(),
            tx_out: tx_out.clone(),
            shutdown: shutdown.clone(),
            writer_drain,
        }));

        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            pending,
            remote_specs: Arc::new(Mutex::new(BTreeMap::new())),
            tx_out,
            shutdown,
            closed_rx,
        }
    }

    /// Spawns an [`RpcPeer`] bound to process `stdin` and `stdout`.
    pub fn stdio(registry: RpcRegistry) -> Self {
        Self::spawn(
            BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
            registry,
        )
    }

    /// Queries the peer's `rpc/methods` endpoint and registers all returned specs locally.
    pub async fn discover_remote(&self, timeout: Duration) -> Result<Vec<MethodSpec>, RpcError> {
        let val = self.call(RPC_METHODS_METHOD, Value::Null, Some(timeout), None).await?;
        let specs: Vec<MethodSpec> = decode_typed(val, "rpc/methods")?;
        for spec in &specs {
            spec.validate().map_err(|e| RpcError::new(RpcErrorCode::InvalidResult, e))?;
        }
        let mut guard = lock_or_recover(&self.remote_specs);
        for spec in &specs {
            guard.insert(spec.method.clone(), spec.clone());
        }
        Ok(specs)
    }

    /// Sends a fire-and-forget `notify` (`id` omitted), validating params if a remote spec exists.
    pub async fn notify(&self, method: impl Into<String>, params: Value) -> Result<(), RpcError> {
        let method = method.into();
        self.validate_notify(&method, &params)?;
        self.tx_out
            .send(RpcFrame::Request(Request::notify(method, params)))
            .await
            .map_err(|_| RpcError::new(RpcErrorCode::Upstream, "rpc writer closed"))
    }

    /// Best-effort non-blocking `notify` for lossy high-volume `observe` events.
    pub fn try_notify(&self, method: impl Into<String>, params: Value) -> Result<(), RpcError> {
        let method = method.into();
        self.validate_notify(&method, &params)?;
        self.tx_out
            .try_send(RpcFrame::Request(Request::notify(method, params)))
            .map_err(|_| RpcError::new(RpcErrorCode::Upstream, "rpc outbound queue full or closed"))
    }

    fn validate_notify(&self, method: &str, params: &Value) -> Result<(), RpcError> {
        if let Some(spec) = lock_or_recover(&self.remote_specs).get(method).cloned() {
            if !spec.is_notify() {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidRequest,
                    format!("method '{method}' requires an id (not notify-only)"),
                ));
            }
            validate_json_schema(&spec.input_schema, params)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        }
        Ok(())
    }

    /// Returns `true` if the underlying transport has closed.
    pub fn is_closed(&self) -> bool {
        *self.closed_rx.borrow()
    }

    /// Invokes a unary `rpc` method and awaits its single terminal `done: true` result.
    pub async fn call(
        &self,
        method: impl Into<String>,
        params: Value,
        timeout: Option<Duration>,
        cancel: Option<CancellationToken>,
    ) -> Result<Value, RpcError> {
        self.invoke_impl(
            method.into(),
            params,
            timeout,
            cancel,
            None::<fn(Value) -> Result<(), RpcError>>,
        )
        .await
    }

    /// Typed convenience wrapper over [`RpcPeer::call`].
    pub async fn call_typed<In: Serialize, Out: DeserializeOwned>(
        &self,
        method: &str,
        input: &In,
        timeout: Option<Duration>,
        cancel: Option<CancellationToken>,
    ) -> Result<Out, RpcError> {
        let params = serde_json::to_value(input).map_err(|e| {
            RpcError::new(RpcErrorCode::InvalidParams, format!("encode params: {e}"))
        })?;
        let val = self.call(method, params, timeout, cancel).await?;
        decode_typed(val, "result")
    }

    /// Invokes a streaming `rpc` method, forwarding each `done: false` chunk to `on_chunk`.
    pub async fn stream<F>(
        &self,
        method: impl Into<String>,
        params: Value,
        timeout: Option<Duration>,
        cancel: Option<CancellationToken>,
        on_chunk: F,
    ) -> Result<Value, RpcError>
    where
        F: FnMut(Value) -> Result<(), RpcError>,
    {
        self.invoke_impl(method.into(), params, timeout, cancel, Some(on_chunk)).await
    }

    /// Typed convenience wrapper over [`RpcPeer::stream`].
    pub async fn stream_typed<In, Chunk, Out, F>(
        &self,
        method: &str,
        input: &In,
        timeout: Option<Duration>,
        cancel: Option<CancellationToken>,
        mut on_chunk: F,
    ) -> Result<Out, RpcError>
    where
        In: Serialize,
        Chunk: DeserializeOwned,
        Out: DeserializeOwned,
        F: FnMut(Chunk) -> Result<(), RpcError>,
    {
        let params = serde_json::to_value(input).map_err(|e| {
            RpcError::new(RpcErrorCode::InvalidParams, format!("encode params: {e}"))
        })?;
        let val = self
            .stream(method, params, timeout, cancel, move |raw| {
                on_chunk(decode_typed(raw, "chunk")?)
            })
            .await?;
        decode_typed(val, "result")
    }

    /// Signals graceful shutdown of the peer's read/dispatch loops.
    pub fn close(&self) {
        self.shutdown.cancel();
    }

    /// Serves `registry` over `reader`/`writer` until EOF/drain or `shutdown` cancellation.
    pub async fn serve<R, W>(
        reader: R,
        writer: W,
        registry: RpcRegistry,
        shutdown: Option<CancellationToken>,
    ) where
        R: AsyncBufRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let peer = Self::spawn(reader, writer, registry);
        if let Some(tok) = shutdown {
            tokio::select! {
                _ = peer.wait_closed() => {}
                _ = tok.cancelled() => {
                    peer.close();
                    peer.wait_closed().await;
                }
            }
        } else {
            peer.wait_closed().await;
        }
    }

    /// Serves `registry` over process `stdin`/`stdout` until EOF/drain or `shutdown` cancellation.
    pub async fn serve_stdio(registry: RpcRegistry, shutdown: Option<CancellationToken>) {
        Self::serve(
            BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
            registry,
            shutdown,
        )
        .await;
    }

    /// Resolves once the peer's transport loop has drained and flushed.
    pub async fn wait_closed(&self) {
        let mut rx = self.closed_rx.clone();
        if *rx.borrow() {
            return;
        }
        let _ = rx.wait_for(|done| *done).await;
    }

    async fn invoke_impl<F>(
        &self,
        method: String,
        params: Value,
        timeout: Option<Duration>,
        cancel: Option<CancellationToken>,
        mut on_chunk: Option<F>,
    ) -> Result<Value, RpcError>
    where
        F: FnMut(Value) -> Result<(), RpcError>,
    {
        let spec = lock_or_recover(&self.remote_specs).get(&method).cloned();
        if let Some(s) = &spec {
            if s.is_notify() {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidRequest,
                    format!("method '{method}' is notify-only; use RpcPeer::notify"),
                ));
            }
            validate_json_schema(&s.input_schema, &params)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        }
        let id = RpcId::Int(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, mut rx) = mpsc::unbounded_channel();
        lock_or_recover(&self.pending).insert(id.clone(), tx);
        let mut guard = OutboundGuard {
            id: id.clone(),
            pending: self.pending.clone(),
            tx_out: self.tx_out.clone(),
            armed: true,
        };
        self.tx_out
            .send(RpcFrame::Request(Request::call(id, method, params)))
            .await
            .map_err(|_| RpcError::new(RpcErrorCode::Upstream, "rpc writer closed"))?;

        let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
        loop {
            let resp = recv_with_deadline(&mut rx, deadline, cancel.as_ref()).await?;
            if let Err(e) = resp.validate_shape() {
                return Err(RpcError::new(RpcErrorCode::InvalidResult, e));
            }
            if !resp.done {
                let chunk = resp.result.ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InvalidResult, "missing result in stream chunk")
                })?;
                if let Some(s) = &spec {
                    let cs = s.chunk_schema.as_ref().ok_or_else(|| {
                        RpcError::new(RpcErrorCode::InvalidResult, "unexpected chunk for unary rpc")
                    })?;
                    validate_json_schema(cs, &chunk)
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidResult, e))?;
                }
                let cb = on_chunk.as_mut().ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InvalidResult, "unexpected chunk in unary call")
                })?;
                cb(chunk)?;
                continue;
            }
            guard.disarm();
            if let Some(err) = resp.error {
                return Err(err);
            }
            let result = resp.result.ok_or_else(|| {
                RpcError::new(RpcErrorCode::InvalidResult, "missing result in terminal response")
            })?;
            if let Some(s) = &spec {
                if let Some(os) = &s.output_schema {
                    validate_json_schema(os, &result)
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidResult, e))?;
                }
            }
            return Ok(result);
        }
    }
}

async fn recv_with_deadline(
    rx: &mut mpsc::UnboundedReceiver<Response>,
    deadline: Option<tokio::time::Instant>,
    cancel: Option<&CancellationToken>,
) -> Result<Response, RpcError> {
    tokio::select! {
        msg = rx.recv() => msg.ok_or_else(|| {
            RpcError::new(RpcErrorCode::Upstream, "peer closed before terminal response")
        }),
        _ = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending::<()>().await,
            }
        } => Err(RpcError::new(RpcErrorCode::Timeout, "rpc call timed out")),
        _ = async {
            match cancel {
                Some(c) => c.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        } => Err(RpcError::new(RpcErrorCode::Cancelled, "rpc call cancelled")),
    }
}
