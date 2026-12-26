//! Axum HTTP router and request handlers for the stateless push relay.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, FailedToBufferBody};
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::json;

use crate::apns::ApnsClient;
use crate::attestation::{
    AllowAllAttestation, AttestationContext, AttestationError, AttestationMode,
    AttestationVerifier, RejectAllAttestation,
};
use crate::config::{ConfigError, RelayConfig};
use crate::fcm::FcmClient;
use crate::limits::{AbuseGuard, RouteStatus};
use crate::metrics::{
    AggregateLogRecord, Endpoint, LogSink, Metrics, MetricsSnapshot, PlatformLabel, PushKindLabel,
    StderrLogSink,
};
use crate::token::{sha256_bytes, KeyRing};
use crate::upstream::UpstreamError;
use crate::wire::{
    parse_register, parse_revoke, parse_send, Platform, SendPayload, MAX_REGISTER_BODY_BYTES,
    MAX_REVOKE_BODY_BYTES, MAX_SEND_BODY_BYTES,
};

const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Wall-clock source in Unix epoch milliseconds.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// Default [`Clock`] backed by [`SystemTime`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
            Err(_) => 0,
        }
    }
}

/// Shared stateless relay runtime holding keys, forwarders, and bounded ephemeral tables.
pub struct RelayState {
    keyring: KeyRing,
    token_ttl_secs: i64,
    allowed_app_ids: BTreeSet<String>,
    attestation_mode: AttestationMode,
    verifier: Arc<dyn AttestationVerifier>,
    apns: Option<ApnsClient>,
    fcm: Option<FcmClient>,
    abuse: AbuseGuard,
    metrics: Metrics,
    clock: Arc<dyn Clock>,
    log_sink: Option<Arc<dyn LogSink>>,
}

impl RelayState {
    /// Constructs a production [`RelayState`] using [`SystemClock`] and [`StderrLogSink`].
    pub fn new(cfg: RelayConfig) -> Result<Self, ConfigError> {
        Self::with_deps(
            cfg,
            Arc::new(SystemClock),
            None,
            Some(Arc::new(StderrLogSink)),
        )
    }

    /// Constructs a [`RelayState`] with an explicit clock, attestation verifier, and log sink.
    pub fn with_deps(
        cfg: RelayConfig,
        clock: Arc<dyn Clock>,
        verifier: Option<Arc<dyn AttestationVerifier>>,
        log_sink: Option<Arc<dyn LogSink>>,
    ) -> Result<Self, ConfigError> {
        cfg.validate()?;
        let apns = cfg
            .apns
            .map(|c| ApnsClient::new(c, cfg.upstream_timeout, Arc::clone(&clock)))
            .transpose()?;
        let fcm = cfg
            .fcm
            .map(|c| FcmClient::new(c, cfg.upstream_timeout, Arc::clone(&clock)))
            .transpose()?;
        let abuse = AbuseGuard::new(cfg.limits, cfg.trusted_proxies, Arc::clone(&clock))
            .map_err(ConfigError::new)?;
        let verifier = verifier.unwrap_or_else(|| match cfg.attestation_mode {
            AttestationMode::Optional => Arc::new(AllowAllAttestation),
            AttestationMode::Required => Arc::new(RejectAllAttestation),
        });
        Ok(Self {
            keyring: cfg.keyring,
            token_ttl_secs: cfg.token_ttl_secs,
            allowed_app_ids: cfg.allowed_app_ids,
            attestation_mode: cfg.attestation_mode,
            verifier,
            apns,
            fcm,
            abuse,
            metrics: Metrics::default(),
            clock,
            log_sink,
        })
    }

