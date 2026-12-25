//! Direct async Chrome DevTools Protocol (CDP) JSON-RPC client over
//! `tokio-tungstenite` (WebSocket) and `reqwest` (HTTP `/json/version`
//! discovery). Zero hand-rolled HTTP/WebSocket framing, zero raw TCP sockets,
//! and zero external CLI/Node dependencies.

use futures_util::{SinkExt, StreamExt};
use impromptu_core::lock_or_recover;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::protocol::{Message as WsMessage, WebSocketConfig};
use tokio_util::sync::CancellationToken;

/// Maximum inbound CDP WebSocket message/frame size (64 MiB, covering 2x/4x
/// base64-encoded full-resolution PNG screenshots while staying bounded).
const MAX_CDP_WS_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const OUTBOUND_QUEUE_CAP: usize = 512;
const EVENT_BROADCAST_CAP: usize = 1024;
const FETCH_EVENT_QUEUE_CAP: usize = 2048;

/// Inbound CDP event notification (flattened session mode).
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub method: String,
    pub session_id: Option<String>,
    pub params: Value,
}

type PendingMap = BTreeMap<u64, oneshot::Sender<Result<Value, String>>>;

/// Multiplexed CDP WebSocket client supporting browser-level and flattened
/// per-target `sessionId` commands plus a dedicated lossless-ish channel for
/// `Fetch.requestPaused` / `Fetch.authRequired` / `Page.fileChooserOpened`
/// security events (so broadcast lag cannot silently drop a paused request).
#[derive(Clone)]
pub struct CdpClient {
    inner: Arc<CdpInner>,
}

