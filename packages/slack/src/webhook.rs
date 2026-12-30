//! Optional Slack Events API HTTP webhook (`axum`) with strict HMAC-SHA256
//! `X-Slack-Signature` verification (constant-time) and `<= 300s` replay guard.

use crate::bridge::{BridgeNotification, SlackBridge};
use crate::config::redact_slack_text;
use crate::events::{EventCallback, EventsApiPayload};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use hmac::{Hmac, Mac};
use impromptu_core::redact::ZeroizingSecret;
use serde_json::json;
use sha2::Sha256;
use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub const HEADER_SLACK_SIGNATURE: &str = "x-slack-signature";
pub const HEADER_SLACK_TIMESTAMP: &str = "x-slack-request-timestamp";
pub const SIGNATURE_VERSION_PREFIX: &str = "v0=";
pub const MAX_TIMESTAMP_SKEW_SECS: u64 = 300;
pub const MAX_WEBHOOK_BODY_BYTES: usize = 1024 * 1024;
const MAX_IN_FLIGHT_EVENTS: usize = 64;

type HmacSha256 = Hmac<Sha256>;

/// Reason a Slack request signature check failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureError {
    MissingSecret,
    MissingTimestamp,
    InvalidTimestamp,
    StaleTimestamp,
    MissingSignature,
    InvalidSignatureFormat,
    Mismatch,
}

impl fmt::Display for SignatureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSecret => f.write_str("signing secret is not configured"),
            Self::MissingTimestamp => f.write_str("missing X-Slack-Request-Timestamp header"),
            Self::InvalidTimestamp => f.write_str("invalid X-Slack-Request-Timestamp header"),
            Self::StaleTimestamp => f.write_str("stale X-Slack-Request-Timestamp"),
            Self::MissingSignature => f.write_str("missing X-Slack-Signature header"),
            Self::InvalidSignatureFormat => f.write_str("invalid X-Slack-Signature format"),
            Self::Mismatch => f.write_str("X-Slack-Signature mismatch"),
        }
    }
}

impl std::error::Error for SignatureError {}

/// Computes Slack's `v0=<lowercase-hex>` HMAC-SHA256 signature over
/// `v0:{timestamp}:{body}`.
pub fn compute_slack_signature(
    signing_secret: &str,
    timestamp: &str,
    body: &[u8],
) -> Result<String, SignatureError> {
    if signing_secret.is_empty() {
        return Err(SignatureError::MissingSecret);
    }
    let digest = compute_digest(signing_secret, timestamp, body)?;
    Ok(format!("{SIGNATURE_VERSION_PREFIX}{}", hex::encode(digest)))
}

fn compute_digest(
    signing_secret: &str,
    timestamp: &str,
    body: &[u8],
) -> Result<[u8; 32], SignatureError> {
    let mut mac = HmacSha256::new_from_slice(signing_secret.as_bytes())
        .map_err(|_| SignatureError::MissingSecret)?;
    mac.update(b"v0:");
    mac.update(timestamp.as_bytes());
    mac.update(b":");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// Verifies `X-Slack-Request-Timestamp` (`|now_secs - ts| <= 300`) and
/// `X-Slack-Signature` (`v0=<64-hex>`) using constant-time byte comparison.
pub fn verify_slack_signature(
    signing_secret: &str,
    timestamp_header: Option<&str>,
    signature_header: Option<&str>,
    body: &[u8],
    now_secs: i64,
) -> Result<(), SignatureError> {
    if signing_secret.is_empty() {
        return Err(SignatureError::MissingSecret);
    }
    let ts_raw = timestamp_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(SignatureError::MissingTimestamp)?;
    if !ts_raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SignatureError::InvalidTimestamp);
    }
    let ts = ts_raw
        .parse::<i64>()
        .map_err(|_| SignatureError::InvalidTimestamp)?;
    if now_secs.abs_diff(ts) > MAX_TIMESTAMP_SKEW_SECS {
        return Err(SignatureError::StaleTimestamp);
    }

    let sig_raw = signature_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(SignatureError::MissingSignature)?;
    let hex_part = sig_raw
        .strip_prefix(SIGNATURE_VERSION_PREFIX)
        .ok_or(SignatureError::InvalidSignatureFormat)?;
    if hex_part.len() != 64 {
        return Err(SignatureError::InvalidSignatureFormat);
    }
    let mut provided = [0u8; 32];
    hex::decode_to_slice(hex_part, &mut provided)
        .map_err(|_| SignatureError::InvalidSignatureFormat)?;

    let expected = compute_digest(signing_secret, ts_raw, body)?;
    if expected.ct_eq(&provided).into() {
        Ok(())
    } else {
        Err(SignatureError::Mismatch)
    }
}

