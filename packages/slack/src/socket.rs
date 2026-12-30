//! Local-first Slack Socket Mode WebSocket client (`tokio-tungstenite`).
//!
//! Opens a fresh connection URL via `POST apps.connections.open` (`xapp-...`),
//! acknowledges every `envelope_id` immediately before dispatching the event
//! (staying well inside Slack's 3-second SLA), replies to `Ping` with `Pong`,
//! and reconnects with capped exponential backoff on `disconnect` or drop.

use crate::bridge::{BridgeNotification, SlackBridge};
use crate::config::{redact_slack_text, validate_ws_url};
use crate::events::{EventCallback, EventsApiPayload, SocketEnvelope, SocketEnvelopeKind};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_tungstenite::tungstenite::protocol::{Message as WsMessage, WebSocketConfig};
use tokio_util::sync::CancellationToken;

const MAX_WS_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_IN_FLIGHT_EVENTS: usize = 64;
const ACK_SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// Computes capped exponential backoff: `min(base_ms * 2^attempt, max_ms)`.
pub fn compute_backoff(attempt: u32, base_ms: u64, max_ms: u64) -> Duration {
    let cap = max_ms.max(base_ms);
    let shift = attempt.min(31);
    let factor = 1u64 << shift;
    Duration::from_millis(base_ms.saturating_mul(factor).min(cap))
}

enum SessionExit {
    Shutdown,
    Reconnect { saw_hello: bool, reason: String },
    Fatal(String),
}

/// Runs the Socket Mode loop for `bridge` until `stop` is cancelled or Slack
/// returns a permanent error (`link_disabled` or auth failure).
pub async fn run_socket_mode(
    bridge: Arc<SlackBridge>,
    stop: CancellationToken,
) -> Result<(), String> {
    let cfg = bridge.config();
    let base_ms = cfg.reconnect_base_ms;
    let max_ms = cfg.reconnect_max_ms;
    let in_flight = Arc::new(Semaphore::new(MAX_IN_FLIGHT_EVENTS));
    let mut attempt: u32 = 0;

    loop {
        if stop.is_cancelled() {
            return Ok(());
        }

        let ws_url = match bridge.client().open_socket_connection().await {
            Ok(url) => url,
            Err(err) if err.is_auth_error() => {
                let msg = err.to_string();
                bridge.record_error(&msg);
                return Err(msg);
            }
            Err(err) => {
                let msg = err.to_string();
                bridge.record_error(&msg);
                let delay = compute_backoff(attempt, base_ms, max_ms);
                attempt = attempt.saturating_add(1);
                if sleep_or_cancel(delay, &stop).await {
                    return Ok(());
                }
                continue;
            }
        };

        match run_single_session(&bridge, &ws_url, &in_flight, &stop).await {
            SessionExit::Shutdown => {
                bridge.notify(BridgeNotification::Disconnected {
                    transport: "socket_mode".to_string(),
                    reason: "shutdown".to_string(),
                });
                return Ok(());
            }
            SessionExit::Fatal(reason) => {
                let safe = redact_slack_text(&reason);
                bridge.record_error(&safe);
                bridge.notify(BridgeNotification::Disconnected {
                    transport: "socket_mode".to_string(),
                    reason: safe.clone(),
                });
                return Err(safe);
            }
            SessionExit::Reconnect { saw_hello, reason } => {
                let safe = redact_slack_text(&reason);
                if saw_hello {
                    attempt = 0;
                }
                bridge.notify(BridgeNotification::Disconnected {
                    transport: "socket_mode".to_string(),
                    reason: safe,
                });
                let delay = compute_backoff(attempt, base_ms, max_ms);
                attempt = attempt.saturating_add(1);
                if sleep_or_cancel(delay, &stop).await {
                    return Ok(());
                }
            }
        }
    }
}