    /// Returns the public HTTP router (`GET /healthz`, `POST /v1/{register,send,revoke}`).
    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/healthz", get(handle_healthz))
            .route(
                "/v1/register",
                post(handle_register).layer(DefaultBodyLimit::max(MAX_REGISTER_BODY_BYTES)),
            )
            .route(
                "/v1/send",
                post(handle_send).layer(DefaultBodyLimit::max(MAX_SEND_BODY_BYTES)),
            )
            .route(
                "/v1/revoke",
                post(handle_revoke).layer(DefaultBodyLimit::max(MAX_REVOKE_BODY_BYTES)),
            )
            .layer(map_response(add_security_headers))
            .with_state(Arc::clone(self))
    }

    /// Returns the separate internal metrics router serving `GET /metrics`.
    pub fn metrics_router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/metrics", get(handle_metrics))
            .layer(map_response(add_security_headers))
            .with_state(Arc::clone(self))
    }

    /// Returns a point-in-time aggregate-only metrics snapshot after purging expired entries.
    pub fn metrics_snapshot(&self) -> MetricsSnapshot {
        self.metrics.snapshot(self.abuse.stats())
    }

    /// Emits one aggregate-only metrics summary record to the configured [`LogSink`].
    pub fn emit_metrics_summary(&self) {
        let Some(ref sink) = self.log_sink else {
            return;
        };
        let snapshot = self.metrics_snapshot();
        let record = AggregateLogRecord {
            event: "relay_metrics",
            ts_secs: self.clock.now_ms().div_euclid(1000),
            snapshot,
        };
        sink.emit(&record);
    }

    fn finish(
        &self,
        endpoint: Endpoint,
        platform: PlatformLabel,
        kind: PushKindLabel,
        started: Instant,
        resp: Response,
    ) -> Response {
        self.metrics.record(
            endpoint,
            platform,
            kind,
            resp.status().as_u16(),
            started.elapsed(),
        );
        resp
    }
}

async fn add_security_headers(mut resp: Response) -> Response {
    let headers = resp.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

fn json_resp(status: StatusCode, body: impl Serialize, retry_after: Option<u64>) -> Response {
    let mut headers = HeaderMap::new();
    if let Some(secs) = retry_after {
        if let Ok(val) = HeaderValue::from_str(&secs.max(1).to_string()) {
            headers.insert(header::RETRY_AFTER, val);
        }
    }
    (status, headers, Json(body)).into_response()
}

fn err_resp(status: StatusCode, code: &'static str, retry_after: Option<u64>) -> Response {
    json_resp(status, json!({ "error": code }), retry_after)
}

fn peer_ip_of(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    let Some(raw) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let media = raw.split(';').next().map(str::trim).unwrap_or("");
    media.eq_ignore_ascii_case("application/json")
}

async fn read_json_body(req: Request, max_bytes: usize) -> Result<Bytes, Response> {
    for val in req.headers().get_all(header::CONTENT_LENGTH) {
        let Ok(len) = val
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .ok_or(())
        else {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_content_length",
                None,
            ));
        };
        if len > max_bytes {
            return Err(err_resp(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                None,
            ));
        }
    }
    if !is_json_content_type(req.headers()) {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_content_type",
            None,
        ));
    }
    let buffered =
        match tokio::time::timeout(BODY_READ_TIMEOUT, Bytes::from_request(req, &())).await {
            Ok(res) => res,
            Err(_) => return Err(err_resp(StatusCode::BAD_REQUEST, "request_timeout", None)),
        };
    match buffered {
        Ok(bytes) if bytes.len() <= max_bytes => Ok(bytes),
        Ok(_) => Err(err_resp(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            None,
        )),
        Err(BytesRejection::FailedToBufferBody(FailedToBufferBody::LengthLimitError(_))) => Err(
            err_resp(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", None),
        ),
        Err(_) => Err(err_resp(StatusCode::BAD_REQUEST, "invalid_body", None)),
    }
}

async fn handle_healthz(State(state): State<Arc<RelayState>>) -> Response {
    let started = Instant::now();
    let resp = json_resp(
        StatusCode::OK,
        json!({
            "ok": true,
            "apns_configured": state.apns.is_some(),
            "fcm_configured": state.fcm.is_some(),
        }),
        None,
    );
    state.finish(
        Endpoint::Healthz,
        PlatformLabel::Unknown,
        PushKindLabel::None,
        started,
        resp,
    )
}