struct CdpInner {
    next_id: AtomicU64,
    closed: AtomicBool,
    tx: mpsc::Sender<WsMessage>,
    pending: Mutex<PendingMap>,
    events: broadcast::Sender<CdpEvent>,
    stop: CancellationToken,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl CdpClient {
    /// Connects to a validated `ws://` CDP WebSocket URL and returns the client
    /// alongside a dedicated receiver for security-critical interception events
    /// (`Fetch.requestPaused`, `Fetch.authRequired`, `Target.attachedToTarget`,
    /// `Page.fileChooserOpened`, `Browser.downloadWillBegin`).
    pub async fn connect(
        ws_url: &str,
        connect_timeout: Duration,
    ) -> Result<(Self, mpsc::Receiver<CdpEvent>), String> {
        let cfg = WebSocketConfig::default()
            .max_message_size(Some(MAX_CDP_WS_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_CDP_WS_MESSAGE_BYTES));
        let (ws, _resp) = tokio::time::timeout(
            connect_timeout,
            tokio_tungstenite::connect_async_with_config(ws_url, Some(cfg), true),
        )
        .await
        .map_err(|_| "CDP WebSocket connect timed out".to_string())?
        .map_err(|e| format!("CDP WebSocket connect failed: {e}"))?;

        let (mut sink, mut stream) = ws.split();
        let (tx, mut rx) = mpsc::channel::<WsMessage>(OUTBOUND_QUEUE_CAP);
        let (events, _) = broadcast::channel::<CdpEvent>(EVENT_BROADCAST_CAP);
        let (guard_tx, guard_rx) = mpsc::channel::<CdpEvent>(FETCH_EVENT_QUEUE_CAP);
        let stop = CancellationToken::new();

        let inner = Arc::new(CdpInner {
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            tx,
            pending: Mutex::new(BTreeMap::new()),
            events,
            stop: stop.clone(),
            tasks: Mutex::new(Vec::new()),
        });

        let w_inner = Arc::clone(&inner);
        let writer = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = w_inner.stop.cancelled() => {
                        let _ = tokio::time::timeout(
                            Duration::from_millis(250),
                            sink.send(WsMessage::Close(None)),
                        ).await;
                        let _ = sink.close().await;
                        break;
                    }
                    msg = rx.recv() => {
                        let Some(msg) = msg else {
                            let _ = sink.close().await;
                            break;
                        };
                        if let Err(e) = sink.send(msg).await {
                            w_inner.fail_all(&format!("CDP WebSocket write failed: {e}"));
                            break;
                        }
                    }
                }
            }
        });

        let r_inner = Arc::clone(&inner);
        let reader = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = r_inner.stop.cancelled() => break,
                    item = stream.next() => {
                        match item {
                            Some(Ok(WsMessage::Text(text))) => {
                                r_inner.handle_frame(text.as_str(), &guard_tx).await;
                            }
                            Some(Ok(WsMessage::Binary(bytes))) => {
                                if let Ok(text) = std::str::from_utf8(&bytes) {
                                    r_inner.handle_frame(text, &guard_tx).await;
                                }
                            }
                            Some(Ok(WsMessage::Ping(payload))) => {
                                let _ = r_inner.tx.try_send(WsMessage::Pong(payload));
                            }
                            Some(Ok(WsMessage::Pong(_) | WsMessage::Frame(_))) => {}
                            Some(Ok(WsMessage::Close(_))) | None => {
                                r_inner.fail_all("CDP WebSocket closed");
                                break;
                            }
                            Some(Err(e)) => {
                                r_inner.fail_all(&format!("CDP WebSocket read failed: {e}"));
                                break;
                            }
                        }
                    }
                }
            }
        });

        {
            let mut tasks = lock_or_recover(&inner.tasks);
            tasks.push(writer);
            tasks.push(reader);
        }

        Ok((Self { inner }, guard_rx))
    }

    /// Subscribes to general CDP events (e.g. `Page.loadEventFired`,
    /// `Page.lifecycleEvent`, `Page.frameNavigated`).
    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.inner.events.subscribe()
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    pub fn stop_token(&self) -> CancellationToken {
        self.inner.stop.clone()
    }

    /// Sends a CDP command (optionally scoped to a flattened `session_id`) and
    /// awaits its `result` payload subject to `timeout` and `cancel`.
    pub async fn call(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        if self.is_closed() {
            return Err(format!("CDP connection closed before '{method}'"));
        }
        if cancel.is_cancelled() {
            return Err(format!("CDP command '{method}' cancelled"));
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            msg["sessionId"] = Value::String(sid.to_string());
        }
        let encoded = serde_json::to_string(&msg)
            .map_err(|e| format!("encode CDP command '{method}': {e}"))?;

        let (reply_tx, reply_rx) = oneshot::channel();
        {
            let mut pending = lock_or_recover(&self.inner.pending);
            if self.is_closed() {
                return Err(format!("CDP connection closed before '{method}'"));
            }
            pending.insert(id, reply_tx);
        }

        let send_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(format!("CDP command '{method}' cancelled")),
            _ = self.inner.stop.cancelled() => Err(format!("CDP connection closed during '{method}'")),
            res = tokio::time::timeout(timeout, self.inner.tx.send(WsMessage::Text(encoded.into()))) => {
                match res {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(_)) => Err(format!("CDP connection closed during '{method}'")),
                    Err(_) => Err(format!("CDP command '{method}' send timed out")),
                }
            }
        };
        if let Err(err) = send_res {
            lock_or_recover(&self.inner.pending).remove(&id);
            return Err(err);
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                lock_or_recover(&self.inner.pending).remove(&id);
                Err(format!("CDP command '{method}' cancelled"))
            }
            _ = self.inner.stop.cancelled() => {
                lock_or_recover(&self.inner.pending).remove(&id);
                Err(format!("CDP connection closed during '{method}'"))
            }
            res = tokio::time::timeout(timeout, reply_rx) => {
                match res {
                    Ok(Ok(outcome)) => outcome,
                    Ok(Err(_)) => Err(format!("CDP connection closed during '{method}'")),
                    Err(_) => {
                        lock_or_recover(&self.inner.pending).remove(&id);
                        Err(format!("CDP command '{method}' timed out after {} ms", timeout.as_millis()))
                    }
                }
            }
        }
    }

    /// Closes the WebSocket cleanly and fails all pending commands.
    pub async fn close(&self) {
        self.inner.fail_all("CDP client closed");
        let tasks: Vec<JoinHandle<()>> = {
            let mut g = lock_or_recover(&self.inner.tasks);
            std::mem::take(&mut *g)
        };
        for task in tasks {
            let _ = tokio::time::timeout(Duration::from_millis(500), task).await;
        }
    }
}

impl CdpInner {
    fn fail_all(&self, reason: &str) {
        self.closed.store(true, Ordering::Release);
        self.stop.cancel();
        let drained: PendingMap = {
            let mut g = lock_or_recover(&self.pending);
            std::mem::take(&mut *g)
        };
        for (_, tx) in drained {
            let _ = tx.send(Err(reason.to_string()));
        }
    }