async fn run_single_session(
    bridge: &Arc<SlackBridge>,
    ws_url: &str,
    in_flight: &Arc<Semaphore>,
    stop: &CancellationToken,
) -> SessionExit {
    let parsed = match validate_ws_url(ws_url) {
        Ok(u) => u,
        Err(err) => {
            return SessionExit::Reconnect {
                saw_hello: false,
                reason: err,
            };
        }
    };

    if parsed.scheme() == "wss" {
        if let Err(err) = ensure_wss_tls_ready() {
            return SessionExit::Fatal(err);
        }
    }

    let ws_cfg = WebSocketConfig::default()
        .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_WS_MESSAGE_BYTES));
    let connect_timeout = bridge.client().timeout();
    let connect_fut = tokio_tungstenite::connect_async_with_config(ws_url, Some(ws_cfg), true);

    let ws = tokio::select! {
        _ = stop.cancelled() => return SessionExit::Shutdown,
        res = tokio::time::timeout(connect_timeout, connect_fut) => match res {
            Ok(Ok((stream, _resp))) => stream,
            Ok(Err(err)) => {
                let msg = format!("Socket Mode connect failed: {}", redact_slack_text(&err.to_string()));
                bridge.record_error(&msg);
                return SessionExit::Reconnect { saw_hello: false, reason: msg };
            }
            Err(_) => {
                let msg = "Socket Mode connect timed out".to_string();
                bridge.record_error(&msg);
                return SessionExit::Reconnect { saw_hello: false, reason: msg };
            }
        }
    };

    let (mut sink, mut stream) = ws.split();
    let mut saw_hello = false;

    loop {
        let frame = tokio::select! {
            _ = stop.cancelled() => {
                let _ = tokio::time::timeout(ACK_SEND_TIMEOUT, sink.send(WsMessage::Close(None))).await;
                return SessionExit::Shutdown;
            }
            next = stream.next() => next,
        };

        let Some(item) = frame else {
            return SessionExit::Reconnect {
                saw_hello,
                reason: "websocket stream ended".to_string(),
            };
        };

        let msg = match item {
            Ok(m) => m,
            Err(err) => {
                let reason = format!(
                    "Socket Mode read error: {}",
                    redact_slack_text(&err.to_string())
                );
                bridge.record_error(&reason);
                return SessionExit::Reconnect { saw_hello, reason };
            }
        };

        match msg {
            WsMessage::Ping(payload) => {
                if let Err(reason) = send_ws(&mut sink, WsMessage::Pong(payload)).await {
                    bridge.record_error(&reason);
                    return SessionExit::Reconnect { saw_hello, reason };
                }
            }
            WsMessage::Pong(_) | WsMessage::Frame(_) => {}
            WsMessage::Close(cf) => {
                let reason = cf
                    .map(|f| format!("closed ({}): {}", f.code, f.reason))
                    .unwrap_or_else(|| "closed by peer".to_string());
                return SessionExit::Reconnect { saw_hello, reason };
            }
            WsMessage::Text(text) => {
                if let Some(exit) =
                    handle_text_frame(bridge, &mut sink, in_flight, &text, &mut saw_hello).await
                {
                    return exit;
                }
            }
            WsMessage::Binary(bytes) => {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    if let Some(exit) =
                        handle_text_frame(bridge, &mut sink, in_flight, text, &mut saw_hello).await
                    {
                        return exit;
                    }
                }
            }
        }
    }
}