async fn handle_metrics(State(state): State<Arc<RelayState>>) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    (
        StatusCode::OK,
        headers,
        state.metrics_snapshot().to_prometheus(),
    )
        .into_response()
}

async fn handle_register(State(state): State<Arc<RelayState>>, req: Request) -> Response {
    let started = Instant::now();
    let mut platform = PlatformLabel::Unknown;
    let resp = register_inner(&state, req, &mut platform).await;
    state.finish(
        Endpoint::Register,
        platform,
        PushKindLabel::None,
        started,
        resp,
    )
}

async fn register_inner(
    state: &RelayState,
    req: Request,
    platform_out: &mut PlatformLabel,
) -> Response {
    if let Err(retry) = state.abuse.check_ip(peer_ip_of(&req), req.headers()) {
        return err_resp(StatusCode::TOO_MANY_REQUESTS, "rate_limited", Some(retry));
    }
    let bytes = match read_json_body(req, MAX_REGISTER_BODY_BYTES).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let parsed = match parse_register(&bytes) {
        Ok(p) => p,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e.0, None),
    };
    *platform_out = PlatformLabel::from_platform(parsed.platform);

    if !state.allowed_app_ids.contains(&parsed.app_id) {
        return err_resp(StatusCode::FORBIDDEN, "app_id_not_allowed", None);
    }
    if state.attestation_mode == AttestationMode::Required && parsed.attestation.is_none() {
        return err_resp(StatusCode::UNAUTHORIZED, "attestation_required", None);
    }
    let ctx = AttestationContext {
        platform: parsed.platform,
        app_id: &parsed.app_id,
        env: parsed.env,
        push_token_sha256: sha256_bytes(parsed.push_token.as_bytes()),
        attestation: parsed.attestation.as_deref().map(String::as_str),
    };
    if let Err(err) = state.verifier.verify(&ctx).await {
        return match err {
            AttestationError::Missing => {
                err_resp(StatusCode::UNAUTHORIZED, "attestation_required", None)
            }
            AttestationError::Invalid => {
                err_resp(StatusCode::UNAUTHORIZED, "invalid_attestation", None)
            }
            AttestationError::Unavailable => err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "attestation_unavailable",
                None,
            ),
        };
    }

    let now_secs = state.clock.now_ms().div_euclid(1000);
    let Ok(minted) = state.keyring.mint(
        parsed.platform,
        &parsed.app_id,
        parsed.env,
        parsed.push_token.as_str(),
        now_secs,
        state.token_ttl_secs,
    ) else {
        return err_resp(StatusCode::SERVICE_UNAVAILABLE, "unavailable", None);
    };

    json_resp(
        StatusCode::OK,
        json!({
            "relay_token": minted.relay_token.as_str(),
            "route_id": minted.route_id,
            "revoke_secret": minted.revoke_secret.as_str(),
            "expires_at": minted.expires_at_ms,
        }),
        None,
    )
}

async fn handle_send(State(state): State<Arc<RelayState>>, req: Request) -> Response {
    let started = Instant::now();
    let mut platform = PlatformLabel::Unknown;
    let mut kind = PushKindLabel::None;
    let resp = send_inner(&state, req, &mut platform, &mut kind).await;
    state.finish(Endpoint::Send, platform, kind, started, resp)
}

