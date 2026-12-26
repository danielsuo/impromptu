use std::collections::BTreeSet;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderValue, Method, Request, StatusCode};
use axum::Router;
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Frame;
use impromptu_push_relay::{
    AttestationContext, AttestationError, AttestationMode, AttestationVerifier, Clock, KeyRing,
    LimitsConfig, RelayConfig, RelayState, MAX_TOKEN_TTL_SECS,
};
use ipnet::IpNet;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tower::ServiceExt;

use crate::{
    verify_apns_jwt, verify_fcm_oauth_form, CannedResp, FakeClock, Harness, RespGate,
    ANDROID_TOKEN, APP_ID, BASE_NOW_SECS, IOS_TOKEN,
};

struct GatedBody {
    rx: mpsc::UnboundedReceiver<Bytes>,
    pending: Arc<Notify>,
    signaled: bool,
}

impl hyper::body::Body for GatedBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(Frame::data(chunk)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                if !self.signaled {
                    self.signaled = true;
                    self.pending.notify_one();
                }
                Poll::Pending
            }
        }
    }
}

fn spawn_streaming_post(
    app: Router,
    path: &str,
    first_chunk: Bytes,
) -> (
    mpsc::UnboundedSender<Bytes>,
    Arc<Notify>,
    JoinHandle<(StatusCode, Value)>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    if !first_chunk.is_empty() {
        tx.send(first_chunk).expect("send first chunk");
    }
    let pending = Arc::new(Notify::new());
    let body = Body::new(GatedBody {
        rx,
        pending: Arc::clone(&pending),
        signaled: false,
    });
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .expect("build streaming req");
    let ip: IpAddr = "198.51.100.10".parse().expect("peer ip");
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(ip, 40000)));
    let handle = tokio::spawn(async move {
        let resp = app.oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = resp.into_body().collect().await.expect("read").to_bytes();
        let parsed = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, parsed)
    });
    (tx, pending, handle)
}

fn spawn_json_post(app: Router, path: &str, payload: Value) -> JoinHandle<(StatusCode, Value)> {
    let mut req = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .expect("build req");
    let ip: IpAddr = "198.51.100.10".parse().expect("peer ip");
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(ip, 40000)));
    tokio::spawn(async move {
        let resp = app.oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = resp.into_body().collect().await.expect("read").to_bytes();
        let parsed = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
        (status, parsed)
    })
}

fn split_json(payload: &Value) -> (Bytes, Bytes) {
    let raw = payload.to_string().into_bytes();
    let mid = raw.len() / 2;
    (
        Bytes::copy_from_slice(&raw[..mid]),
        Bytes::copy_from_slice(&raw[mid..]),
    )
}

struct GatedAttestationVerifier {
    gate: Arc<RespGate>,
}

#[async_trait]
impl AttestationVerifier for GatedAttestationVerifier {
    async fn verify(&self, _ctx: &AttestationContext<'_>) -> Result<(), AttestationError> {
        self.gate.arrived.notify_one();
        self.gate.release.notified().await;
        Ok(())
    }
}

