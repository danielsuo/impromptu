use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode, Version};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use bytes::Bytes;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use clap::Parser;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use impromptu_push_relay::{
    AggregateLogRecord, ApnsConfig, AttestationContext, AttestationError, AttestationMode,
    AttestationVerifier, CliArgs, Clock, FcmConfig, KeyRing, LimitsConfig, LogSink, Platform,
    RelayConfig, RelayState, MAX_SEND_BODY_BYTES, MAX_TOKEN_TTL_SECS,
};
use ipnet::IpNet;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature as EcdsaSig, SigningKey as EcdsaSigningKey, VerifyingKey as EcdsaVk};
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use rand_core::OsRng;
use rsa::pkcs1v15::{Signature as RsaSig, VerifyingKey as RsaVk};
use rsa::RsaPrivateKey;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tower::ServiceExt;

mod concurrency_test;

const BASE_NOW_SECS: i64 = 1_798_252_800;
const APP_ID: &str = "is.suo.impromptu";
const IOS_TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const IOS_TOKEN_UPPER: &str = "00112233445566778899AABBCCDDEEFF00112233445566778899AABBCCDDEEFF";
const ANDROID_TOKEN: &str = "fcm_dev_tok_9f8e7d6c:APA91bExampleOpaqueRegistrationToken_1234567890";
const MSG_UUID: &str = "01948b7e-4c10-7a21-9b33-8e1f0a2b3c4d";

struct TestKeys {
    apns_pem: String,
    apns_vk: EcdsaVk,
    fcm_pem: String,
    fcm_vk: RsaVk<Sha256>,
}

fn test_keys() -> &'static TestKeys {
    static KEYS: OnceLock<TestKeys> = OnceLock::new();
    KEYS.get_or_init(|| {
        let apns_sk = EcdsaSigningKey::random(&mut OsRng);
        let apns_vk = *apns_sk.verifying_key();
        let apns_pem = apns_sk
            .to_pkcs8_pem(LineEnding::LF)
            .expect("encode p256 pem")
            .to_string();

        let fcm_sk = RsaPrivateKey::new(&mut OsRng, 2048).expect("generate rsa-2048 key");
        let fcm_vk = RsaVk::<Sha256>::new(fcm_sk.to_public_key());
        let fcm_pem = fcm_sk
            .to_pkcs8_pem(LineEnding::LF)
            .expect("encode rsa pem")
            .to_string();

        TestKeys {
            apns_pem,
            apns_vk,
            fcm_pem,
            fcm_vk,
        }
    })
}

#[derive(Debug)]
struct FakeClock {
    now_ms: AtomicI64,
}

impl FakeClock {
    fn new(now_secs: i64) -> Arc<Self> {
        Arc::new(Self {
            now_ms: AtomicI64::new(now_secs * 1000),
        })
    }

    fn advance_secs(&self, secs: i64) {
        self.now_ms.fetch_add(secs * 1000, Ordering::SeqCst);
    }

    fn now_secs(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst) / 1000
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct RecordingLogSink {
    lines: Mutex<Vec<String>>,
}

impl RecordingLogSink {
    fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("log lock").clone()
    }
}

impl LogSink for RecordingLogSink {
    fn emit(&self, record: &AggregateLogRecord) {
        self.lines
            .lock()
            .expect("log lock")
            .push(record.to_json_line());
    }
}

#[derive(Clone, Debug)]
struct RecordedReq {
    version: Version,
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

#[derive(Default)]
struct RespGate {
    arrived: Notify,
    release: Notify,
}

#[derive(Clone)]
struct CannedResp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
    delay: Duration,
    gate: Option<Arc<RespGate>>,
}

impl CannedResp {
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.to_string(),
            delay: Duration::ZERO,
            gate: None,
        }
    }

    fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_string(), v.to_string()));
        self
    }

    fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn with_gate(mut self, gate: Arc<RespGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    async fn wait(&self) {
        if let Some(ref gate) = self.gate {
            gate.arrived.notify_one();
            gate.release.notified().await;
        }
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
    }
}

#[derive(Default)]
struct ApnsServerState {
    requests: Mutex<Vec<RecordedReq>>,
    queue: Mutex<VecDeque<CannedResp>>,
}

struct MockApnsH2 {
    base_url: String,
    state: Arc<ApnsServerState>,
    handle: JoinHandle<()>,
}

impl Drop for MockApnsH2 {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockApnsH2 {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind apns h2");
        let addr = listener.local_addr().expect("apns addr");
        let state = Arc::new(ApnsServerState::default());
        let shared = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let conn_state = Arc::clone(&shared);
                tokio::spawn(async move {
                    let svc = service_fn(move |req: hyper::Request<Incoming>| {
                        let st = Arc::clone(&conn_state);
                        async move {
                            let version = req.version();
                            let method = req.method().to_string();
                            let path = req.uri().path().to_string();
                            let mut headers = BTreeMap::new();
                            for (k, v) in req.headers() {
                                headers.insert(
                                    k.as_str().to_ascii_lowercase(),
                                    v.to_str().unwrap_or("<non-utf8>").to_string(),
                                );
                            }
                            let raw = req
                                .into_body()
                                .collect()
                                .await
                                .map(|c| c.to_bytes())
                                .unwrap_or_default();
                            st.requests
                                .lock()
                                .expect("apns req lock")
                                .push(RecordedReq {
                                    version,
                                    method,
                                    path,
                                    headers,
                                    body: String::from_utf8_lossy(&raw).into_owned(),
                                });
                            let canned = st
                                .queue
                                .lock()
                                .expect("apns queue lock")
                                .pop_front()
                                .unwrap_or_else(|| CannedResp {
                                    status: 200,
                                    headers: Vec::new(),
                                    body: String::new(),
                                    delay: Duration::ZERO,
                                    gate: None,
                                });
                            canned.wait().await;
                            let mut builder = hyper::Response::builder().status(canned.status);
                            for (k, v) in canned.headers {
                                builder = builder.header(k, v);
                            }
                            Ok::<_, Infallible>(
                                builder
                                    .body(Full::new(Bytes::from(canned.body)))
                                    .expect("build apns resp"),
                            )
                        }
                    });
                    let _ = http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
            handle,
        }
    }

    fn enqueue(&self, resp: CannedResp) {
        self.state
            .queue
            .lock()
            .expect("apns queue lock")
            .push_back(resp);
    }

    fn take_requests(&self) -> Vec<RecordedReq> {
        std::mem::take(&mut *self.state.requests.lock().expect("apns req lock"))
    }
}

#[derive(Default)]
struct FcmServerState {
    token_requests: Mutex<Vec<RecordedReq>>,
    send_requests: Mutex<Vec<RecordedReq>>,
    token_queue: Mutex<VecDeque<CannedResp>>,
    send_queue: Mutex<VecDeque<CannedResp>>,
}

struct MockFcm {
    base_url: String,
    state: Arc<FcmServerState>,
    handle: JoinHandle<()>,
}

impl Drop for MockFcm {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn headers_to_map(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in headers {
        out.insert(
            k.as_str().to_ascii_lowercase(),
            v.to_str().unwrap_or("<non-utf8>").to_string(),
        );
    }
    out
}

async fn render_canned(canned: CannedResp) -> axum::response::Response {
    canned.wait().await;
    let mut hdrs = HeaderMap::new();
    for (k, v) in canned.headers {
        hdrs.insert(
            axum::http::HeaderName::from_bytes(k.as_bytes()).expect("hdr name"),
            axum::http::HeaderValue::from_str(&v).expect("hdr val"),
        );
    }
    (
        StatusCode::from_u16(canned.status).expect("status"),
        hdrs,
        canned.body,
    )
        .into_response()
}

impl MockFcm {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fcm");
        let addr = listener.local_addr().expect("fcm addr");
        let state = Arc::new(FcmServerState::default());
        let app = Router::new()
            .route(
                "/token",
                post(
                    |State(st): State<Arc<FcmServerState>>,
                     version: Version,
                     headers: HeaderMap,
                     body: String| async move {
                        let idx = {
                            let mut reqs = st.token_requests.lock().expect("tok lock");
                            reqs.push(RecordedReq {
                                version,
                                method: "POST".to_string(),
                                path: "/token".to_string(),
                                headers: headers_to_map(&headers),
                                body,
                            });
                            reqs.len()
                        };
                        let canned = st
                            .token_queue
                            .lock()
                            .expect("tok q lock")
                            .pop_front()
                            .unwrap_or_else(|| {
                                CannedResp::json(
                                    200,
                                    json!({
                                        "access_token": format!("oauth_tok_secret_{idx}"),
                                        "expires_in": 3600,
                                        "token_type": "Bearer"
                                    }),
                                )
                            });
                        render_canned(canned).await
                    },
                ),
            )
            .route(
                "/v1/projects/{project}/messages:send",
                post(
                    |State(st): State<Arc<FcmServerState>>,
                     version: Version,
                     uri: axum::http::Uri,
                     headers: HeaderMap,
                     body: String| async move {
                        st.send_requests
                            .lock()
                            .expect("send lock")
                            .push(RecordedReq {
                                version,
                                method: "POST".to_string(),
                                path: uri.path().to_string(),
                                headers: headers_to_map(&headers),
                                body,
                            });
                        let canned = st
                            .send_queue
                            .lock()
                            .expect("send q lock")
                            .pop_front()
                            .unwrap_or_else(|| {
                                CannedResp::json(
                                    200,
                                    json!({ "name": "projects/imp-test-proj/messages/1" }),
                                )
                            });
                        render_canned(canned).await
                    },
                ),
            )
            .with_state(Arc::clone(&state));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
            handle,
        }
    }