/// Async callback invoked for each verified `event_callback`.
pub type EventHandler =
    Arc<dyn Fn(EventCallback) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Clock returning current Unix epoch seconds (injectable for deterministic tests).
pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Shared state for [`events_router`].
#[derive(Clone)]
pub struct EventsWebhookState {
    signing_secret: ZeroizingSecret,
    handler: EventHandler,
    clock: ClockFn,
    in_flight: Arc<Semaphore>,
}

impl EventsWebhookState {
    pub fn new(signing_secret: &str, handler: EventHandler) -> Self {
        Self {
            signing_secret: ZeroizingSecret::new(signing_secret),
            handler,
            clock: Arc::new(unix_now_secs),
            in_flight: Arc::new(Semaphore::new(MAX_IN_FLIGHT_EVENTS)),
        }
    }

    pub fn for_bridge(signing_secret: &str, bridge: Arc<SlackBridge>) -> Self {
        Self::new(
            signing_secret,
            Arc::new(move |cb| {
                let b = Arc::clone(&bridge);
                Box::pin(async move {
                    if let Err(err) = b.handle_event_callback(cb).await {
                        b.record_error(&err);
                    }
                })
            }),
        )
    }

    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }
}

/// Builds an `axum::Router` handling `POST <path>` for the Slack Events API.
pub fn events_router(path: &str, state: EventsWebhookState) -> Router {
    Router::new()
        .route(path, post(handle_events_post))
        .layer(DefaultBodyLimit::max(MAX_WEBHOOK_BODY_BYTES))
        .with_state(state)
}

async fn handle_events_post(
    State(state): State<EventsWebhookState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ts = headers
        .get(HEADER_SLACK_TIMESTAMP)
        .and_then(|v| v.to_str().ok());
    let sig = headers
        .get(HEADER_SLACK_SIGNATURE)
        .and_then(|v| v.to_str().ok());
    let now_secs = (state.clock)();

    // Always verify signature & timestamp BEFORE parsing JSON or answering
    // `url_verification` challenges.
    if let Err(err) =
        verify_slack_signature(state.signing_secret.as_str(), ts, sig, &body, now_secs)
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response();
    }

    let payload: EventsApiPayload = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": format!("invalid JSON payload: {}", redact_slack_text(&err.to_string())),
                })),
            )
                .into_response();
        }
    };

    match payload {
        EventsApiPayload::UrlVerification { challenge } => {
            (StatusCode::OK, Json(json!({ "challenge": challenge }))).into_response()
        }
        EventsApiPayload::EventCallback(cb) => {
            let Ok(permit) = Arc::clone(&state.in_flight).try_acquire_owned() else {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "ok": false, "error": "event queue busy" })),
                )
                    .into_response();
            };
            let handler = Arc::clone(&state.handler);
            tokio::spawn(async move {
                let _permit = permit;
                handler(*cb).await;
            });
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        EventsApiPayload::Other => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
    }
}

/// Binds and serves the Events API HTTP webhook for `bridge` until `stop` fires.
pub async fn serve_events_api(
    bridge: Arc<SlackBridge>,
    stop: CancellationToken,
) -> Result<(), String> {
    let cfg = bridge.config();
    let signing_secret = bridge.client().credentials().require_signing_secret()?;
    let addr: SocketAddr = cfg
        .events_bind_addr
        .parse()
        .map_err(|e| format!("invalid events_bind_addr '{}': {e}", cfg.events_bind_addr))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("failed to bind Slack Events API on {addr}: {e}"))?;
    let state = EventsWebhookState::for_bridge(signing_secret, Arc::clone(&bridge));
    let app = events_router(&cfg.events_path, state);

    bridge.notify(BridgeNotification::Connected {
        transport: "events_api".to_string(),
        team_id: bridge.identity().team_id.clone(),
        bot_user_id: bridge.identity().user_id.clone(),
    });

    let res = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            stop.cancelled().await;
        })
        .await
        .map_err(|e| format!("Slack Events API server error: {e}"));

    bridge.notify(BridgeNotification::Disconnected {
        transport: "events_api".to_string(),
        reason: match &res {
            Ok(()) => "shutdown".to_string(),
            Err(err) => redact_slack_text(err),
        },
    });
    res
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