    async fn handle_frame(&self, text: &str, guard_tx: &mpsc::Sender<CdpEvent>) {
        let Ok(val) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if let Some(id) = val.get("id").and_then(Value::as_u64) {
            let waiter = lock_or_recover(&self.pending).remove(&id);
            if let Some(tx) = waiter {
                if let Some(err) = val.get("error") {
                    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                    let msg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown CDP error");
                    let _ = tx.send(Err(format!("CDP error ({code}): {msg}")));
                } else {
                    let result = val.get("result").cloned().unwrap_or(Value::Null);
                    let _ = tx.send(Ok(result));
                }
            }
            return;
        }

        let Some(method) = val.get("method").and_then(Value::as_str) else {
            return;
        };
        let ev = CdpEvent {
            method: method.to_string(),
            session_id: val
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string),
            params: val.get("params").cloned().unwrap_or_else(|| json!({})),
        };
        if is_guard_event(method) {
            if let Err(mpsc::error::TrySendError::Full(dropped)) = guard_tx.try_send(ev.clone()) {
                // Fail-closed: if the guard queue is saturated, immediately abort
                // a paused Fetch request instead of deadlocking the reader loop.
                if dropped.method == "Fetch.requestPaused" {
                    if let Some(req_id) = dropped.params.get("requestId").and_then(Value::as_str) {
                        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                        let mut fail = json!({
                            "id": id,
                            "method": "Fetch.failRequest",
                            "params": {
                                "requestId": req_id,
                                "errorReason": "BlockedByClient",
                            }
                        });
                        if let Some(sid) = &dropped.session_id {
                            fail["sessionId"] = Value::String(sid.clone());
                        }
                        if let Ok(raw) = serde_json::to_string(&fail) {
                            let _ = self.tx.try_send(WsMessage::Text(raw.into()));
                        }
                    }
                }
            }
        }
        let _ = self.events.send(ev);
    }
}

fn is_guard_event(method: &str) -> bool {
    matches!(
        method,
        "Fetch.requestPaused"
            | "Fetch.authRequired"
            | "Target.attachedToTarget"
            | "Page.fileChooserOpened"
            | "Browser.downloadWillBegin"
            | "Page.javascriptDialogOpening"
    )
}

/// Resolves a validated `http://` CDP discovery endpoint (via `/json/version`)
/// or passes through a `ws://` endpoint. Redirects and proxies are disabled so
/// discovery cannot be bounced to an unintended host.
pub async fn resolve_cdp_ws_url(endpoint: &str, timeout: Duration) -> Result<String, String> {
    let parsed =
        reqwest::Url::parse(endpoint.trim()).map_err(|e| format!("invalid CDP endpoint: {e}"))?;
    if parsed.scheme() == "ws" {
        return Ok(parsed.to_string());
    }
    if parsed.scheme() != "http" {
        return Err(format!(
            "unsupported CDP endpoint scheme '{}' (expected ws:// or http://)",
            parsed.scheme()
        ));
    }
    let mut version_url = parsed.clone();
    version_url.set_path("/json/version");
    version_url.set_query(None);
    version_url.set_fragment(None);

    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|e| format!("build CDP discovery HTTP client: {e}"))?;
    let resp = client
        .get(version_url)
        .send()
        .await
        .map_err(|e| format!("CDP /json/version request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "CDP /json/version returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid CDP /json/version JSON: {e}"))?;
    let ws = body
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "CDP /json/version missing webSocketDebuggerUrl".to_string())?;
    let ws_parsed =
        reqwest::Url::parse(ws).map_err(|e| format!("invalid webSocketDebuggerUrl: {e}"))?;
    if ws_parsed.scheme() != "ws" {
        return Err(format!(
            "CDP /json/version returned non-ws scheme '{}'",
            ws_parsed.scheme()
        ));
    }
    if !ws_parsed.username().is_empty() || ws_parsed.password().is_some() {
        return Err(
            "CDP /json/version webSocketDebuggerUrl must not contain userinfo credentials".into(),
        );
    }
    // Pin discovered WebSocket host/port to the caller's validated endpoint.
    if ws_parsed.host_str() != parsed.host_str()
        || ws_parsed.port_or_known_default() != parsed.port_or_known_default()
    {
        return Err(
            "CDP /json/version webSocketDebuggerUrl host/port did not match requested endpoint"
                .into(),
        );
    }
    Ok(ws_parsed.to_string())
}