#[tokio::test]
async fn push_relay_streaming_send_and_backward_clock_cannot_bypass_revocation_or_expiry() {
    let h = Harness::start_with(
        |cfg| {
            cfg.token_ttl_secs = 60;
            cfg.upstream_timeout = Duration::from_secs(10);
        },
        None,
    )
    .await;

    // Register r1 expiring at T = BASE_NOW_SECS + 60, then revoke it immediately.
    let r1 = h.register("ios", "prod", IOS_TOKEN).await;
    let tok1 = r1["relay_token"].as_str().unwrap().to_string();
    let (st, _, _) = h
        .post_json(
            "/v1/revoke",
            json!({ "relay_token": tok1, "revoke_secret": r1["revoke_secret"] }),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h.state.metrics_snapshot().active_tombstones, 1);

    // At T - 1s, open a streaming POST /v1/send and pause mid-body.
    h.clock.advance_secs(59);
    let r_live = h.register("ios", "prod", IOS_TOKEN).await;
    let (head, tail) = split_json(&json!({
        "v": 1,
        "relay_token": tok1,
        "msg_id": "m-toctou",
        "mode": "wake"
    }));
    let (tx, pending, send_task) = spawn_streaming_post(h.app.clone(), "/v1/send", head);
    pending.notified().await;

    // At T + 1s, purge the expired tombstone via metrics_snapshot.
    h.clock.advance_secs(2);
    assert_eq!(h.state.metrics_snapshot().active_tombstones, 0);

    // At T + 2s, finish the body: must fail closed with 401 and zero upstream sends.
    h.clock.advance_secs(1);
    tx.send(tail).expect("send tail");
    drop(tx);
    let (st, body) = send_task.await.expect("join send");
    assert_eq!(st, StatusCode::UNAUTHORIZED, "body={body}");
    assert_eq!(body, json!({ "error": "invalid_token" }));
    assert!(h.apns_prod.take_requests().is_empty());

    // Stepping the clock back to T - 5s after purge must still reject r1 (exp <= watermark),
    // while a route expiring past the watermark remains active and revocable.
    h.clock.advance_secs(-7);
    let (st, _, body) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok1, "msg_id": "m-rewind", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "body={body}");
    assert!(h.apns_prod.take_requests().is_empty());

    let live_tok = r_live["relay_token"].as_str().unwrap();
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": live_tok, "msg_id": "m-live", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    assert_eq!(h.apns_prod.take_requests().len(), 1);
    assert_eq!(
        h.post_json(
            "/v1/revoke",
            json!({ "relay_token": live_tok, "revoke_secret": r_live["revoke_secret"] }),
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": live_tok, "msg_id": "m-live-2", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::GONE
    );
}

#[tokio::test]
async fn push_relay_stale_410_and_streaming_revoke_do_not_evict_live_tombstone() {
    let h = Harness::start_with(
        |cfg| {
            cfg.token_ttl_secs = 60;
            cfg.limits.max_tombstones = 1;
            cfg.upstream_timeout = Duration::from_secs(10);
        },
        None,
    )
    .await;

    let r1 = h.register("ios", "prod", IOS_TOKEN).await;
    h.clock.advance_secs(30);
    let r2 = h.register("ios", "prod", IOS_TOKEN).await;
    assert_eq!(
        h.post_json(
            "/v1/revoke",
            json!({ "relay_token": r2["relay_token"], "revoke_secret": r2["revoke_secret"] }),
        )
        .await
        .0,
        StatusCode::OK
    );

    // At r1.exp - 1s, hold both an upstream 410 send and a streaming /v1/revoke for r1.
    h.clock.advance_secs(29);
    let gate = Arc::new(RespGate::default());
    h.apns_prod.enqueue(
        CannedResp::json(410, json!({ "reason": "Unregistered" })).with_gate(Arc::clone(&gate)),
    );
    let send_task = spawn_json_post(
        h.app.clone(),
        "/v1/send",
        json!({ "v": 1, "relay_token": r1["relay_token"], "msg_id": "m-r1", "mode": "wake" }),
    );
    gate.arrived.notified().await;

    let (rev_head, rev_tail) = split_json(&json!({
        "relay_token": r1["relay_token"],
        "revoke_secret": r1["revoke_secret"]
    }));
    let (rev_tx, rev_pending, rev_task) =
        spawn_streaming_post(h.app.clone(), "/v1/revoke", rev_head);
    rev_pending.notified().await;

    // Cross r1.exp (still before r2.exp) and release both operations.
    h.clock.advance_secs(2);
    gate.release.notify_one();
    assert_eq!(send_task.await.expect("join send").0, StatusCode::GONE);
    assert_eq!(h.apns_prod.take_requests().len(), 1);

    rev_tx.send(rev_tail).expect("send rev tail");
    drop(rev_tx);
    assert_eq!(
        rev_task.await.expect("join revoke").0,
        StatusCode::UNAUTHORIZED
    );

    // Neither expired operation may insert a tombstone or LRU-evict live r2.
    let snap = h.state.metrics_snapshot();
    assert_eq!(snap.tombstone_lru_evictions, 0);
    assert_eq!(snap.active_tombstones, 1);
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": r2["relay_token"], "msg_id": "m-r2", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::GONE
    );
    assert!(h.apns_prod.take_requests().is_empty());

    // Even after rewinding before r1.exp, the skipped post-expiry 410 keeps r1 rejected
    // without evicting live r2.
    h.clock.advance_secs(-5);
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": r1["relay_token"], "msg_id": "m-r1-rw", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert!(h.apns_prod.take_requests().is_empty());
    assert_eq!(h.state.metrics_snapshot().tombstone_lru_evictions, 0);

    // Slow attestation verification must mint expires_at from the post-await clock.
    let att_gate = Arc::new(RespGate::default());
    let verifier = Arc::new(GatedAttestationVerifier {
        gate: Arc::clone(&att_gate),
    });
    let ha = Harness::start_with(
        |cfg| {
            cfg.token_ttl_secs = 600;
        },
        Some(verifier),
    )
    .await;
    let reg_task = spawn_json_post(
        ha.app.clone(),
        "/v1/register",
        json!({
            "v": 1, "platform": "ios", "app_id": APP_ID, "env": "prod", "push_token": IOS_TOKEN
        }),
    );
    att_gate.arrived.notified().await;
    ha.clock.advance_secs(120);
    att_gate.release.notify_one();
    let (st, reg_body) = reg_task.await.expect("join reg");
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        reg_body["expires_at"].as_i64(),
        Some((BASE_NOW_SECS + 120 + 600) * 1000)
    );
}