    fn enqueue_send(&self, resp: CannedResp) {
        self.state
            .send_queue
            .lock()
            .expect("send q lock")
            .push_back(resp);
    }

    fn enqueue_token(&self, resp: CannedResp) {
        self.state
            .token_queue
            .lock()
            .expect("tok q lock")
            .push_back(resp);
    }

    fn take_sends(&self) -> Vec<RecordedReq> {
        std::mem::take(&mut *self.state.send_requests.lock().expect("send lock"))
    }

    fn token_requests(&self) -> Vec<RecordedReq> {
        self.state.token_requests.lock().expect("tok lock").clone()
    }
}

fn sample_enc() -> String {
    let mut bytes = [0x42u8; 65];
    bytes[0] = 0x04;
    B64URL.encode(bytes)
}

fn sample_ct(tag: &str) -> String {
    let mut raw = format!("ciphertext-sentinel-{tag}-").into_bytes();
    raw.extend_from_slice(&[0xab; 24]);
    B64URL.encode(raw)
}

fn expected_collapse_key(route_id: &str, collapse_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(route_id.as_bytes());
    hasher.update([0u8]);
    hasher.update(collapse_key.as_bytes());
    hex::encode(&hasher.finalize()[..16])
}

fn fcm_sa_json(token_uri: &str) -> String {
    json!({
        "type": "service_account",
        "project_id": "imp-test-proj",
        "private_key_id": "fcm-kid-1",
        "private_key": test_keys().fcm_pem,
        "client_email": "relay-bot@imp-test-proj.iam.gserviceaccount.com",
        "client_id": "1234567890",
        "token_uri": token_uri
    })
    .to_string()
}

fn build_config(
    apns_prod: &str,
    apns_sandbox: &str,
    fcm_base: &str,
    keyring: KeyRing,
) -> RelayConfig {
    let apns = ApnsConfig::from_pem(
        "APNSKEY123",
        "TEAMID4567",
        &test_keys().apns_pem,
        apns_prod,
        apns_sandbox,
        true,
    )
    .expect("apns config");
    let fcm = FcmConfig::from_service_account_json(
        &fcm_sa_json(&format!("{fcm_base}/token")),
        fcm_base,
        true,
    )
    .expect("fcm config");
    RelayConfig {
        bind: "127.0.0.1:0".parse().expect("bind"),
        metrics_bind: None,
        keyring,
        token_ttl_secs: MAX_TOKEN_TTL_SECS,
        allowed_app_ids: BTreeSet::from([APP_ID.to_string()]),
        trusted_proxies: Vec::new(),
        attestation_mode: AttestationMode::Optional,
        apns: Some(apns),
        fcm: Some(fcm),
        limits: LimitsConfig::default(),
        upstream_timeout: Duration::from_secs(2),
        log_interval: Duration::from_secs(60),
    }
}

struct Harness {
    apns_prod: MockApnsH2,
    apns_sandbox: MockApnsH2,
    fcm: MockFcm,
    clock: Arc<FakeClock>,
    logs: Arc<RecordingLogSink>,
    state: Arc<RelayState>,
    app: Router,
}

impl Harness {
    async fn start_with(
        mutate: impl FnOnce(&mut RelayConfig),
        verifier: Option<Arc<dyn AttestationVerifier>>,
    ) -> Self {
        let apns_prod = MockApnsH2::start().await;
        let apns_sandbox = MockApnsH2::start().await;
        let fcm = MockFcm::start().await;
        let keyring = KeyRing::new("k1", [("k1".to_string(), [0x11u8; 32])]).expect("keyring");
        let mut cfg = build_config(
            &apns_prod.base_url,
            &apns_sandbox.base_url,
            &fcm.base_url,
            keyring,
        );
        mutate(&mut cfg);
        let clock = FakeClock::new(BASE_NOW_SECS);
        let logs = Arc::new(RecordingLogSink::default());
        let state = Arc::new(
            RelayState::with_deps(
                cfg,
                Arc::clone(&clock) as Arc<dyn Clock>,
                verifier,
                Some(Arc::clone(&logs) as Arc<dyn LogSink>),
            )
            .expect("relay state"),
        );
        let app = state.router();
        Self {
            apns_prod,
            apns_sandbox,
            fcm,
            clock,
            logs,
            state,
            app,
        }
    }

    async fn start() -> Self {
        Self::start_with(|_| {}, None).await
    }

    async fn post_json(&self, path: &str, body: Value) -> (StatusCode, HeaderMap, Value) {
        self.post_json_from(path, body, "198.51.100.10", &[]).await
    }