async fn send_inner(
    state: &RelayState,
    req: Request,
    platform_out: &mut PlatformLabel,
    kind_out: &mut PushKindLabel,
) -> Response {
    if let Err(retry) = state.abuse.check_ip(peer_ip_of(&req), req.headers()) {
        return err_resp(StatusCode::TOO_MANY_REQUESTS, "rate_limited", Some(retry));
    }
    let bytes = match read_json_body(req, MAX_SEND_BODY_BYTES).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let now_secs = state.clock.now_ms().div_euclid(1000);
    let parsed = match parse_send(&bytes, now_secs) {
        Ok(p) => p,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e.0, None),
    };
    *kind_out = PushKindLabel::from_payload(&parsed.payload);

    let Ok(route) = state.keyring.unseal(parsed.relay_token.as_str(), now_secs) else {
        return err_resp(StatusCode::UNAUTHORIZED, "invalid_token", None);
    };
    *platform_out = PlatformLabel::from_platform(route.platform);

    if !state.allowed_app_ids.contains(&route.app_id) {
        return err_resp(StatusCode::UNAUTHORIZED, "invalid_token", None);
    }
    match state
        .abuse
        .check_route_status(&route.route_hash, route.exp_ms())
    {
        RouteStatus::Active => {}
        RouteStatus::Expired => return err_resp(StatusCode::UNAUTHORIZED, "invalid_token", None),
        RouteStatus::Revoked => return err_resp(StatusCode::GONE, "unregistered", None),
    }
    if route.platform == Platform::Android && matches!(parsed.payload, SendPayload::LiveActivity(_))
    {
        return err_resp(StatusCode::BAD_REQUEST, "unsupported_platform", None);
    }
    if let Err(retry) = state
        .abuse
        .check_route(route.route_hash, parsed.payload.is_silent())
    {
        return err_resp(StatusCode::TOO_MANY_REQUESTS, "rate_limited", Some(retry));
    }

    let outcome = match route.platform {
        Platform::Ios => match state.apns {
            Some(ref client) => client.send(&route, &parsed).await,
            None => Err(UpstreamError::Unavailable {
                retry_after_secs: None,
            }),
        },
        Platform::Android => match state.fcm {
            Some(ref client) => client.send(&route, &parsed).await,
            None => Err(UpstreamError::Unavailable {
                retry_after_secs: None,
            }),
        },
    };

    match outcome {
        Ok(()) => json_resp(StatusCode::ACCEPTED, json!({ "ok": true }), None),
        Err(UpstreamError::Unregistered) => {
            state.abuse.revoke(route.route_hash, route.exp_ms());
            err_resp(StatusCode::GONE, "unregistered", None)
        }
        Err(UpstreamError::PayloadTooLarge) => {
            err_resp(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", None)
        }
        Err(UpstreamError::RateLimited { retry_after_secs }) => err_resp(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            Some(retry_after_secs),
        ),
        Err(UpstreamError::BadGateway) => err_resp(StatusCode::BAD_GATEWAY, "upstream_error", None),
        Err(UpstreamError::Unavailable { retry_after_secs }) => err_resp(
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream_unavailable",
            retry_after_secs,
        ),
    }
}

async fn handle_revoke(State(state): State<Arc<RelayState>>, req: Request) -> Response {
    let started = Instant::now();
    let mut platform = PlatformLabel::Unknown;
    let resp = revoke_inner(&state, req, &mut platform).await;
    state.finish(
        Endpoint::Revoke,
        platform,
        PushKindLabel::None,
        started,
        resp,
    )
}

async fn revoke_inner(
    state: &RelayState,
    req: Request,
    platform_out: &mut PlatformLabel,
) -> Response {
    if let Err(retry) = state.abuse.check_ip(peer_ip_of(&req), req.headers()) {
        return err_resp(StatusCode::TOO_MANY_REQUESTS, "rate_limited", Some(retry));
    }
    let bytes = match read_json_body(req, MAX_REVOKE_BODY_BYTES).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let parsed = match parse_revoke(&bytes) {
        Ok(p) => p,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e.0, None),
    };
    let now_secs = state.clock.now_ms().div_euclid(1000);
    let Ok(route) = state.keyring.unseal(parsed.relay_token.as_str(), now_secs) else {
        return err_resp(StatusCode::UNAUTHORIZED, "invalid_token", None);
    };
    *platform_out = PlatformLabel::from_platform(route.platform);

    if !route.verify_revoke_secret(parsed.revoke_secret.as_str()) {
        return err_resp(StatusCode::UNAUTHORIZED, "invalid_revoke_secret", None);
    }
    if !state.abuse.revoke(route.route_hash, route.exp_ms()) {
        return err_resp(StatusCode::UNAUTHORIZED, "invalid_token", None);
    }
    json_resp(StatusCode::OK, json!({ "ok": true }), None)
}