#[tokio::test(start_paused = true)]
async fn push_relay_stalled_request_body_times_out_with_400() {
    let keyring = KeyRing::new("k1", [("k1".to_string(), [0x11u8; 32])]).expect("keyring");
    let cfg = RelayConfig {
        bind: "127.0.0.1:0".parse().expect("bind"),
        metrics_bind: None,
        keyring,
        token_ttl_secs: MAX_TOKEN_TTL_SECS,
        allowed_app_ids: BTreeSet::from([APP_ID.to_string()]),
        trusted_proxies: Vec::new(),
        attestation_mode: AttestationMode::Optional,
        apns: None,
        fcm: None,
        limits: LimitsConfig::default(),
        upstream_timeout: Duration::from_secs(10),
        log_interval: Duration::from_secs(60),
    };
    let clock = FakeClock::new(BASE_NOW_SECS);
    let state =
        Arc::new(RelayState::with_deps(cfg, clock as Arc<dyn Clock>, None, None).expect("state"));
    let (tx, pending, handle) =
        spawn_streaming_post(state.router(), "/v1/send", Bytes::from_static(b"{\"v\":1"));
    pending.notified().await;

    tokio::time::advance(Duration::from_secs(9)).await;
    tokio::task::yield_now().await;
    assert!(!handle.is_finished(), "body read timed out early");

    tokio::time::advance(Duration::from_secs(2)).await;
    let (st, body) = tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("stalled body must time out within 10s")
        .expect("join send");
    drop(tx);
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "request_timeout" }));
}