    async fn post_json_from(
        &self,
        path: &str,
        body: Value,
        peer: &str,
        extra_headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, Value) {
        let raw = body.to_string();
        let (status, hdrs, text) = self
            .post_raw_from(
                path,
                Body::from(raw),
                Some("application/json"),
                peer,
                extra_headers,
            )
            .await;
        let parsed = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "_raw": text }));
        (status, hdrs, parsed)
    }

    async fn post_raw_from(
        &self,
        path: &str,
        body: Body,
        content_type: Option<&str>,
        peer: &str,
        extra_headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let mut builder = Request::builder().method(Method::POST).uri(path);
        if let Some(ct) = content_type {
            builder = builder.header(header::CONTENT_TYPE, ct);
        }
        for (k, v) in extra_headers {
            builder = builder.header(*k, *v);
        }
        let mut req = builder.body(body).expect("build req");
        let ip: IpAddr = peer.parse().expect("peer ip");
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 40000)));
        let resp = self.app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let hdrs = resp.headers().clone();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("read resp")
            .to_bytes();
        (status, hdrs, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn register(&self, platform: &str, env: &str, token: &str) -> Value {
        let (status, hdrs, body) = self
            .post_json(
                "/v1/register",
                json!({
                    "v": 1,
                    "platform": platform,
                    "app_id": APP_ID,
                    "env": env,
                    "push_token": token
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "register failed: {body}");
        assert_eq!(hdrs.get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(hdrs.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        body
    }
}

fn verify_apns_jwt(auth_header: &str, expected_iat: i64) -> String {
    let jwt = auth_header
        .strip_prefix("bearer ")
        .expect("lowercase bearer prefix");
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);
    let hdr: Value = serde_json::from_slice(&B64URL.decode(parts[0]).unwrap()).unwrap();
    let claims: Value = serde_json::from_slice(&B64URL.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(hdr, json!({ "alg": "ES256", "kid": "APNSKEY123" }));
    assert_eq!(claims, json!({ "iss": "TEAMID4567", "iat": expected_iat }));
    let sig_bytes = B64URL.decode(parts[2]).unwrap();
    assert_eq!(
        sig_bytes.len(),
        64,
        "ES256 JWS signature must be 64-byte P1363 r||s"
    );
    let sig = EcdsaSig::from_slice(&sig_bytes).expect("parse ecdsa sig");
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    test_keys()
        .apns_vk
        .verify(signing_input.as_bytes(), &sig)
        .expect("verify apns es256 jwt");
    jwt.to_string()
}

fn verify_fcm_oauth_form(form_body: &str, expected_aud: &str, expected_iat: i64) {
    let mut grant = None;
    let mut assertion = None;
    for pair in form_body.split('&') {
        let (k, v) = pair.split_once('=').expect("kv pair");
        match k {
            "grant_type" => grant = Some(v.replace("%3A", ":")),
            "assertion" => assertion = Some(v.to_string()),
            other => panic!("unexpected form field: {other}"),
        }
    }
    assert_eq!(
        grant.as_deref(),
        Some("urn:ietf:params:oauth:grant-type:jwt-bearer")
    );
    let jwt = assertion.expect("assertion present");
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);
    let hdr: Value = serde_json::from_slice(&B64URL.decode(parts[0]).unwrap()).unwrap();
    let claims: Value = serde_json::from_slice(&B64URL.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(
        hdr,
        json!({ "alg": "RS256", "typ": "JWT", "kid": "fcm-kid-1" })
    );
    assert_eq!(
        claims,
        json!({
            "iss": "relay-bot@imp-test-proj.iam.gserviceaccount.com",
            "scope": "https://www.googleapis.com/auth/firebase.messaging",
            "aud": expected_aud,
            "iat": expected_iat,
            "exp": expected_iat + 3600
        })
    );
    let sig_bytes = B64URL.decode(parts[2]).unwrap();
    let sig = RsaSig::try_from(sig_bytes.as_slice()).expect("parse rsa sig");
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    test_keys()
        .fcm_vk
        .verify(signing_input.as_bytes(), &sig)
        .expect("verify fcm rs256 jwt");
}

#[tokio::test]
async fn push_relay_healthz_and_unlinkable_registration() {
    let h = Harness::start().await;
    let req = Request::builder()
        .method(Method::GET)
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body,
        json!({ "ok": true, "apns_configured": true, "fcm_configured": true })
    );

    // Public router must not expose /metrics.
    let mreq = Request::builder()
        .method(Method::GET)
        .uri("/metrics")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        h.app.clone().oneshot(mreq).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // Registering the same raw token twice yields distinct nonces, relay_tokens,
    // route_ids, and revoke_secrets, with 30-day expires_at in epoch ms.
    let r1 = h.register("ios", "prod", IOS_TOKEN).await;
    let r2 = h.register("ios", "prod", IOS_TOKEN).await;
    let t1 = r1["relay_token"].as_str().unwrap();
    let t2 = r2["relay_token"].as_str().unwrap();
    assert_ne!(t1, t2);
    assert_ne!(r1["route_id"], r2["route_id"]);
    assert_ne!(r1["revoke_secret"], r2["revoke_secret"]);
    assert!(!t1.contains(IOS_TOKEN));
    let (kid1, b1) = t1.split_once('.').unwrap();
    let (kid2, b2) = t2.split_once('.').unwrap();
    assert_eq!(kid1, "k1");
    assert_eq!(kid2, "k1");
    let raw1 = B64URL.decode(b1).unwrap();
    let raw2 = B64URL.decode(b2).unwrap();
    assert_ne!(
        &raw1[..24],
        &raw2[..24],
        "24-byte XChaCha20 nonces must differ"
    );
    assert_eq!(
        r1["expires_at"].as_i64(),
        Some((BASE_NOW_SECS + MAX_TOKEN_TTL_SECS) * 1000)
    );

    let a1 = h.register("android", "prod", ANDROID_TOKEN).await;
    let a2 = h.register("android", "prod", ANDROID_TOKEN).await;
    assert_ne!(a1["relay_token"], a2["relay_token"]);
    assert_ne!(a1["route_id"], a2["route_id"]);
    assert_ne!(a1["revoke_secret"], a2["revoke_secret"]);
}

#[tokio::test]
async fn push_relay_apns_h2_all_modes_and_jwt_rotation() {
    let h = Harness::start().await;
    let prod_reg = h.register("ios", "prod", IOS_TOKEN_UPPER).await;
    let sbx_reg = h.register("ios", "sandbox", IOS_TOKEN).await;
    let prod_tok = prod_reg["relay_token"].as_str().unwrap();
    let prod_rid = prod_reg["route_id"].as_str().unwrap();
    let sbx_tok = sbx_reg["relay_token"].as_str().unwrap();
    let sbx_rid = sbx_reg["route_id"].as_str().unwrap();
    let enc = sample_enc();
    let ct = sample_ct("ios-e2ee");

    // 1. e2ee alert (prod)
    let (st, _, body) = h
        .post_json(
            "/v1/send",
            json!({
                "v": 1,
                "relay_token": prod_tok,
                "msg_id": MSG_UUID,
                "mode": "e2ee",
                "priority": "high",
                "ttl_secs": 3600,
                "collapse_key": "0123456789abcdef",
                "enc": enc,
                "ct": ct
            }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body, json!({ "ok": true }));

    // 2. wake alert (sandbox, normal priority, non-UUID msg_id omits apns-id, ttl 0 -> exp 0)
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({
                "v": 1,
                "relay_token": sbx_tok,
                "msg_id": "wake-msg-42",
                "mode": "wake",
                "priority": "normal",
                "ttl_secs": 0
            }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // 3. silent background push (even if caller passes priority high, APNs gets 5)
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({
                "v": 1,
                "relay_token": prod_tok,
                "msg_id": MSG_UUID,
                "mode": "silent",
                "priority": "high",
                "ttl_secs": 900
            }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // 4. liveactivity update and end
    let content_state = json!({
        "phase": "running",
        "runningAgents": 2,
        "needsYouCount": 0,
        "activeTasks": 3,
        "headline": "2 agents running across 3 tasks",
        "deepLink": "impromptu://open?instance=workspace&view=tasks",
        "updatedAtEpochSeconds": BASE_NOW_SECS
    });
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({
                "v": 1,
                "relay_token": prod_tok,
                "msg_id": MSG_UUID,
                "mode": "liveactivity",
                "live_activity": {
                    "event": "update",
                    "timestamp": BASE_NOW_SECS,
                    "content_state": content_state,
                    "stale_date": BASE_NOW_SECS + 900,
                    "relevance_score": 77.0
                }
            }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({
                "v": 1,
                "relay_token": prod_tok,
                "msg_id": MSG_UUID,
                "mode": "liveactivity",
                "priority": "normal",
                "live_activity": {
                    "event": "end",
                    "content_state": { "phase": "completed" },
                    "dismissal_date": BASE_NOW_SECS + 300
                }
            }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    let prod_reqs = h.apns_prod.take_requests();
    let sbx_reqs = h.apns_sandbox.take_requests();
    assert_eq!(prod_reqs.len(), 4);
    assert_eq!(sbx_reqs.len(), 1);

    let expected_path = format!("/3/device/{IOS_TOKEN}");
    let r_e2ee = &prod_reqs[0];
    assert_eq!(r_e2ee.version, Version::HTTP_2);
    assert_eq!(r_e2ee.method, "POST");
    assert_eq!(r_e2ee.path, expected_path);
    assert_eq!(r_e2ee.headers.get("apns-topic").unwrap(), APP_ID);
    assert_eq!(r_e2ee.headers.get("apns-push-type").unwrap(), "alert");
    assert_eq!(r_e2ee.headers.get("apns-priority").unwrap(), "10");
    assert_eq!(
        r_e2ee.headers.get("apns-expiration").unwrap(),
        &(BASE_NOW_SECS + 3600).to_string()
    );
    assert_eq!(
        r_e2ee.headers.get("apns-collapse-id").unwrap(),
        &expected_collapse_key(prod_rid, "0123456789abcdef")
    );
    assert_eq!(r_e2ee.headers.get("apns-id").unwrap(), MSG_UUID);
    let jwt1 = verify_apns_jwt(r_e2ee.headers.get("authorization").unwrap(), BASE_NOW_SECS);
    assert_eq!(
        serde_json::from_str::<Value>(&r_e2ee.body).unwrap(),
        json!({
            "aps": {
                "alert": { "title": "Impromptu", "body": "New activity" },
                "mutable-content": 1,
                "sound": "default",
                "thread-id": prod_rid
            },
            "imp": {
                "v": 1,
                "mode": "e2ee",
                "rid": prod_rid,
                "mid": MSG_UUID,
                "enc": enc,
                "ct": ct
            }
        })
    );

    let r_wake = &sbx_reqs[0];
    assert_eq!(r_wake.version, Version::HTTP_2);
    assert_eq!(r_wake.headers.get("apns-push-type").unwrap(), "alert");
    assert_eq!(r_wake.headers.get("apns-priority").unwrap(), "5");
    assert_eq!(r_wake.headers.get("apns-expiration").unwrap(), "0");
    assert!(!r_wake.headers.contains_key("apns-id"));
    assert_eq!(
        serde_json::from_str::<Value>(&r_wake.body).unwrap(),
        json!({
            "aps": {
                "alert": { "title": "Impromptu", "body": "New activity" },
                "mutable-content": 1,
                "sound": "default",
                "thread-id": sbx_rid
            },
            "imp": { "v": 1, "mode": "wake", "rid": sbx_rid, "mid": "wake-msg-42" }
        })
    );

    let r_silent = &prod_reqs[1];
    assert_eq!(
        r_silent.headers.get("apns-push-type").unwrap(),
        "background"
    );
    assert_eq!(r_silent.headers.get("apns-priority").unwrap(), "5");
    assert_eq!(
        serde_json::from_str::<Value>(&r_silent.body).unwrap(),
        json!({
            "aps": { "content-available": 1 },
            "imp": { "v": 1, "mode": "silent", "rid": prod_rid, "mid": MSG_UUID }
        })
    );

    let r_la_upd = &prod_reqs[2];
    assert_eq!(
        r_la_upd.headers.get("apns-push-type").unwrap(),
        "liveactivity"
    );
    assert_eq!(
        r_la_upd.headers.get("apns-topic").unwrap(),
        &format!("{APP_ID}.push-type.liveactivity")
    );
    assert_eq!(r_la_upd.headers.get("apns-priority").unwrap(), "10");
    assert_eq!(
        serde_json::from_str::<Value>(&r_la_upd.body).unwrap(),
        json!({
            "aps": {
                "timestamp": BASE_NOW_SECS,
                "event": "update",
                "content-state": content_state,
                "stale-date": BASE_NOW_SECS + 900,
                "relevance-score": 77.0
            }
        })
    );

    let r_la_end = &prod_reqs[3];
    assert_eq!(r_la_end.headers.get("apns-priority").unwrap(), "5");
    assert_eq!(
        serde_json::from_str::<Value>(&r_la_end.body).unwrap(),
        json!({
            "aps": {
                "timestamp": BASE_NOW_SECS,
                "event": "end",
                "content-state": { "phase": "completed" },
                "dismissal-date": BASE_NOW_SECS + 300
            }
        })
    );

    // JWT stays cached before 45m, rotates at 45m, and refreshes once on ExpiredProviderToken.
    h.clock.advance_secs(2699);
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": prod_tok, "msg_id": "m-cached", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let cached_req = &h.apns_prod.take_requests()[0];
    assert_eq!(
        cached_req
            .headers
            .get("authorization")
            .unwrap()
            .strip_prefix("bearer ")
            .unwrap(),
        jwt1
    );

    h.clock.advance_secs(1);
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": prod_tok, "msg_id": "m-rot", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let rot_req = &h.apns_prod.take_requests()[0];
    let jwt2 = verify_apns_jwt(
        rot_req.headers.get("authorization").unwrap(),
        h.clock.now_secs(),
    );
    assert_ne!(jwt1, jwt2);

    h.clock.advance_secs(10);
    h.apns_prod.enqueue(CannedResp::json(
        403,
        json!({ "reason": "ExpiredProviderToken" }),
    ));
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": prod_tok, "msg_id": "m-exp-jwt", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    let retry_reqs = h.apns_prod.take_requests();
    assert_eq!(retry_reqs.len(), 2);
    let jwt3 = verify_apns_jwt(
        retry_reqs[1].headers.get("authorization").unwrap(),
        h.clock.now_secs(),
    );
    assert_ne!(jwt2, jwt3);
}

#[tokio::test]
async fn push_relay_fcm_data_only_modes_and_oauth_caching() {
    let h = Harness::start().await;
    let reg = h.register("android", "prod", ANDROID_TOKEN).await;
    let tok = reg["relay_token"].as_str().unwrap();
    let rid = reg["route_id"].as_str().unwrap();
    let enc = sample_enc();
    let ct = sample_ct("fcm-e2ee");

    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({
                "v": 1,
                "relay_token": tok,
                "msg_id": MSG_UUID,
                "mode": "e2ee",
                "priority": "high",
                "ttl_secs": 1200,
                "collapse_key": "bucket-1",
                "enc": enc,
                "ct": ct
            }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-wake", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({
                "v": 1,
                "relay_token": tok,
                "msg_id": "m-silent",
                "mode": "silent",
                "priority": "high"
            }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // liveactivity is iOS-only.
    let (st, _, body) = h
        .post_json(
            "/v1/send",
            json!({
                "v": 1,
                "relay_token": tok,
                "msg_id": "m-la",
                "mode": "liveactivity",
                "live_activity": { "event": "update", "content_state": { "phase": "running" } }
            }),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "unsupported_platform");

    let sends = h.fcm.take_sends();
    assert_eq!(sends.len(), 3);
    assert_eq!(
        h.fcm.token_requests().len(),
        1,
        "OAuth2 token must be cached"
    );
    verify_fcm_oauth_form(
        &h.fcm.token_requests()[0].body,
        &format!("{}/token", h.fcm.base_url),
        BASE_NOW_SECS,
    );

    for req in &sends {
        assert_eq!(req.path, "/v1/projects/imp-test-proj/messages:send");
        assert_eq!(
            req.headers.get("authorization").unwrap(),
            "Bearer oauth_tok_secret_1"
        );
        let v: Value = serde_json::from_str(&req.body).unwrap();
        assert!(
            v["message"].get("notification").is_none(),
            "no notification block"
        );
        assert!(
            v["message"]["android"].get("notification").is_none(),
            "no android notification"
        );
    }
    assert_eq!(
        serde_json::from_str::<Value>(&sends[0].body).unwrap(),
        json!({
            "message": {
                "token": ANDROID_TOKEN,
                "data": {
                    "v": "1",
                    "mode": "e2ee",
                    "rid": rid,
                    "mid": MSG_UUID,
                    "enc": enc,
                    "ct": ct
                },
                "android": {
                    "priority": "HIGH",
                    "ttl": "1200s",
                    "collapse_key": expected_collapse_key(rid, "bucket-1")
                }
            }
        })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&sends[1].body).unwrap(),
        json!({
            "message": {
                "token": ANDROID_TOKEN,
                "data": { "v": "1", "mode": "wake", "rid": rid, "mid": "m-wake" },
                "android": { "priority": "HIGH", "ttl": "3600s" }
            }
        })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&sends[2].body).unwrap(),
        json!({
            "message": {
                "token": ANDROID_TOKEN,
                "data": { "v": "1", "mode": "silent", "rid": rid, "mid": "m-silent" },
                "android": { "priority": "NORMAL", "ttl": "3600s" }
            }
        })
    );

    // 401 from FCM triggers single OAuth2 token refresh and retry.
    h.fcm.enqueue_send(CannedResp::json(
        401,
        json!({ "error": { "status": "UNAUTHENTICATED" } }),
    ));
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-retry", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(h.fcm.token_requests().len(), 2);
    let retried = h.fcm.take_sends();
    assert_eq!(retried.len(), 2);
    assert_eq!(
        retried[1].headers.get("authorization").unwrap(),
        "Bearer oauth_tok_secret_2"
    );

    // Token expiry (within 60s safety skew) triggers refresh automatically.
    h.clock.advance_secs(3540);
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "m-skew", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(h.fcm.token_requests().len(), 3);
}

#[tokio::test]
async fn push_relay_kid_rotation_tamper_and_expiry() {
    let k1 = [0x11u8; 32];
    let k2 = [0x22u8; 32];
    let h1 = Harness::start_with(
        |cfg| {
            cfg.keyring = KeyRing::new("k1", [("k1".to_string(), k1)]).unwrap();
        },
        None,
    )
    .await;
    let reg_k1 = h1.register("ios", "prod", IOS_TOKEN).await;
    let tok_k1 = reg_k1["relay_token"].as_str().unwrap().to_string();

    // Rotate active key to k2 while retaining k1 (and k1_dup with identical bytes to verify AAD).
    let h2 = Harness::start_with(
        |cfg| {
            cfg.keyring = KeyRing::new(
                "k2",
                [
                    ("k1".to_string(), k1),
                    ("k1dup".to_string(), k1),
                    ("k2".to_string(), k2),
                ],
            )
            .unwrap();
        },
        None,
    )
    .await;
    let reg_k2 = h2.register("ios", "prod", IOS_TOKEN).await;
    let tok_k2 = reg_k2["relay_token"].as_str().unwrap().to_string();
    assert!(tok_k2.starts_with("k2."));

    // Prior-kid token still unseals and delivers.
    let (st, _, _) = h2
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok_k1, "msg_id": "m1", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // Swapping kid prefix fails closed even when key bytes match (kid is bound in AAD).
    let (_, sealed_b64) = tok_k1.split_once('.').unwrap();
    for bad_kid in ["k1dup", "unknown", "k2"] {
        let (st, _, _) = h2
            .post_json(
                "/v1/send",
                json!({
                    "v": 1,
                    "relay_token": format!("{bad_kid}.{sealed_b64}"),
                    "msg_id": "m-kid",
                    "mode": "wake"
                }),
            )
            .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "kid={bad_kid}");
    }

    // Flipping 1 bit in nonce, ciphertext, or tag fails closed with 401.
    let raw = B64URL.decode(sealed_b64).unwrap();
    for idx in [0usize, 24, raw.len() / 2, raw.len() - 1] {
        let mut flipped = raw.clone();
        flipped[idx] ^= 0x01;
        let bad_tok = format!("k1.{}", B64URL.encode(flipped));
        let (st, _, _) = h2
            .post_json(
                "/v1/send",
                json!({ "v": 1, "relay_token": bad_tok, "msg_id": "m-flip", "mode": "wake" }),
            )
            .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "bit flip at {idx}");
    }

    // Forged token with >30d lifetime fails closed with 401 even under a valid key.
    let cipher = XChaCha20Poly1305::new(Key::from_slice(&k2));
    let nonce = [0x55u8; 24];
    let claims = json!({
        "v": 1,
        "platform": "ios",
        "app_id": APP_ID,
        "env": "prod",
        "push_token": IOS_TOKEN,
        "route_id": "abcdefghijklmnopqrstuv",
        "revoke_hash": B64URL.encode(Sha256::digest(b"secret")),
        "iat": BASE_NOW_SECS,
        "exp": BASE_NOW_SECS + MAX_TOKEN_TTL_SECS + 1
    })
    .to_string();
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: claims.as_bytes(),
                aad: b"imp-relay-token-v1\0k2",
            },
        )
        .unwrap();
    let mut packed = nonce.to_vec();
    packed.extend_from_slice(&ct);
    let overlong_tok = format!("k2.{}", B64URL.encode(packed));
    let (st, _, _) = h2
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": overlong_tok, "msg_id": "m-long", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Valid at exp - 1s, rejected at exact exp (30d).
    h2.clock.advance_secs(MAX_TOKEN_TTL_SECS - 1);
    let (st, _, _) = h2
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok_k2, "msg_id": "m-edge", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    h2.clock.advance_secs(1);
    let (st, _, _) = h2
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok_k2, "msg_id": "m-exp", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Retire k1: k1 token now returns 401 while k2 succeeds.
    let h3 = Harness::start_with(
        |cfg| {
            cfg.keyring = KeyRing::new("k2", [("k2".to_string(), k2)]).unwrap();
        },
        None,
    )
    .await;
    let (st, _, _) = h3
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok_k1, "msg_id": "m-ret", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = h3
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok_k2, "msg_id": "m-ok", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    // Removing app_id from allowlist invalidates previously sealed tokens on /v1/send.
    let h4 = Harness::start_with(
        |cfg| {
            cfg.keyring = KeyRing::new("k2", [("k2".to_string(), k2)]).unwrap();
            cfg.allowed_app_ids = BTreeSet::from(["org.example.other".to_string()]);
        },
        None,
    )
    .await;
    let (st, _, _) = h4
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok_k2, "msg_id": "m-app", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn push_relay_revoke_and_bounded_tombstone_ttl_lru() {
    let h = Harness::start_with(
        |cfg| {
            cfg.limits.max_tombstones = 2;
            cfg.token_ttl_secs = 600;
        },
        None,
    )
    .await;

    let r1 = h.register("ios", "prod", IOS_TOKEN).await;
    let r2 = h.register("ios", "prod", IOS_TOKEN).await;
    let r3 = h.register("ios", "prod", IOS_TOKEN).await;

    // Wrong revoke_secret fails closed (401) and does not revoke the route.
    let (st, _, _) = h
        .post_json(
            "/v1/revoke",
            json!({
                "relay_token": r1["relay_token"],
                "revoke_secret": r2["revoke_secret"]
            }),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": r1["relay_token"], "msg_id": "m1", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(h.apns_prod.take_requests().len(), 1);

    // Revoke r1 and r2.
    for r in [&r1, &r2] {
        let (st, _, body) = h
            .post_json(
                "/v1/revoke",
                json!({
                    "relay_token": r["relay_token"],
                    "revoke_secret": r["revoke_secret"]
                }),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body, json!({ "ok": true }));
    }

    // Touch r1 via /v1/send -> 410 without hitting APNs, making r2 the LRU entry.
    let (st, _, body) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": r1["relay_token"], "msg_id": "m2", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::GONE);
    assert_eq!(body, json!({ "error": "unregistered" }));
    assert!(h.apns_prod.take_requests().is_empty());

    // Revoking r3 at cap=2 deterministically evicts LRU r2, keeping r1 and r3.
    let (st, _, _) = h
        .post_json(
            "/v1/revoke",
            json!({
                "relay_token": r3["relay_token"],
                "revoke_secret": r3["revoke_secret"]
            }),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let snap = h.state.metrics_snapshot();
    assert_eq!(snap.active_tombstones, 2);
    assert_eq!(snap.tombstone_lru_evictions, 1);

    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": r1["relay_token"], "msg_id": "m3", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::GONE
    );
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": r3["relay_token"], "msg_id": "m4", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::GONE
    );
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": r2["relay_token"], "msg_id": "m5", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );

    // Advance past TTL: expired tombstones purge without incrementing LRU evictions.
    h.clock.advance_secs(600);
    let r4 = h.register("ios", "prod", IOS_TOKEN).await;
    let (st, _, _) = h
        .post_json(
            "/v1/revoke",
            json!({
                "relay_token": r4["relay_token"],
                "revoke_secret": r4["revoke_secret"]
            }),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let snap2 = h.state.metrics_snapshot();
    assert_eq!(snap2.active_tombstones, 1);
    assert_eq!(snap2.tombstone_lru_evictions, 1);
}

#[tokio::test]
async fn push_relay_upstream_status_mapping_and_unconfigured_503() {
    let h = Harness::start_with(
        |cfg| {
            cfg.upstream_timeout = Duration::from_millis(200);
        },
        None,
    )
    .await;

    // APNs 410, BadDeviceToken, Unregistered, DeviceTokenNotForTopic -> 410 + tombstone.
    for canned in [
        CannedResp::json(410, json!({})),
        CannedResp::json(400, json!({ "reason": "BadDeviceToken" })),
        CannedResp::json(400, json!({ "reason": "Unregistered" })),
        CannedResp::json(400, json!({ "reason": "DeviceTokenNotForTopic" })),
    ] {
        let reg = h.register("ios", "prod", IOS_TOKEN).await;
        h.apns_prod.enqueue(canned);
        let (st, _, body) = h
            .post_json(
                "/v1/send",
                json!({ "v": 1, "relay_token": reg["relay_token"], "msg_id": "m", "mode": "wake" }),
            )
            .await;
        assert_eq!(st, StatusCode::GONE);
        assert_eq!(body, json!({ "error": "unregistered" }));
        assert_eq!(h.apns_prod.take_requests().len(), 1);
        // Second send is short-circuited by tombstone.
        let (st2, _, _) = h
            .post_json(
                "/v1/send",
                json!({ "v": 1, "relay_token": reg["relay_token"], "msg_id": "m2", "mode": "wake" }),
            )
            .await;
        assert_eq!(st2, StatusCode::GONE);
        assert!(h.apns_prod.take_requests().is_empty());
    }

    // FCM UNREGISTERED -> 410; generic 404 NOT_FOUND (e.g. bad project) -> 502.
    let f_reg = h.register("android", "prod", ANDROID_TOKEN).await;
    h.fcm.enqueue_send(CannedResp::json(
        404,
        json!({
            "error": {
                "code": 404,
                "status": "NOT_FOUND",
                "details": [{ "errorCode": "UNREGISTERED" }]
            }
        }),
    ));
    let (st, _, body) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": f_reg["relay_token"], "msg_id": "mf1", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::GONE);
    assert_eq!(body, json!({ "error": "unregistered" }));

    let f_reg2 = h.register("android", "prod", ANDROID_TOKEN).await;
    h.fcm.enqueue_send(CannedResp::json(
        404,
        json!({ "error": { "code": 404, "status": "NOT_FOUND" } }),
    ));
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": f_reg2["relay_token"], "msg_id": "mf2", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );

    // APNs 429, 500, 503, 413, and timeout.
    let ios = h.register("ios", "prod", IOS_TOKEN).await;
    h.apns_prod
        .enqueue(CannedResp::json(429, json!({})).with_header("retry-after", "17"));
    let (st, hdrs, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": ios["relay_token"], "msg_id": "m429", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hdrs.get(header::RETRY_AFTER).unwrap(), "17");

    h.apns_prod.enqueue(CannedResp::json(
        500,
        json!({ "reason": "InternalServerError" }),
    ));
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": ios["relay_token"], "msg_id": "m500", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );

    h.apns_prod
        .enqueue(CannedResp::json(503, json!({})).with_header("retry-after", "9"));
    let (st, hdrs, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": ios["relay_token"], "msg_id": "m503", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(hdrs.get(header::RETRY_AFTER).unwrap(), "9");

    h.apns_prod.enqueue(CannedResp::json(
        413,
        json!({ "reason": "PayloadTooLarge" }),
    ));
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": ios["relay_token"], "msg_id": "m413", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );

    h.apns_prod
        .enqueue(CannedResp::json(200, json!({})).with_delay(Duration::from_millis(500)));
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": ios["relay_token"], "msg_id": "mto", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    // FCM OAuth2 503 -> 503, and unconfigured FCM -> 503.
    let h_oauth = Harness::start().await;
    h_oauth.fcm.enqueue_token(CannedResp::json(503, json!({})));
    let f3 = h_oauth.register("android", "prod", ANDROID_TOKEN).await;
    assert_eq!(
        h_oauth
            .post_json(
                "/v1/send",
                json!({ "v": 1, "relay_token": f3["relay_token"], "msg_id": "mo", "mode": "wake" }),
            )
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    let h_ios_only = Harness::start_with(|cfg| cfg.fcm = None, None).await;
    let f4 = h_ios_only.register("android", "prod", ANDROID_TOKEN).await;
    assert_eq!(
        h_ios_only
            .post_json(
                "/v1/send",
                json!({ "v": 1, "relay_token": f4["relay_token"], "msg_id": "mu", "mode": "wake" }),
            )
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn push_relay_validation_and_413_body_limit() {
    let h = Harness::start().await;
    let reg = h.register("ios", "prod", IOS_TOKEN).await;
    let tok = reg["relay_token"].as_str().unwrap();

    // Exactly 4096 bytes passes; 4097 bytes returns 413 (both with and without Content-Length).
    let base = json!({
        "v": 1,
        "relay_token": tok,
        "msg_id": MSG_UUID,
        "mode": "wake"
    })
    .to_string();
    let mut exact = base.clone();
    exact.push_str(&" ".repeat(MAX_SEND_BODY_BYTES - base.len()));
    assert_eq!(exact.len(), 4096);
    let (st, _, _) = h
        .post_raw_from(
            "/v1/send",
            Body::from(exact),
            Some("application/json"),
            "198.51.100.10",
            &[("content-length", "4096")],
        )
        .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    let mut over = base;
    over.push_str(&" ".repeat(MAX_SEND_BODY_BYTES + 1 - over.len()));
    assert_eq!(over.len(), 4097);
    let (st, _, _) = h
        .post_raw_from(
            "/v1/send",
            Body::from(over),
            Some("application/json"),
            "198.51.100.10",
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    let (st, _, _) = h
        .post_raw_from(
            "/v1/send",
            Body::from("{}"),
            Some("text/plain"),
            "198.51.100.10",
            &[("content-length", "4097")],
        )
        .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    // Wrong or missing Content-Type -> 400.
    for ct in [None, Some("text/plain")] {
        let (st, _, _) = h
            .post_raw_from("/v1/send", Body::from("{}"), ct, "198.51.100.10", &[])
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    // Disallowed app_id -> 403; malformed push_token -> 400.
    let (st, _, _) = h
        .post_json(
            "/v1/register",
            json!({
                "v": 1,
                "platform": "ios",
                "app_id": "com.evil.app",
                "env": "prod",
                "push_token": IOS_TOKEN
            }),
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _) = h
        .post_json(
            "/v1/register",
            json!({
                "v": 1,
                "platform": "ios",
                "app_id": APP_ID,
                "env": "prod",
                "push_token": "../../etc/passwd"
            }),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Malformed /v1/send payloads -> 400.
    let bad_enc = B64URL.encode([0x02u8; 65]);
    let bad_payloads = [
        json!({ "v": 2, "relay_token": tok, "msg_id": "m", "mode": "wake" }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "wake", "sender_url": "https://x.example" }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "wake", "ct": sample_ct("x") }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "silent", "enc": sample_enc() }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "e2ee", "enc": bad_enc, "ct": sample_ct("x") }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "e2ee", "enc": sample_enc(), "ct": B64URL.encode([1u8; 15]) }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "wake", "ttl_secs": 2_419_201 }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "liveactivity", "live_activity": { "event": "update", "content_state": {} } }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "liveactivity", "live_activity": { "event": "update", "content_state": { "a": 1 }, "dismissal_date": 100 } }),
        json!({ "v": 1, "relay_token": tok, "msg_id": "m", "mode": "liveactivity", "live_activity": { "event": "update", "content_state": { "a": 1 }, "relevance_score": 101.0 } }),
    ];
    for (i, payload) in bad_payloads.into_iter().enumerate() {
        let (st, _, body) = h.post_json("/v1/send", payload).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "case {i}: {body}");
    }
}

#[tokio::test]
async fn push_relay_rate_limits_silent_cap_ip_prefix_and_trusted_proxies() {
    // Route limits: burst=3/min, daily=4/day, silent=2/hr, max_route_buckets=2.
    let h = Harness::start_with(
        |cfg| {
            cfg.limits.route_burst_per_min = 3;
            cfg.limits.route_daily_limit = 4;
            cfg.limits.route_silent_per_hour = 2;
            cfg.limits.max_route_buckets = 2;
            cfg.limits.ip_per_min = 1000;
        },
        None,
    )
    .await;
    let reg = h.register("ios", "prod", IOS_TOKEN).await;
    let tok = reg["relay_token"].as_str().unwrap();

    // Two silent pushes succeed; 3rd hits hourly silent cap (1800s refill) WITHOUT burning burst.
    for i in 0..2 {
        let (st, _, _) = h
            .post_json(
                "/v1/send",
                json!({ "v": 1, "relay_token": tok, "msg_id": format!("s{i}"), "mode": "silent" }),
            )
            .await;
        assert_eq!(st, StatusCode::ACCEPTED);
    }
    let (st, hdrs, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "s2", "mode": "silent" }),
        )
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hdrs.get(header::RETRY_AFTER).unwrap(), "1800");

    // 3rd non-silent push still fits in burst=3; 4th hits burst (20s refill).
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "w1", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    let (st, hdrs, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "w2", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hdrs.get(header::RETRY_AFTER).unwrap(), "20");

    // After 60s burst refills; 4th total succeeds, 5th hits daily cap (4/day = 21600s/token).
    h.clock.advance_secs(60);
    assert_eq!(
        h.post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "w3", "mode": "wake" }),
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    let (st, hdrs, _) = h
        .post_json(
            "/v1/send",
            json!({ "v": 1, "relay_token": tok, "msg_id": "w4", "mode": "wake" }),
        )
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hdrs.get(header::RETRY_AFTER).unwrap(), "21540");

    // Route bucket LRU cap = 2.
    let r2 = h.register("ios", "prod", IOS_TOKEN).await;
    let r3 = h.register("ios", "prod", IOS_TOKEN).await;
    for r in [&r2, &r3] {
        assert_eq!(
            h.post_json(
                "/v1/send",
                json!({ "v": 1, "relay_token": r["relay_token"], "msg_id": "x", "mode": "wake" }),
            )
            .await
            .0,
            StatusCode::ACCEPTED
        );
    }
    let snap = h.state.metrics_snapshot();
    assert_eq!(snap.active_route_buckets, 2);
    assert_eq!(snap.route_bucket_lru_evictions, 1);

    // IP limits: /32 IPv4, /64 IPv6, IPv4-mapped IPv6, trusted_proxies right-to-left XFF.
    let hip = Harness::start_with(
        |cfg| {
            cfg.limits.ip_per_min = 2;
            cfg.limits.max_ip_buckets = 3;
            cfg.trusted_proxies = vec!["10.0.0.0/8".parse::<IpNet>().unwrap()];
        },
        None,
    )
    .await;
    let reg_body = json!({
        "v": 1, "platform": "ios", "app_id": APP_ID, "env": "prod", "push_token": IOS_TOKEN
    });

    // Untrusted peer cannot spoof X-Forwarded-For to evade its /32 bucket.
    assert_eq!(
        hip.post_json_from(
            "/v1/register",
            reg_body.clone(),
            "203.0.113.1",
            &[("x-forwarded-for", "192.0.2.1")]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        hip.post_json_from(
            "/v1/register",
            reg_body.clone(),
            "::ffff:203.0.113.1",
            &[("x-forwarded-for", "192.0.2.2")]
        )
        .await
        .0,
        StatusCode::OK
    );
    let (st, hdrs, _) = hip
        .post_json_from(
            "/v1/register",
            reg_body.clone(),
            "203.0.113.1",
            &[("x-forwarded-for", "192.0.2.3")],
        )
        .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hdrs.get(header::RETRY_AFTER).unwrap(), "30");

    // Trusted proxy picks rightmost untrusted hop; IPv6 shares /64 prefix.
    assert_eq!(
        hip.post_json_from(
            "/v1/register",
            reg_body.clone(),
            "10.1.2.3",
            &[(
                "x-forwarded-for",
                "garbage, 2001:db8:abcd:0001::1, 10.9.9.9"
            )]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        hip.post_json_from(
            "/v1/register",
            reg_body.clone(),
            "10.1.2.3",
            &[(
                "x-forwarded-for",
                "192.0.2.99, 2001:db8:abcd:0001::ffff, 10.9.9.9"
            )]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        hip.post_json_from(
            "/v1/register",
            reg_body.clone(),
            "10.1.2.3",
            &[("x-forwarded-for", "2001:db8:abcd:0001::2")]
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Distinct /64 gets its own bucket, and 4th distinct IP triggers LRU eviction at cap=3.
    assert_eq!(
        hip.post_json_from(
            "/v1/register",
            reg_body.clone(),
            "10.1.2.3",
            &[("x-forwarded-for", "2001:db8:abcd:0002::1")]
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        hip.post_json_from("/v1/register", reg_body, "203.0.113.99", &[])
            .await
            .0,
        StatusCode::OK
    );
    let ip_snap = hip.state.metrics_snapshot();
    assert_eq!(ip_snap.active_ip_buckets, 3);
    assert_eq!(ip_snap.ip_bucket_lru_evictions, 1);

    // After 60s all IP buckets are full again and TTL-evicted.
    hip.clock.advance_secs(60);
    assert_eq!(hip.state.metrics_snapshot().active_ip_buckets, 0);
}

struct ExactAttestationVerifier {
    expected_ios_hash: [u8; 32],
}

#[async_trait]
impl AttestationVerifier for ExactAttestationVerifier {
    async fn verify(&self, ctx: &AttestationContext<'_>) -> Result<(), AttestationError> {
        if ctx.platform == Platform::Ios {
            assert_eq!(ctx.push_token_sha256, self.expected_ios_hash);
        }
        match ctx.attestation {
            None => Err(AttestationError::Missing),
            Some("valid-assertion") => Ok(()),
            Some("down") => Err(AttestationError::Unavailable),
            Some(_) => Err(AttestationError::Invalid),
        }
    }
}

#[tokio::test]
async fn push_relay_attestation_seam_and_fail_closed_required_mode() {
    let h_req =
        Harness::start_with(|cfg| cfg.attestation_mode = AttestationMode::Required, None).await;
    assert_eq!(
        h_req
            .post_json(
                "/v1/register",
                json!({
                    "v": 1, "platform": "ios", "app_id": APP_ID, "env": "prod",
                    "push_token": IOS_TOKEN, "attestation": "anything"
                }),
            )
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );

    let expected_ios_hash: [u8; 32] = Sha256::digest(IOS_TOKEN.as_bytes()).into();
    let verifier = Arc::new(ExactAttestationVerifier { expected_ios_hash });
    let h = Harness::start_with(
        |cfg| cfg.attestation_mode = AttestationMode::Required,
        Some(verifier),
    )
    .await;
    for (att, want) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("bad"), StatusCode::UNAUTHORIZED),
        (Some("down"), StatusCode::SERVICE_UNAVAILABLE),
        (Some("valid-assertion"), StatusCode::OK),
    ] {
        let mut body = json!({
            "v": 1, "platform": "ios", "app_id": APP_ID, "env": "prod",
            "push_token": IOS_TOKEN_UPPER
        });
        if let Some(a) = att {
            body["attestation"] = json!(a);
        }
        assert_eq!(
            h.post_json("/v1/register", body).await.0,
            want,
            "att={att:?}"
        );
    }
}

#[tokio::test]
async fn push_relay_zero_pii_logs_metrics_and_debug_redaction() {
    let h = Harness::start().await;
    let sender_url = "https://private-instance.example.test/secret-path";
    let peer_ip = "203.0.113.77";
    let enc = sample_enc();
    let ct = sample_ct("ultra-secret-payload");
    let collapse = "collapse-sentinel-99";
    let headline = "Sensitive Live Activity Headline";

    let reg_ios = h.register("ios", "prod", IOS_TOKEN).await;
    let reg_fcm = h.register("android", "prod", ANDROID_TOKEN).await;
    let ios_tok = reg_ios["relay_token"].as_str().unwrap().to_string();
    let ios_rid = reg_ios["route_id"].as_str().unwrap().to_string();
    let ios_sec = reg_ios["revoke_secret"].as_str().unwrap().to_string();
    let fcm_tok = reg_fcm["relay_token"].as_str().unwrap().to_string();
    let fcm_rid = reg_fcm["route_id"].as_str().unwrap().to_string();
    let fcm_sec = reg_fcm["revoke_secret"].as_str().unwrap().to_string();

    // Exercise success and failure paths, including an upstream echoing secrets/URLs.
    let _ = h
        .post_json_from(
            "/v1/send",
            json!({
                "v": 1, "relay_token": ios_tok, "msg_id": MSG_UUID, "mode": "e2ee",
                "collapse_key": collapse, "enc": enc, "ct": ct
            }),
            peer_ip,
            &[("origin", sender_url), ("referer", sender_url)],
        )
        .await;
    let _ = h
        .post_json_from(
            "/v1/send",
            json!({
                "v": 1, "relay_token": ios_tok, "msg_id": MSG_UUID, "mode": "liveactivity",
                "live_activity": { "event": "update", "content_state": { "headline": headline } }
            }),
            peer_ip,
            &[],
        )
        .await;
    h.fcm.enqueue_send(CannedResp::json(
        500,
        json!({ "error": { "message": format!("boom {ANDROID_TOKEN} {sender_url} {ct}") } }),
    ));
    let (st, _, err_body) = h
        .post_json_from(
            "/v1/send",
            json!({ "v": 1, "relay_token": fcm_tok, "msg_id": MSG_UUID, "mode": "wake" }),
            peer_ip,
            &[],
        )
        .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    let _ = h
        .post_json_from(
            "/v1/send",
            json!({ "v": 1, "relay_token": ios_tok, "msg_id": MSG_UUID, "mode": "wake", "url": sender_url }),
            peer_ip,
            &[],
        )
        .await;
    let _ = h
        .post_json(
            "/v1/revoke",
            json!({ "relay_token": ios_tok, "revoke_secret": "wrong-secret-sentinel" }),
        )
        .await;
    let _ = h
        .post_json(
            "/v1/revoke",
            json!({ "relay_token": ios_tok, "revoke_secret": ios_sec }),
        )
        .await;

    h.state.emit_metrics_summary();
    let log_lines = h.logs.lines();
    assert!(!log_lines.is_empty());

    let mresp = h
        .state
        .metrics_router()
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mresp.status(), StatusCode::OK);
    let prom = String::from_utf8(
        mresp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(prom.contains("imp_push_relay_requests_total"));

    let cfg = build_config(
        &h.apns_prod.base_url,
        &h.apns_sandbox.base_url,
        &h.fcm.base_url,
        KeyRing::new("k1", [("k1".to_string(), [0x11u8; 32])]).unwrap(),
    );
    let combined = format!("{}\n{prom}\n{err_body}\n{cfg:?}", log_lines.join("\n"));
    for needle in [
        IOS_TOKEN,
        ANDROID_TOKEN,
        ios_tok.as_str(),
        ios_rid.as_str(),
        ios_sec.as_str(),
        fcm_tok.as_str(),
        fcm_rid.as_str(),
        fcm_sec.as_str(),
        enc.as_str(),
        ct.as_str(),
        sender_url,
        "private-instance.example.test",
        peer_ip,
        MSG_UUID,
        collapse,
        headline,
        "wrong-secret-sentinel",
        "oauth_tok_secret_1",
        &test_keys().apns_pem[32..64],
        &test_keys().fcm_pem[32..64],
    ] {
        assert!(
            !combined.contains(needle),
            "leaked sensitive value in logs/metrics/debug"
        );
    }
}

#[test]
fn push_relay_config_env_file_loading_and_zero_argv_secrets() {
    // CLI rejects secret-bearing flags and accepts only non-secret operational flags.
    let ok = CliArgs::try_parse_from([
        "imp-push-relay",
        "--bind",
        "127.0.0.1:9000",
        "--metrics-bind",
        "127.0.0.1:9001",
        "--check-config",
    ])
    .expect("valid cli");
    assert!(ok.check_config);
    for flag in [
        "--sealing-key",
        "--sealing-keys",
        "--apns-p8",
        "--apns-key",
        "--fcm-service-account",
        "--fcm-key",
        "--token",
    ] {
        assert!(
            CliArgs::try_parse_from(["imp-push-relay", flag, "secret"]).is_err(),
            "CLI must reject {flag}"
        );
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let keys_path = dir.path().join("sealing.keys");
    let p8_path = dir.path().join("apns.p8");
    let fcm_path = dir.path().join("fcm.json");
    let k1_hex = hex::encode([0x33u8; 32]);
    let k2_b64 = B64URL.encode([0x44u8; 32]);
    std::fs::write(&keys_path, format!("k1:{k1_hex}\nk2:{k2_b64}\n")).unwrap();
    std::fs::write(&p8_path, &test_keys().apns_pem).unwrap();
    std::fs::write(
        &fcm_path,
        fcm_sa_json("https://oauth2.googleapis.com/token"),
    )
    .unwrap();

    let mut env = BTreeMap::from([
        (
            "IMP_RELAY_SEALING_KEYS_FILE".to_string(),
            keys_path.display().to_string(),
        ),
        ("IMP_RELAY_ACTIVE_KID".to_string(), "k2".to_string()),
        (
            "IMP_RELAY_APNS_KEY_ID".to_string(),
            "APNSKEY123".to_string(),
        ),
        (
            "IMP_RELAY_APNS_TEAM_ID".to_string(),
            "TEAMID4567".to_string(),
        ),
        (
            "IMP_RELAY_APNS_P8_FILE".to_string(),
            p8_path.display().to_string(),
        ),
        (
            "IMP_RELAY_FCM_SERVICE_ACCOUNT_FILE".to_string(),
            fcm_path.display().to_string(),
        ),
        (
            "IMP_RELAY_TRUSTED_PROXIES".to_string(),
            "127.0.0.1, fd00::/64".to_string(),
        ),
        (
            "IMP_RELAY_ALLOWED_APP_IDS".to_string(),
            "is.suo.impromptu, org.example.fork".to_string(),
        ),
    ]);
    let cfg = RelayConfig::from_env_map(&env).expect("load env+file config");
    assert_eq!(cfg.keyring.active_kid(), "k2");
    assert_eq!(cfg.trusted_proxies.len(), 2);
    assert_eq!(cfg.allowed_app_ids.len(), 2);
    assert!(cfg.apns.is_some() && cfg.fcm.is_some());

    // Setting both VAR and VAR_FILE fails closed.
    env.insert("IMP_RELAY_SEALING_KEYS".to_string(), format!("k1:{k1_hex}"));
    assert!(RelayConfig::from_env_map(&env).is_err());
    env.remove("IMP_RELAY_SEALING_KEYS");

    // Multiple keys without IMP_RELAY_ACTIVE_KID fails closed.
    env.remove("IMP_RELAY_ACTIVE_KID");
    assert!(RelayConfig::from_env_map(&env).is_err());
    env.insert("IMP_RELAY_ACTIVE_KID".to_string(), "k2".to_string());

    // Env config strictly rejects insecure http:// upstream URLs (even loopback).
    env.insert(
        "IMP_RELAY_APNS_PROD_URL".to_string(),
        "http://127.0.0.1:8443".to_string(),
    );
    assert!(RelayConfig::from_env_map(&env).is_err());
    env.remove("IMP_RELAY_APNS_PROD_URL");

    // Invalid numeric config fails closed (no silent default).
    env.insert(
        "IMP_RELAY_ROUTE_SILENT_PER_HOUR".to_string(),
        "0".to_string(),
    );
    assert!(RelayConfig::from_env_map(&env).is_err());
    env.insert(
        "IMP_RELAY_ROUTE_SILENT_PER_HOUR".to_string(),
        "abc".to_string(),
    );
    assert!(RelayConfig::from_env_map(&env).is_err());
    env.remove("IMP_RELAY_ROUTE_SILENT_PER_HOUR");

    // TTL above 30 days fails closed.
    env.insert(
        "IMP_RELAY_TOKEN_TTL_SECS".to_string(),
        (MAX_TOKEN_TTL_SECS + 1).to_string(),
    );
    assert!(RelayConfig::from_env_map(&env).is_err());
    env.remove("IMP_RELAY_TOKEN_TTL_SECS");

    // Partial APNs config fails closed.
    env.remove("IMP_RELAY_APNS_TEAM_ID");
    assert!(RelayConfig::from_env_map(&env).is_err());
    env.insert(
        "IMP_RELAY_APNS_TEAM_ID".to_string(),
        "TEAMID4567".to_string(),
    );

    // Bad secret value is never echoed in ConfigError.
    env.remove("IMP_RELAY_SEALING_KEYS_FILE");
    env.insert(
        "IMP_RELAY_SEALING_KEYS".to_string(),
        "k1:SUPER_SECRET_BAD_KEY_999".to_string(),
    );
    env.insert("IMP_RELAY_ACTIVE_KID".to_string(), "k1".to_string());
    let err = RelayConfig::from_env_map(&env).unwrap_err().to_string();
    assert!(
        !err.contains("SUPER_SECRET_BAD_KEY_999"),
        "error leaked secret: {err}"
    );
}