async fn handle_text_frame<S>(
    bridge: &Arc<SlackBridge>,
    sink: &mut S,
    in_flight: &Arc<Semaphore>,
    text: &str,
    saw_hello: &mut bool,
) -> Option<SessionExit>
where
    S: futures_util::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let env: SocketEnvelope = match serde_json::from_str(text) {
        Ok(e) => e,
        Err(err) => {
            bridge.record_error(&format!("invalid Socket Mode envelope: {err}"));
            return None;
        }
    };

    // Acknowledge immediately (before dispatching) to satisfy Slack's 3s SLA.
    // If the in-flight queue is saturated for an `events_api` frame, skip the
    // ack so Slack retries instead of silently dropping the event.
    let permit = if env.envelope_kind() == SocketEnvelopeKind::EventsApi {
        match Arc::clone(in_flight).try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => {
                bridge.record_error("Socket Mode event queue saturated; deferring ack for retry");
                return None;
            }
        }
    } else {
        None
    };

    if let Some(ref envelope_id) = env.envelope_id.as_deref().filter(|s| !s.is_empty()) {
        let ack = json!({ "envelope_id": envelope_id }).to_string();
        if let Err(reason) = send_ws(sink, WsMessage::Text(ack.into())).await {
            bridge.record_error(&reason);
            return Some(SessionExit::Reconnect {
                saw_hello: *saw_hello,
                reason,
            });
        }
    }

    match env.envelope_kind() {
        SocketEnvelopeKind::Hello => {
            *saw_hello = true;
            bridge.clear_error();
            bridge.notify(BridgeNotification::Connected {
                transport: "socket_mode".to_string(),
                team_id: bridge.identity().team_id.clone(),
                bot_user_id: bridge.identity().user_id.clone(),
            });
            None
        }
        SocketEnvelopeKind::Disconnect => {
            let reason = env
                .reason
                .unwrap_or_else(|| "disconnect_requested".to_string());
            let _ = tokio::time::timeout(ACK_SEND_TIMEOUT, sink.send(WsMessage::Close(None))).await;
            if reason == "link_disabled" {
                Some(SessionExit::Fatal(
                    "Slack Socket Mode disconnected: link_disabled (re-enable Socket Mode in Slack App settings)"
                        .to_string(),
                ))
            } else {
                Some(SessionExit::Reconnect {
                    saw_hello: *saw_hello,
                    reason: format!("disconnect: {reason}"),
                })
            }
        }
        SocketEnvelopeKind::EventsApi => {
            let payload = env.payload?;
            let cb = match parse_socket_event_callback(payload) {
                Ok(Some(cb)) => cb,
                Ok(None) => return None,
                Err(err) => {
                    bridge.record_error(&format!("invalid Socket Mode event payload: {err}"));
                    return None;
                }
            };
            let b = Arc::clone(bridge);
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(err) = b.handle_event_callback(cb).await {
                    b.record_error(&err);
                }
            });
            None
        }
        SocketEnvelopeKind::Other => None,
    }
}

fn parse_socket_event_callback(payload: serde_json::Value) -> Result<Option<EventCallback>, String> {
    if payload.get("type").is_some() {
        match serde_json::from_value::<EventsApiPayload>(payload).map_err(|e| e.to_string())? {
            EventsApiPayload::EventCallback(cb) => Ok(Some(*cb)),
            EventsApiPayload::UrlVerification { .. } | EventsApiPayload::Other => Ok(None),
        }
    } else {
        serde_json::from_value::<EventCallback>(payload)
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

async fn send_ws<S>(sink: &mut S, msg: WsMessage) -> Result<(), String>
where
    S: futures_util::Sink<WsMessage, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    match tokio::time::timeout(ACK_SEND_TIMEOUT, sink.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(format!(
            "Socket Mode write error: {}",
            redact_slack_text(&err.to_string())
        )),
        Err(_) => Err("Socket Mode write timed out".to_string()),
    }
}

async fn sleep_or_cancel(delay: Duration, stop: &CancellationToken) -> bool {
    tokio::select! {
        _ = stop.cancelled() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

#[cfg(feature = "wss-tls")]
fn ensure_wss_tls_ready() -> Result<(), String> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
    Ok(())
}

#[cfg(not(feature = "wss-tls"))]
fn ensure_wss_tls_ready() -> Result<(), String> {
    Err("wss:// Socket Mode requires building impromptu_slack with the 'wss-tls' feature".into())
}