#[tokio::test]
async fn push_relay_apns_jwt_retry_no_rollback_and_backward_skew_policy() {
    let h = Harness::start_with(
        |cfg| {
            cfg.upstream_timeout = Duration::from_secs(10);
        },
        None,
    )
    .await;
    let reg = h.register("ios", "prod", IOS_TOKEN).await;
    let tok = reg["relay_token"].as_str().unwrap().to_string();

    // Start request A at t0 and hold its 403 ExpiredProviderToken in flight.
    let gate_a = Arc::new(RespGate::default());
    h.apns_prod.enqueue(
        CannedResp::json(403, json!({ "reason": "ExpiredProviderToken" }))
            .with_gate(Arc::clone(&gate_a)),
    );
    let task_a = spawn_json_post(
        h.app.clone(),
        "/v1/send",
        json!({ "v": 1, "relay_token": tok, "msg_id": "m-a", "mode": "wake" }),
    );
    gate_a.arrived.notified().await;

    // Advance 120s (past the 60s skew window) so only an in-lock clock read avoids rollback.
    h.clock.advance_secs(120);
    h.apns_prod.enqueue(CannedResp::json(
        403,
        json!({ "reason": "ExpiredProviderToken" }),
    ));
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-b", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );

    // Release A: its retry must reuse B's newly minted JWT with no 3rd older-iat JWT.
    gate_a.release.notify_one();
    assert_eq!(task_a.await.expect("join a").0, StatusCode::ACCEPTED);
    let reqs = h.apns_prod.take_requests();
    assert_eq!(reqs.len(), 4);
    let jwt1 = verify_apns_jwt(reqs[0].headers.get("authorization").unwrap(), BASE_NOW_SECS);
    assert_eq!(
        reqs[1].headers.get("authorization").unwrap(),
        &format!("bearer {jwt1}")
    );
    let jwt2 = verify_apns_jwt(
        reqs[2].headers.get("authorization").unwrap(),
        BASE_NOW_SECS + 120,
    );
    assert_ne!(jwt1, jwt2);
    assert_eq!(
        reqs[3].headers.get("authorization").unwrap(),
        &format!("bearer {jwt2}"),
        "in-flight retry must reuse concurrent refresh JWT instead of minting an older one"
    );

    // A solo in-flight ExpiredProviderToken retry must sign with the fresh post-await clock.
    let gate_solo = Arc::new(RespGate::default());
    h.apns_prod.enqueue(
        CannedResp::json(403, json!({ "reason": "ExpiredProviderToken" }))
            .with_gate(Arc::clone(&gate_solo)),
    );
    let task_solo = spawn_json_post(
        h.app.clone(),
        "/v1/send",
        json!({ "v": 1, "relay_token": tok, "msg_id": "m-solo", "mode": "wake" }),
    );
    gate_solo.arrived.notified().await;
    h.clock.advance_secs(60);
    gate_solo.release.notify_one();
    assert_eq!(task_solo.await.expect("join solo").0, StatusCode::ACCEPTED);
    let solo_reqs = h.apns_prod.take_requests();
    assert_eq!(solo_reqs.len(), 2);
    let jwt3 = verify_apns_jwt(
        solo_reqs[1].headers.get("authorization").unwrap(),
        BASE_NOW_SECS + 180,
    );
    assert_ne!(jwt2, jwt3);

    // A slow-body request started before a 45m rotation must also reuse the rotated JWT.
    let (head, tail) = split_json(&json!({
        "v": 1, "relay_token": tok, "msg_id": "m-slow", "mode": "wake"
    }));
    let (tx, pending, slow_task) = spawn_streaming_post(h.app.clone(), "/v1/send", head);
    pending.notified().await;
    h.clock.advance_secs(2700);
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-rot", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    tx.send(tail).expect("send tail");
    drop(tx);
    assert_eq!(slow_task.await.expect("join slow").0, StatusCode::ACCEPTED);
    let rot_reqs = h.apns_prod.take_requests();
    assert_eq!(rot_reqs.len(), 2);
    let jwt4 = verify_apns_jwt(
        rot_reqs[0].headers.get("authorization").unwrap(),
        BASE_NOW_SECS + 2880,
    );
    assert_eq!(
        rot_reqs[1].headers.get("authorization").unwrap(),
        &format!("bearer {jwt4}")
    );

    // Backward steps <= 60s reuse the cached JWT; a 61s backward jump refreshes it.
    for (delta, mid) in [(-30, "m-back-30"), (-30, "m-back-60")] {
        h.clock.advance_secs(delta);
        assert_eq!(
            h.post_json(
                "/v1/send",
                json!({ "v": 1, "relay_token": tok, "msg_id": mid, "mode": "wake" }),
            )
            .await
            .0,
            StatusCode::ACCEPTED
        );
        let r = h.apns_prod.take_requests();
        assert_eq!(
            r[0].headers.get("authorization").unwrap(),
            &format!("bearer {jwt4}"),
            "{mid} should reuse cached JWT"
        );
    }
    h.clock.advance_secs(-1);
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-back-61", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    let r = h.apns_prod.take_requests();
    let jwt5 = verify_apns_jwt(
        r[0].headers.get("authorization").unwrap(),
        BASE_NOW_SECS + 2819,
    );
    assert_ne!(jwt4, jwt5);
}

#[tokio::test]
async fn push_relay_fcm_oauth_retry_samples_clock_in_lock_and_handles_skew() {
    let h = Harness::start_with(
        |cfg| {
            cfg.upstream_timeout = Duration::from_secs(10);
        },
        None,
    )
    .await;
    let aud = format!("{}/token", h.fcm.base_url);
    let reg = h.register("android", "prod", ANDROID_TOKEN).await;
    let tok = reg["relay_token"].as_str().unwrap().to_string();

    h.clock.advance_secs(1000);
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m0", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    h.fcm.take_sends();
    assert_eq!(h.fcm.token_requests().len(), 1);

    // Concurrent 401 retry reuses the newly fetched token without a 3rd OAuth2 exchange.
    let gate_a = Arc::new(RespGate::default());
    h.fcm.enqueue_send(
        CannedResp::json(401, json!({ "error": { "status": "UNAUTHENTICATED" } }))
            .with_gate(Arc::clone(&gate_a)),
    );
    let task_a = spawn_json_post(
        h.app.clone(),
        "/v1/send",
        json!({ "v": 1, "relay_token": tok, "msg_id": "m-a", "mode": "wake" }),
    );
    gate_a.arrived.notified().await;

    h.clock.advance_secs(120);
    h.fcm.enqueue_send(CannedResp::json(
        401,
        json!({ "error": { "status": "UNAUTHENTICATED" } }),
    ));
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-b", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    gate_a.release.notify_one();
    assert_eq!(task_a.await.expect("join a").0, StatusCode::ACCEPTED);
    assert_eq!(h.fcm.token_requests().len(), 2);
    let sends = h.fcm.take_sends();
    assert_eq!(sends.len(), 4);
    assert_eq!(
        sends[3].headers.get("authorization").unwrap(),
        "Bearer oauth_tok_secret_2"
    );

    // Solo in-flight 401 retry signs the OAuth2 assertion with the fresh clock.
    let gate_c = Arc::new(RespGate::default());
    h.fcm.enqueue_send(
        CannedResp::json(401, json!({ "error": { "status": "UNAUTHENTICATED" } }))
            .with_gate(Arc::clone(&gate_c)),
    );
    let task_c = spawn_json_post(
        h.app.clone(),
        "/v1/send",
        json!({ "v": 1, "relay_token": tok, "msg_id": "m-c", "mode": "wake" }),
    );
    gate_c.arrived.notified().await;
    h.clock.advance_secs(80);
    gate_c.release.notify_one();
    assert_eq!(task_c.await.expect("join c").0, StatusCode::ACCEPTED);
    let tok_reqs = h.fcm.token_requests();
    assert_eq!(tok_reqs.len(), 3);
    verify_fcm_oauth_form(&tok_reqs[2].body, &aud, BASE_NOW_SECS + 1200);

    // Backward step of 60s reuses cached OAuth2 token; 61s refreshes proactively.
    h.clock.advance_secs(-60);
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-back-60", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    assert_eq!(h.fcm.token_requests().len(), 3);

    h.clock.advance_secs(-1);
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-back-61", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    let tok_reqs = h.fcm.token_requests();
    assert_eq!(tok_reqs.len(), 4);
    verify_fcm_oauth_form(&tok_reqs[3].body, &aud, BASE_NOW_SECS + 1139);
}

#[tokio::test]
async fn push_relay_headers_xff_non_ascii_apns_id_and_collapse_scoping() {
    let h = Harness::start_with(
        |cfg| {
            cfg.limits.ip_per_min = 2;
            cfg.trusted_proxies = vec!["10.0.0.0/8".parse::<IpNet>().unwrap()];
        },
        None,
    )
    .await;

    // Default 404/405 responses on both routers carry security headers.
    for (router, method, uri, expected) in [
        (
            h.app.clone(),
            Method::GET,
            "/metrics",
            StatusCode::NOT_FOUND,
        ),
        (
            h.app.clone(),
            Method::GET,
            "/v1/send",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            h.state.metrics_router(),
            Method::GET,
            "/nope",
            StatusCode::NOT_FOUND,
        ),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), expected);
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .map(|v| v.as_bytes()),
            Some(&b"no-store"[..])
        );
        assert_eq!(
            resp.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .map(|v| v.as_bytes()),
            Some(&b"nosniff"[..])
        );
    }

    // Non-ASCII client prefix in X-Forwarded-For must not fall back to the proxy bucket.
    let reg_body = json!({
        "v": 1, "platform": "ios", "app_id": APP_ID, "env": "prod", "push_token": IOS_TOKEN
    });
    for _ in 0..2 {
        assert_eq!(
            h.post_json_from(
                "/v1/register",
                reg_body.clone(),
                "10.1.2.3",
                &[("x-forwarded-for", "2001:db8:abcd:0001::1, 10.9.9.9")],
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let mut bad_xff = Request::builder()
        .method(Method::POST)
        .uri("/v1/register")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(reg_body.to_string()))
        .unwrap();
    bad_xff.headers_mut().insert(
        "x-forwarded-for",
        HeaderValue::from_bytes(b"\xff\xfe, 2001:db8:abcd:0001::2, 10.9.9.9").unwrap(),
    );
    bad_xff.extensions_mut().insert(ConnectInfo(SocketAddr::new(
        "10.1.2.3".parse().unwrap(),
        40000,
    )));
    assert_eq!(
        h.app.clone().oneshot(bad_xff).await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    // Rate limiting for a new IP stays active after a backward clock jump.
    h.clock.advance_secs(-300);
    for expected in [
        StatusCode::OK,
        StatusCode::OK,
        StatusCode::TOO_MANY_REQUESTS,
    ] {
        assert_eq!(
            h.post_json_from("/v1/register", reg_body.clone(), "203.0.113.42", &[])
                .await
                .0,
            expected
        );
    }

    // Two routes sharing one collapse_key get distinct upstream IDs; apns-id is lowercased
    // while imp.mid stays verbatim for HPKE AAD.
    let h2 = Harness::start().await;
    let r1 = h2.register("ios", "prod", IOS_TOKEN).await;
    let r2 = h2.register("ios", "prod", IOS_TOKEN).await;
    let upper_uuid = "01948B7E-4C10-7A21-9B33-8E1F0A2B3C4D";
    for (reg, mid) in [(&r1, upper_uuid), (&r1, "m-same"), (&r2, "m-other")] {
        assert_eq!(
            h2.post_json(
                "/v1/send",
                json!({
                    "v": 1,
                    "relay_token": reg["relay_token"],
                    "msg_id": mid,
                    "mode": "wake",
                    "collapse_key": "shared-thread"
                }),
            )
            .await
            .0,
            StatusCode::ACCEPTED
        );
    }
    let reqs = h2.apns_prod.take_requests();
    assert_eq!(
        reqs[0].headers.get("apns-id").unwrap(),
        "01948b7e-4c10-7a21-9b33-8e1f0a2b3c4d"
    );
    let body0: Value = serde_json::from_str(&reqs[0].body).unwrap();
    assert_eq!(body0["imp"]["mid"], upper_uuid);
    let ck1a = reqs[0].headers.get("apns-collapse-id").unwrap();
    let ck1b = reqs[1].headers.get("apns-collapse-id").unwrap();
    let ck2 = reqs[2].headers.get("apns-collapse-id").unwrap();
    assert_eq!(ck1a, ck1b);
    assert_ne!(ck1a, ck2);
    assert_ne!(ck1a, "shared-thread");
}
