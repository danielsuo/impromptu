//! End-to-end tests for generic `DeviceAuthStore`, single-use pairing,
//! rotating Bearer tokens + 10s grace + reuse family revocation,
//! `imp_ui_session` / `imp_ui_device` cookies, CSRF protection, `0600`
//! persistence, Store isolation, and immediate revocation.

use axum::http::header;
use impromptu_store::{CommitOp, MemoryBackend, StoreBackend, OMITTED_ACTOR};
use impromptu_store_http::{
    normalize_crockford_short_code, AuthBackend, AuthCredential, AuthScope, AuthStatusResponse,
    CommitRequest, DeviceAuthError, DeviceAuthStore, DeviceScope, DeviceSummary,
    DigestTokenAuthBackend, HelloResponse, IpCidr, PairExchangeInput, PairStartInput, Principal,
    StoreHttpConfig, StoreHttpHandle, StoreHttpServer, TokenGrant, TokenPairOutput,
    DEVICE_COOKIE_NAME, HOST_DEVICE_COOKIE_NAME, HOST_SESSION_COOKIE_NAME,
    REFRESH_GRACE_WINDOW_MS, SESSION_COOKIE_NAME,
};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;

fn client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

async fn spawn(server: StoreHttpServer) -> StoreHttpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    server.spawn(listener).expect("spawn")
}

fn setup_auth_and_store() -> (TempDir, Arc<DigestTokenAuthBackend>, DeviceAuthStore) {
    let dir = TempDir::new().expect("tempdir");
    let dev = DeviceAuthStore::open(dir.path()).expect("open device_auth");
    let op = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
    op.insert(
        "owner-tok",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    op.insert(
        "peer-tok",
        TokenGrant::bearer(Principal::parse("human:peer").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    op.insert(
        "agent-tok",
        TokenGrant::bearer(Principal::parse("agent:w1").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    (dir, op, dev)
}

fn extract_cookie_pair(resp: &reqwest::Response, name: &str) -> Option<(String, String)> {
    for hv in resp.headers().get_all(header::SET_COOKIE) {
        let Ok(raw) = hv.to_str() else { continue };
        let first = raw.split(';').next().unwrap_or("");
        if let Some((k, v)) = first.split_once('=') {
            if k.trim() == name {
                return Some((v.trim().to_string(), raw.to_string()));
            }
        }
    }
    None
}

#[tokio::test]
async fn full_pairing_lifecycle_bearer_devices_and_immediate_revocation() {
    let (_dir, op, dev) = setup_auth_and_store();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev.clone())
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // 1. Discovery advertises device_pair + capabilities when device_auth is enabled.
    let hello: HelloResponse = http
        .get(format!("{base}/api/hello"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hello.auth_modes.contains(&"device_pair".to_string()));
    assert!(hello.auth_modes.contains(&"bearer_token".to_string()));
    assert!(hello.auth_modes.contains(&"cookie".to_string()));
    assert!(hello.capabilities.contains(&"auth.device_tokens".to_string()));
    assert!(hello.capabilities.contains(&"auth.session_bridge".to_string()));

    // 2. Owner starts pairing; short code & QR code returned once.
    let start_resp = http
        .post(format!("{base}/api/auth/pair/start"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "label": "iPhone Test",
            "scope": "owner",
            "ttl_secs": 120,
            "url": base
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    assert_eq!(
        start_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let start_body: Value = start_resp.json().await.unwrap();
    let short_code = start_body["code"].as_str().unwrap().to_string();
    let qr_code = start_body["qr_code"].as_str().unwrap().to_string();
    assert!(start_body["qr_uri"]
        .as_str()
        .unwrap()
        .starts_with("impromptu://pair?v=1&"));
    assert!(start_body["web_pair_url"]
        .as_str()
        .unwrap()
        .contains("/pair#code="));

    // Exercise Crockford normalization on exchange (lowercase, no hyphen, O->0, I->1).
    let mutated_short = short_code
        .to_lowercase()
        .replace('-', " ")
        .replace('0', "O")
        .replace('1', "l");
    assert_eq!(
        normalize_crockford_short_code(&mutated_short),
        normalize_crockford_short_code(&short_code)
    );

    // 3. Exchange short code for rotating token pair.
    let ex_resp = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({
            "code": mutated_short,
            "device_label": "My iPhone",
            "platform": "ios",
            "app_version": "1.2.3"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex_resp.status(), StatusCode::OK);
    let pair: TokenPairOutput = ex_resp.json().await.unwrap();
    assert!(pair.device_id.starts_with("dev_"));
    assert_eq!(pair.principal, "human:owner");
    assert_eq!(pair.scopes, vec![DeviceScope::Owner]);

    // Single-use: replaying short code returns 401; immediate second replay from same IP hits 429 backoff.
    let r_replay_short = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": short_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_replay_short.status(), StatusCode::UNAUTHORIZED);
    let r_replay_qr = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": qr_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_replay_qr.status(), StatusCode::TOO_MANY_REQUESTS);
    // And direct store check from a distinct IP confirms QR replay itself also fails with 401.
    let qr_replay_err = dev
        .exchange_pairing(
            PairExchangeInput {
                code: qr_code.clone(),
                ..Default::default()
            },
            IpAddr::V4(Ipv4Addr::new(10, 9, 9, 9)),
            dev.instance_id(),
        )
        .unwrap_err();
    assert!(matches!(qr_replay_err, DeviceAuthError::Unauthorized(_)));

    // 4. Device Bearer token works for /api/auth/status + Store commit/read + SSE.
    let status: AuthStatusResponse = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(&pair.access_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status.device_id.as_deref(), Some(pair.device_id.as_str()));
    assert_eq!(status.scope, AuthScope::Owner);

    let commit_r = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(&pair.access_token)
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:paired".into()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "hello" }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(commit_r.status(), StatusCode::OK);

    // 5. GET /api/auth/devices lists scrubbed device metadata with zero token leaks.
    let list_r = http
        .get(format!("{base}/api/auth/devices"))
        .bearer_auth(&pair.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(list_r.status(), StatusCode::OK);
    let list_raw = list_r.text().await.unwrap();
    assert!(!list_raw.contains(&pair.access_token));
    assert!(!list_raw.contains(&pair.refresh_token));
    assert!(!list_raw.contains(&qr_code));
    let list_json: Value = serde_json::from_str(&list_raw).unwrap();
    let devices: Vec<DeviceSummary> =
        serde_json::from_value(list_json["devices"].clone()).unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].device_id, pair.device_id);
    assert_eq!(devices[0].label, "My iPhone");
    assert_eq!(devices[0].platform.as_deref(), Some("ios"));
    assert!(devices[0].current);
    assert!(devices[0].revoked_at_ms.is_none());

    // 6. DELETE /api/auth/devices/{id} immediately revokes access + refresh tokens.
    let del_r = http
        .delete(format!("{base}/api/auth/devices/{}", pair.device_id))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(del_r.status(), StatusCode::OK);
    let del_json: Value = del_r.json().await.unwrap();
    assert_eq!(del_json["revoked"], true);
    assert_eq!(del_json["already_revoked"], false);

    // Idempotent second delete reports already_revoked: true.
    let del2_json: Value = http
        .delete(format!("{base}/api/auth/devices/{}", pair.device_id))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del2_json["already_revoked"], true);

    // Very next request with revoked device Bearer token fails closed with 401!
    assert_eq!(
        http.get(format!("{base}/api/auth/status"))
            .bearer_auth(&pair.access_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http.post(format!("{base}/api/auth/token"))
            .json(&json!({
                "grant_type": "refresh_token",
                "refresh_token": pair.refresh_token
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn disabled_device_auth_omits_capability_and_returns_404() {
    let op = Arc::new(DigestTokenAuthBackend::new("inst_plain"));
    op.insert(
        "owner-tok",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    let server = StoreHttpServer::builder({ let b = Arc::new(MemoryBackend::new()); impromptu_store::seed_store_owner(b.as_ref(), "human:owner").unwrap(); b })
        .auth_backend(op)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    let hello: HelloResponse = http
        .get(format!("{base}/api/hello"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!hello.auth_modes.contains(&"device_pair".to_string()));
    assert!(!hello.capabilities.contains(&"auth.device_tokens".to_string()));
    assert!(!hello.capabilities.contains(&"auth.session_bridge".to_string()));

    assert_eq!(
        http.post(format!("{base}/api/auth/pair/start"))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        http.post(format!("{base}/api/auth/pair/exchange"))
            .json(&json!({ "code": "ABCD-EFGH" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        http.get(format!("{base}/api/auth/devices"))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn non_owner_403_readonly_cannot_escalate_expiry_and_five_attempt_burn() {
    let (_dir, op, dev) = setup_auth_and_store();
    let server = StoreHttpServer::builder({ let b = Arc::new(MemoryBackend::new()); impromptu_store::seed_store_owner(b.as_ref(), "human:owner").unwrap(); b })
        .auth_backend(op)
        .device_auth(dev.clone())
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Non-owner callers get 403 on pair/start, devices, and device delete.
    for tok in ["peer-tok", "agent-tok"] {
        assert_eq!(
            http.post(format!("{base}/api/auth/pair/start"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            http.get(format!("{base}/api/auth/devices"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            http.delete(format!("{base}/api/auth/devices/dev_00000000000000000000000000000000"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    // Mint a ReadOnly device -> cannot commit or escalate via x-impromptu-principal.
    let ro_start: Value = http
        .post(format!("{base}/api/auth/pair/start"))
        .bearer_auth("owner-tok")
        .json(&json!({ "scope": "read_only" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ro_pair: TokenPairOutput = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": ro_start["qr_code"].as_str().unwrap() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ro_pair.scopes, vec![DeviceScope::ReadOnly]);
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .bearer_auth(&ro_pair.access_token)
            .json(&CommitRequest::default())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.get(format!("{base}/api/auth/status"))
            .bearer_auth(&ro_pair.access_token)
            .header("x-impromptu-principal", "human:other")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Direct store unit checks for deterministic expiry & 5-attempt burn + 429 rate limit.
    let offer = dev
        .start_pairing_at(
            PairStartInput {
                principal: "human:owner".into(),
                scope: DeviceScope::Owner,
                label: None,
                ttl_secs: 60,
                base_url: None,
                instance_id: dev.instance_id().into(),
            },
            1_000_000,
        )
        .unwrap();
    // Expired at 1_000_000 + 60_000.
    let exp_err = dev
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code.clone(),
                ..Default::default()
            },
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
            dev.instance_id(),
            1_060_000,
        )
        .unwrap_err();
    assert!(matches!(exp_err, DeviceAuthError::Unauthorized(_)));

    // Fresh offer burned after 5 wrong guesses from distinct IPs, then valid code fails too.
    let offer2 = dev
        .start_pairing_at(
            PairStartInput {
                principal: "human:owner".into(),
                scope: DeviceScope::Owner,
                label: None,
                ttl_secs: 60,
                base_url: None,
                instance_id: dev.instance_id().into(),
            },
            2_000_000,
        )
        .unwrap();
    for i in 1..=5u8 {
        let err = dev
            .exchange_pairing_at(
                PairExchangeInput {
                    code: "ZZZZ-ZZZZ".into(),
                    ..Default::default()
                },
                IpAddr::V4(Ipv4Addr::new(10, 0, 1, i)),
                dev.instance_id(),
                2_000_000 + i as i64,
            )
            .unwrap_err();
        assert!(matches!(err, DeviceAuthError::Unauthorized(_)));
    }
    let burned_err = dev
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer2.qr_code,
                ..Default::default()
            },
            IpAddr::V4(Ipv4Addr::new(10, 0, 1, 99)),
            dev.instance_id(),
            2_000_010,
        )
        .unwrap_err();
    assert!(matches!(burned_err, DeviceAuthError::Unauthorized(_)));

    // Repeated wrong guesses from same IP trigger RateLimited (429 with Retry-After).
    let bad_http = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": "ZZZZ-ZZZZ" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_http.status(), StatusCode::UNAUTHORIZED);
    let rl_http = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": "ZZZZ-ZZZZ" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rl_http.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(rl_http.headers().contains_key(header::RETRY_AFTER));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn refresh_rotation_grace_window_and_reuse_revokes_family() {
    let (_dir, _op, dev) = setup_auth_and_store();
    let offer = dev
        .start_pairing_at(
            PairStartInput {
                principal: "human:owner".into(),
                scope: DeviceScope::Owner,
                label: Some("Phone".into()),
                ttl_secs: 60,
                base_url: None,
                instance_id: dev.instance_id().into(),
            },
            10_000,
        )
        .unwrap();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let p1 = dev
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code,
                ..Default::default()
            },
            ip,
            dev.instance_id(),
            10_100,
        )
        .unwrap();

    // Rotate once -> new tokens.
    let p2 = dev
        .refresh_token_at(&p1.refresh_token, ip, dev.instance_id(), 11_000)
        .unwrap();
    assert_ne!(p2.refresh_token, p1.refresh_token);
    assert_ne!(p2.access_token, p1.access_token);

    // Replaying p1.refresh_token inside 10s grace window returns p2 idempotently.
    let p2_grace = dev
        .refresh_token_at(&p1.refresh_token, ip, dev.instance_id(), 15_000)
        .unwrap();
    assert_eq!(p2_grace.refresh_token, p2.refresh_token);
    assert_eq!(p2_grace.access_token, p2.access_token);

    // Once the client has used p2, replaying p1.refresh_token AFTER the grace window
    // immediately revokes the whole device!
    dev.refresh_token_at(&p2.refresh_token, ip, dev.instance_id(), 16_000)
        .unwrap();
    let replay_err = dev
        .refresh_token_at(
            &p1.refresh_token,
            ip,
            dev.instance_id(),
            11_000 + REFRESH_GRACE_WINDOW_MS + 1,
        )
        .unwrap_err();
    assert!(matches!(replay_err, DeviceAuthError::Unauthorized(_)));
    assert!(dev
        .authenticate(&AuthCredential::Bearer(p2.access_token.into()))
        .await
        .is_err());
    assert!(dev
        .refresh_token_at(
            &p2.refresh_token,
            ip,
            dev.instance_id(),
            11_000 + REFRESH_GRACE_WINDOW_MS + 2
        )
        .is_err());
}

#[tokio::test]
async fn lost_refresh_response_can_be_retried_until_the_new_pair_is_used() {
    let (dir, _op, dev) = setup_auth_and_store();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let pair = || {
        let offer = dev
            .start_pairing_at(
                PairStartInput {
                    principal: "human:owner".into(),
                    scope: DeviceScope::Owner,
                    label: Some("Phone".into()),
                    ttl_secs: 60,
                    base_url: None,
                    instance_id: dev.instance_id().into(),
                },
                now,
            )
            .unwrap();
        dev.exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code,
                ..Default::default()
            },
            ip,
            dev.instance_id(),
            now,
        )
        .unwrap()
    };
    let refresh = |tok: &str, at: i64| dev.refresh_token_at(tok, ip, dev.instance_id(), at);
    let late = REFRESH_GRACE_WINDOW_MS + 1;

    // A session cookie minted before the rotation is not proof that the new pair arrived.
    let p1 = pair();
    let old_session = dev.create_session_at(&p1.device_id, now).unwrap();
    let lost1 = refresh(&p1.refresh_token, now).unwrap();
    assert!(dev
        .authenticate(&AuthCredential::SessionCookie(old_session.session_token.into()))
        .await
        .is_ok());

    // Two responses in a row are lost; the same old token still recovers, and each
    // undelivered pair stops working.
    let lost2 = refresh(&p1.refresh_token, now + late).unwrap();
    assert_ne!(lost2.refresh_token, lost1.refresh_token);
    let got = refresh(&p1.refresh_token, now + 2 * late).unwrap();
    for dead in [&lost1, &lost2] {
        assert!(dev
            .authenticate(&AuthCredential::Bearer(dead.access_token.clone().into()))
            .await
            .is_err());
    }

    // Using the new pair ends the allowance, and that survives a server restart.
    assert!(dev
        .authenticate(&AuthCredential::Bearer(got.access_token.clone().into()))
        .await
        .is_ok());
    let raw = std::fs::read_to_string(dev.db_path()).unwrap();
    assert!(!raw.contains("unconfirmed_predecessor_hash"));
    assert!(refresh(&p1.refresh_token, now + 3 * late).is_err());
    assert!(refresh(&got.refresh_token, now + 3 * late).is_err());

    // A late arrival of a superseded pair means two holders: revoke.
    let q1 = pair();
    let other = refresh(&q1.refresh_token, now).unwrap();
    let q2 = refresh(&q1.refresh_token, now + late).unwrap();
    assert!(refresh(&other.refresh_token, now + late).is_err());
    assert!(refresh(&q2.refresh_token, now + late).is_err());

    // Rotating onwards also proves receipt, and a token past its own expiry never recovers.
    let r1 = pair();
    let r2 = refresh(&r1.refresh_token, now).unwrap();
    refresh(&r2.refresh_token, now + 1).unwrap();
    assert!(refresh(&r1.refresh_token, now + late).is_err());
    let s1 = pair();
    refresh(&s1.refresh_token, now + 1_000).unwrap();
    assert!(refresh(&s1.refresh_token, now + 2_592_000_000).is_err());
    drop(dir);
}

#[tokio::test]
async fn pair_web_session_bridge_csrf_and_logout_lifecycle() {
    let (_dir, op, dev) = setup_auth_and_store();
    let cfg = StoreHttpConfig {
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
        allow_remote: true,
        ..Default::default()
    };
    let server = StoreHttpServer::builder({ let b = Arc::new(MemoryBackend::new()); impromptu_store::seed_store_owner(b.as_ref(), "human:owner").unwrap(); b })
        .config(cfg)
        .auth_backend(op)
        .device_auth(dev.clone())
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let origin = base.clone();
    let http = client();

    // Mint pairing offer for web pairing.
    let offer: Value = http
        .post(format!("{base}/api/auth/pair/start"))
        .bearer_auth("owner-tok")
        .json(&json!({ "scope": "owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let qr = offer["qr_code"].as_str().unwrap();

    // Cross-site / missing Origin / non-JSON /pair/web are rejected without burning code.
    assert_eq!(
        http.post(format!("{base}/api/auth/pair/web"))
            .header("origin", "https://evil.example")
            .json(&json!({ "code": qr }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/auth/pair/web"))
            .header("origin", &origin)
            .header("sec-fetch-site", "cross-site")
            .json(&json!({ "code": qr }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/auth/pair/web"))
            .header("origin", &origin)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(format!(r#"{{"code":"{qr}"}}"#))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    // Same-origin /api/auth/pair/web succeeds, sets HttpOnly; SameSite=Lax imp_ui_device cookie,
    // and clears any stale imp_ui_session / __Host-imp_ui_{session,device} cookies at root so they
    // cannot shadow the newly minted imp_ui_device cookie.
    let web_r = http
        .post(format!("{base}/api/auth/pair/web"))
        .header("origin", &origin)
        .header(
            header::COOKIE,
            format!(
                "{SESSION_COOKIE_NAME}=stale-s; {HOST_SESSION_COOKIE_NAME}=stale-hs; {HOST_DEVICE_COOKIE_NAME}=stale-hd"
            ),
        )
        .json(&json!({ "code": qr, "device_label": "Browser" }))
        .send()
        .await
        .unwrap();
    assert_eq!(web_r.status(), StatusCode::OK);
    assert_eq!(
        web_r
            .headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert!(
        !web_r.headers().contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN),
        "must never emit ACAO on Set-Cookie responses"
    );
    let (dev_cookie, dev_set_cookie) =
        extract_cookie_pair(&web_r, DEVICE_COOKIE_NAME).expect("imp_ui_device cookie");
    assert!(dev_set_cookie.contains("HttpOnly"));
    assert!(dev_set_cookie.contains("SameSite=Lax"));
    for cleared_name in [SESSION_COOKIE_NAME, HOST_SESSION_COOKIE_NAME, HOST_DEVICE_COOKIE_NAME] {
        let (val, hdr) = extract_cookie_pair(&web_r, cleared_name)
            .unwrap_or_else(|| panic!("expected Set-Cookie clearing stale {cleared_name}"));
        assert!(val.is_empty(), "expected empty cleared value for {cleared_name}, got {hdr}");
        assert!(hdr.contains("Max-Age=0"), "expected Max-Age=0 for {cleared_name}, got {hdr}");
        if cleared_name.starts_with("__Host-") {
            assert!(
                hdr.contains("HttpOnly") && hdr.contains("Secure") && hdr.contains("Path=/"),
                "expected strict __Host- clear attributes for {cleared_name}, got {hdr}"
            );
        }
    }
    let web_body = web_r.text().await.unwrap();
    assert!(!web_body.contains(&dev_cookie), "raw cookie never in JSON body");

    // imp_ui_device authenticates GET and same-origin POST, but rejects cross-origin POST (CSRF).
    assert_eq!(
        http.get(format!("{base}/api/auth/status"))
            .header(header::COOKIE, format!("{DEVICE_COOKIE_NAME}={dev_cookie}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .header(header::COOKIE, format!("{DEVICE_COOKIE_NAME}={dev_cookie}"))
            .header("origin", "https://evil.example")
            .json(&CommitRequest::default())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .header(header::COOKIE, format!("{DEVICE_COOKIE_NAME}={dev_cookie}"))
            .header("origin", &origin)
            .json(&CommitRequest::default())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // POST /api/auth/session: operator token -> 403; paired device Bearer -> 200 + imp_ui_session.
    assert_eq!(
        http.post(format!("{base}/api/auth/session"))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let offer2: Value = http
        .post(format!("{base}/api/auth/pair/start"))
        .bearer_auth("owner-tok")
        .json(&json!({ "scope": "owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mob_pair: TokenPairOutput = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": offer2["qr_code"].as_str().unwrap() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sess_r = http
        .post(format!("{base}/api/auth/session"))
        .bearer_auth(&mob_pair.access_token)
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "demo.ts.net")
        .send()
        .await
        .unwrap();
    assert_eq!(sess_r.status(), StatusCode::OK);
    let (sess_cookie, sess_set_cookie) =
        extract_cookie_pair(&sess_r, SESSION_COOKIE_NAME).expect("imp_ui_session cookie");
    assert!(sess_set_cookie.contains("HttpOnly"));
    assert!(sess_set_cookie.contains("SameSite=Lax"));
    assert!(sess_set_cookie.contains("; Secure"));

    // Session cookie authenticates, and logout rejects cross-origin CSRF then clears & revokes.
    assert_eq!(
        http.get(format!("{base}/api/auth/status"))
            .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={sess_cookie}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{base}/api/auth/logout"))
            .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={sess_cookie}"))
            .header("origin", "https://evil.example")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let logout_r = http
        .post(format!("{base}/api/auth/logout"))
        .header(
            header::COOKIE,
            format!("{SESSION_COOKIE_NAME}={sess_cookie}; {DEVICE_COOKIE_NAME}={dev_cookie}"),
        )
        .header("origin", &origin)
        .send()
        .await
        .unwrap();
    assert_eq!(logout_r.status(), StatusCode::OK);
    let clear_headers: Vec<String> = logout_r
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    assert!(clear_headers
        .iter()
        .any(|h| h.starts_with("imp_ui_session=;") && h.contains("Max-Age=0")));
    assert!(clear_headers
        .iter()
        .any(|h| h.starts_with("imp_ui_device=;") && h.contains("Max-Age=0")));

    // Revoked session and web-device cookies now fail with 401.
    for cookie_hdr in [
        format!("{SESSION_COOKIE_NAME}={sess_cookie}"),
        format!("{DEVICE_COOKIE_NAME}={dev_cookie}"),
    ] {
        assert_eq!(
            http.get(format!("{base}/api/auth/status"))
                .header(header::COOKIE, cookie_hdr)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn devices_db_permissions_store_isolation_and_cross_process_reload() {
    let root = TempDir::new().unwrap();
    let store_dir = root.path().join("store_data");
    std::fs::create_dir_all(&store_dir).unwrap();
    let store_file = store_dir.join("store.db");

    // Refuses auth_dir inside a Store's parent directory tree.
    let inside = store_dir.join("auth");
    assert!(DeviceAuthStore::open_outside_stores(&inside, &[store_file.as_path()]).is_err());

    let auth_dir = root.path().join("auth_state");
    let dev_a = DeviceAuthStore::open_outside_stores(&auth_dir, &[store_file.as_path()]).unwrap();
    let dev_b = DeviceAuthStore::open_outside_stores(&auth_dir, &[store_file.as_path()]).unwrap();
    assert_eq!(dev_a.instance_id(), dev_b.instance_id());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777;
        let db_mode = std::fs::metadata(dev_a.db_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(db_mode, 0o600);
    }

    let offer = dev_a
        .start_pairing(PairStartInput {
            principal: "human:owner".into(),
            scope: DeviceScope::Owner,
            label: None,
            ttl_secs: 60,
            base_url: None,
            instance_id: dev_a.instance_id().into(),
        })
        .unwrap();
    let pair = dev_a
        .exchange_pairing(
            PairExchangeInput {
                code: offer.qr_code.clone(),
                ..Default::default()
            },
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            dev_a.instance_id(),
        )
        .unwrap();

    // devices.db on disk contains zero raw secrets/tokens/codes.
    let disk_text = std::fs::read_to_string(dev_a.db_path()).unwrap();
    assert!(!disk_text.contains(&offer.qr_code));
    assert!(!disk_text.contains(&pair.access_token));
    assert!(!disk_text.contains(&pair.refresh_token));
    let dbg = format!("{dev_a:?} {pair:?} {offer:?}");
    assert!(!dbg.contains(&offer.qr_code));
    assert!(!dbg.contains(&pair.access_token));
    assert!(!dbg.contains(&pair.refresh_token));

    // Instance B sees the paired device and revokes it -> Instance A immediately invalidates it!
    assert!(dev_b
        .authenticate(&AuthCredential::Bearer(pair.access_token.clone().into()))
        .await
        .is_ok());
    dev_b.revoke_device(&pair.device_id).unwrap();
    assert!(dev_a
        .authenticate(&AuthCredential::Bearer(pair.access_token.into()))
        .await
        .is_err());
}

#[tokio::test]
async fn primary_grant_with_colliding_device_id_cannot_escalate_or_bypass_sse_revocation() {
    let (_dir, op, dev) = setup_auth_and_store();
    let cfg = StoreHttpConfig {
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
        sse_revocation_poll_ms: 50,
        sse_heartbeat_ms: 1_000,
        ..Default::default()
    };
    let server = StoreHttpServer::builder({ let b = Arc::new(MemoryBackend::new()); impromptu_store::seed_store_owner(b.as_ref(), "human:owner").unwrap(); b })
        .config(cfg)
        .auth_backend(Arc::clone(&op) as Arc<dyn AuthBackend>)
        .device_auth(dev.clone())
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Pair an active Owner device so its device_id exists in DeviceAuthStore.
    let offer: Value = http
        .post(format!("{base}/api/auth/pair/start"))
        .bearer_auth("owner-tok")
        .json(&json!({ "scope": "owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let paired: TokenPairOutput = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": offer["qr_code"].as_str().unwrap() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Primary DigestTokenAuthBackend issues a ReadOnly grant colliding with `paired.device_id`.
    let mut colliding_grant =
        TokenGrant::bearer(Principal::parse("agent:ro").unwrap(), AuthScope::ReadOnly);
    colliding_grant.device_id = Some(paired.device_id.clone());
    let primary_sess = op.insert("colliding-ro", colliding_grant).unwrap();

    // 1. Primary grant with colliding device_id MUST NOT mint a DeviceAuthStore session (403).
    assert_eq!(
        http.post(format!("{base}/api/auth/session"))
            .bearer_auth("colliding-ro")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // 2. Primary grant with colliding device_id MUST NOT pollute paired device's tailscale_login.
    assert_eq!(
        http.get(format!("{base}/api/auth/status"))
            .bearer_auth("colliding-ro")
            .header("tailscale-user-login", "spoof@example.com")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let devices: Value = http
        .get(format!("{base}/api/auth/devices"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(devices["devices"][0]["tailscale_login"].is_null());

    // 3. SSE stream for primary grant stays open across revocation_poll ticks, and closes
    //    immediately when primary revokes `primary_sess` (not routed to DeviceAuthStore).
    let mut sse_resp = http
        .get(format!("{base}/api/v1/events"))
        .bearer_auth("colliding-ro")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let first_chunk = tokio::time::timeout(Duration::from_secs(2), sse_resp.chunk())
        .await
        .expect("hello timeout")
        .unwrap()
        .expect("hello bytes");
    assert!(String::from_utf8_lossy(&first_chunk).contains("event: hello"));

    // Survives past multiple 50ms revocation poll ticks without false-positive DeviceAuthStore drop.
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(op.revoke_session(&primary_sess));
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(Some(_)) = sse_resp.chunk().await {}
    })
    .await;
    assert!(closed.is_ok(), "SSE stream must terminate immediately on primary revocation");

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn cookie_csrf_rejects_scheme_downgrade_and_duplicate_sec_fetch_site() {
    let (_dir, op, dev) = setup_auth_and_store();
    let cfg = StoreHttpConfig {
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
        allow_remote: true,
        ..Default::default()
    };
    let server = StoreHttpServer::builder({ let b = Arc::new(MemoryBackend::new()); impromptu_store::seed_store_owner(b.as_ref(), "human:owner").unwrap(); b })
        .config(cfg)
        .auth_backend(op)
        .device_auth(dev)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    let offer: Value = http
        .post(format!("{base}/api/auth/pair/start"))
        .bearer_auth("owner-tok")
        .json(&json!({ "scope": "owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pair: TokenPairOutput = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": offer["qr_code"].as_str().unwrap() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sess_r = http
        .post(format!("{base}/api/auth/session"))
        .bearer_auth(&pair.access_token)
        .send()
        .await
        .unwrap();
    let (sess_cookie, _) =
        extract_cookie_pair(&sess_r, SESSION_COOKIE_NAME).expect("imp_ui_session cookie");

    // 1. Behind trusted TLS proxy, cleartext Origin scheme (http:// vs https://) is rejected (403).
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={sess_cookie}"))
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-host", "node.tailnet.ts.net")
            .header("origin", "http://node.tailnet.ts.net")
            .json(&CommitRequest::default())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    // Matching https:// Origin succeeds.
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={sess_cookie}"))
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-host", "node.tailnet.ts.net")
            .header("origin", "https://node.tailnet.ts.net")
            .json(&CommitRequest::default())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 2. Duplicate Sec-Fetch-Site: same-origin + cross-site (without Origin) is rejected (403).
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={sess_cookie}"))
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-site", "cross-site")
            .json(&CommitRequest::default())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn pairing_web_exchange_and_cloud_bootstrap_persist_profile_and_enforce_rbac() {
    use impromptu_store::backend::canonical_store_members_table_spec;
    use impromptu_store::{Caller, SqlVal, Store, StoreRead, StoreReadResult};
    use impromptu_store_http::CloudBootstrapInput;
    use std::collections::BTreeMap;

    let read_node = |be: &dyn StoreBackend, id: &str| match be
        .read(StoreRead::Node { id: id.to_string() })
        .unwrap()
    {
        StoreReadResult::Node(n) => n,
        other => panic!("unexpected read result for {id}: {other:?}"),
    };

    // (1) Standard pairing (/api/auth/pair/web & /api/auth/pair/exchange).
    let (_dir, op, dev) = setup_auth_and_store();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let store = Store::from_backend(Arc::clone(&backend));
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev.clone())
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();
    let mint = |principal: &str, scope: DeviceScope| {
        dev.start_pairing(PairStartInput {
            principal: principal.to_string(),
            scope,
            label: Some("test".into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: dev.instance_id().to_string(),
        })
        .unwrap()
    };

    let p1 = mint("human:owner", DeviceScope::Owner);
    // Invalid profiles and unknown top-level `principal` return 400 without burning `p1`.
    for bad_body in [
        json!({ "code": p1.qr_code, "profile": { "display_name": "   " } }),
        json!({ "code": p1.qr_code, "profile": { "display_name": "x".repeat(129) } }),
        json!({ "code": p1.qr_code, "profile": { "handle": "Bad--Handle" } }),
        json!({ "code": p1.qr_code, "profile": { "avatar": "javascript:alert(1)" } }),
        json!({ "code": p1.qr_code, "profile": { "role": "admin" } }),
        json!({ "code": p1.qr_code, "principal": "human:alice", "profile": { "display_name": "X" } }),
    ] {
        let r = http
            .post(format!("{base}/api/auth/pair/web"))
            .header(header::ORIGIN, &base)
            .json(&bad_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "expected 400 for {bad_body}");
    }

    // Valid /api/auth/pair/web redeems `p1` and persists normalized profile on `human:owner`.
    let ok1 = http
        .post(format!("{base}/api/auth/pair/web"))
        .header(header::ORIGIN, &base)
        .json(&json!({
            "code": p1.qr_code,
            "device_label": "Laptop",
            "platform": "web",
            "profile": {
                "display_name": "  Alex Rivera ",
                "handle": "alex.r",
                "title": "Engineer",
                "bio": "Hello\nWorld",
            },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok1.status(), StatusCode::OK, "{}", ok1.text().await.unwrap());
    let n1 = read_node(backend.as_ref(), "human:owner").expect("human:owner created");
    assert!(n1.tags.contains(&"actor".to_string()) && n1.tags.contains(&"human".to_string()));
    assert_eq!(n1.body["display_name"], "Alex Rivera");
    assert_eq!(n1.body["handle"], "alex.r");
    assert_eq!(n1.body["title"], "Engineer");
    assert_eq!(n1.body["bio"], "Hello\nWorld");

    // Partial /api/auth/pair/exchange updates display_name and preserves omitted/null fields.
    let p2 = mint("human:owner", DeviceScope::Owner);
    let ok2 = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({
            "code": p2.qr_code,
            "profile": { "display_name": "Alex R.", "bio": null },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok2.status(), StatusCode::OK);
    let pair2: TokenPairOutput = ok2.json().await.unwrap();
    let n2 = read_node(backend.as_ref(), "human:owner").unwrap();
    assert_eq!(n2.body["display_name"], "Alex R.");
    assert_eq!(n2.body["handle"], "alex.r");
    assert_eq!(n2.body["title"], "Engineer");
    assert_eq!(n2.body["bio"], "Hello\nWorld");

    // Paired owner still cannot overwrite another user's profile (403).
    let cross = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(&pair2.access_token)
        .json(&json!({
            "client_op_id": "pair-cross-403",
            "preconditions": [],
            "ops": [{
                "PatchNode": {
                    "id": "human:alice",
                    "patch": { "display_name": "Spoof" },
                    "actor": "human:owner"
                }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), StatusCode::FORBIDDEN);

    // Read-only pairing code rejects profile (403) without burning the code, then pairs cleanly
    // without profile and leaves the existing profile untouched.
    let p_ro = mint("human:owner", DeviceScope::ReadOnly);
    let ro_bad = http
        .post(format!("{base}/api/auth/pair/web"))
        .header(header::ORIGIN, &base)
        .json(&json!({ "code": p_ro.qr_code, "profile": { "display_name": "Nope" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_bad.status(), StatusCode::FORBIDDEN);
    let ro_ok = http
        .post(format!("{base}/api/auth/pair/web"))
        .header(header::ORIGIN, &base)
        .json(&json!({ "code": p_ro.qr_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_ok.status(), StatusCode::OK);
    assert_eq!(
        read_node(backend.as_ref(), "human:owner").unwrap().body["display_name"],
        "Alex R."
    );

    // Non-human agent pairing code rejects profile (403) without burning the code.
    let p_ag = mint("agent:w1", DeviceScope::Peer);
    let ag_bad = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": p_ag.qr_code, "profile": { "display_name": "Bot" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(ag_bad.status(), StatusCode::FORBIDDEN);
    let ag_ok = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": p_ag.qr_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(ag_ok.status(), StatusCode::OK);

    // Guest member pairing code rejects profile (403) without burning the code.
    store.ensure_table_spec(&canonical_store_members_table_spec()).unwrap();
    let now = backend.now_ms();
    let mut g_vals = BTreeMap::new();
    g_vals.insert("principal".into(), SqlVal::Text("human:guest1".into()));
    g_vals.insert("role".into(), SqlVal::Text("guest".into()));
    g_vals.insert("status".into(), SqlVal::Text("active".into()));
    g_vals.insert("invited_by".into(), SqlVal::Text("human:owner".into()));
    g_vals.insert("joined_at_ms".into(), SqlVal::Int(now));
    g_vals.insert("updated_at_ms".into(), SqlVal::Int(now));
    let mut o_vals = BTreeMap::new();
    o_vals.insert("principal".into(), SqlVal::Text("human:owner".into()));
    o_vals.insert("role".into(), SqlVal::Text("owner".into()));
    o_vals.insert("status".into(), SqlVal::Text("active".into()));
    o_vals.insert("invited_by".into(), SqlVal::Text("human:owner".into()));
    o_vals.insert("joined_at_ms".into(), SqlVal::Int(now));
    o_vals.insert("updated_at_ms".into(), SqlVal::Int(now));
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:owner".into()),
                    values: o_vals,
                    actor: "human:owner".into(),
                    silent: false,
                },
                CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:guest1".into()),
                    values: g_vals,
                    actor: "human:owner".into(),
                    silent: false,
                },
            ],
        )
        .unwrap();
    let p_guest = mint("human:guest1", DeviceScope::Peer);
    let g_bad = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": p_guest.qr_code, "profile": { "display_name": "Guest" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(g_bad.status(), StatusCode::FORBIDDEN);
    let g_ok = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": p_guest.qr_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(g_ok.status(), StatusCode::OK);
    handle.shutdown().await.unwrap();

    // (2) Cloud bootstrap pairing preserves pre-existing profile fields and merges new ones.
    let (_cdir, cop, cdev) = setup_auth_and_store();
    let cbe: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let cstore = Store::from_backend(Arc::clone(&cbe));
    cstore
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("human:owner".into()),
                tags: vec!["actor".into(), "human".into()],
                owner: "human:owner".into(),
                body: json!({ "bio": "Keep me" }),
            }],
        )
        .unwrap();
    let cfg = StoreHttpConfig {
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
        ..Default::default()
    };
    let ch = spawn(
        StoreHttpServer::builder(Arc::clone(&cbe))
            .config(cfg)
            .auth_backend(cop)
            .device_auth(cdev.clone())
            .build()
            .unwrap(),
    )
    .await;
    let cbase = ch.base_url();
    let https_origin = cbase.replacen("http://", "https://", 1);
    let offer = cdev
        .start_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 600,
            label: Some("cloud".into()),
            base_url: Some(https_origin.clone()),
            instance_id: cdev.instance_id().to_string(),
            allow_add_device: false,
        })
        .unwrap();

    // Non-TLS cloud bootstrap still returns E_TLS_REQUIRED even when profile is invalid.
    let no_tls = http
        .post(format!("{cbase}/api/auth/pair/web"))
        .header(header::ORIGIN, &cbase)
        .json(&json!({
            "code": offer.token,
            "mode": "cloud_bootstrap",
            "profile": { "handle": "BAD" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_tls.status(), StatusCode::BAD_REQUEST);
    let no_tls_json: Value = no_tls.json().await.unwrap();
    assert_eq!(no_tls_json["code"], "E_TLS_REQUIRED");

    // Invalid profile over HTTPS fails 400 without burning the bootstrap offer.
    let cb_bad = http
        .post(format!("{cbase}/api/auth/pair/web"))
        .header("x-forwarded-proto", "https")
        .header(header::ORIGIN, &https_origin)
        .json(&json!({
            "code": offer.token,
            "mode": "cloud_bootstrap",
            "profile": { "handle": "BAD" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_bad.status(), StatusCode::BAD_REQUEST);

    // Valid profile over HTTPS persists atomically and preserves pre-existing `bio`.
    let cb_ok = http
        .post(format!("{cbase}/api/auth/pair/web"))
        .header("x-forwarded-proto", "https")
        .header(header::ORIGIN, &https_origin)
        .json(&json!({
            "code": offer.token,
            "mode": "cloud_bootstrap",
            "profile": { "display_name": "Cloud Owner", "handle": "cloud.o" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_ok.status(), StatusCode::OK, "{}", cb_ok.text().await.unwrap());
    let cn = read_node(cbe.as_ref(), "human:owner").unwrap();
    assert_eq!(cn.body["claimed_via"], "cloud_bootstrap");
    assert_eq!(cn.body["display_name"], "Cloud Owner");
    assert_eq!(cn.body["handle"], "cloud.o");
    assert_eq!(cn.body["bio"], "Keep me");
    ch.shutdown().await.unwrap();
}

mod multi_user_refresh {
    use super::*;
    use impromptu_store::orm::{ColSpec, ColType, RowData, SqlVal, TableSpec};
    use impromptu_store::{
        epoch_now_ms, CommitError, CommitMeta, CommitResult, Handle, Node, Precondition, StoreRead,
        StoreReadResult, StoreServerAuth, StoreSubscription, TableSchema,
    };
    use impromptu_store_http::{
        digest_cloud_bootstrap_token, CloudBootstrapInput, CloudBootstrapState, PairStartOutput,
        PushConfig, DEVICES_DB_FILENAME, PUSH_DB_FILENAME, STORE_UID_HEADER,
    };
    use std::collections::{BTreeMap, HashMap};
    use std::fs::OpenOptions;
    use std::path::Path;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::Mutex;

    const REVOCATION_TAGS: [&str; 4] =
        ["disabled", "status:suspended", "role:revoked", "rbac:denied"];
    const TEST_RELAY_URL: &str = "https://relay.example.com/push";

    #[derive(Clone)]
    enum NodeFault {
        Err(&'static str),
        Unexpected,
        Tombstone(Node),
    }

    #[derive(Clone, Default)]
    struct MemberPatch {
        role: Option<Option<SqlVal>>,
        status: Option<Option<SqlVal>>,
    }

    impl MemberPatch {
        fn apply(&self, row: &mut RowData) {
            if let Some(ref r) = self.role {
                match r {
                    Some(v) => {
                        row.columns.insert("role".into(), v.clone());
                    }
                    None => {
                        row.columns.remove("role");
                    }
                }
            }
            if let Some(ref s) = self.status {
                match s {
                    Some(v) => {
                        row.columns.insert("status".into(), v.clone());
                    }
                    None => {
                        row.columns.remove("status");
                    }
                }
            }
        }
    }

    #[derive(Default)]
    struct FaultState {
        node_faults: HashMap<String, NodeFault>,
        member_patches: HashMap<String, MemberPatch>,
        fail_member_get: Option<&'static str>,
        unexpected_member_get: bool,
        fail_member_query: Option<&'static str>,
        on_member_get: Option<Box<dyn FnOnce() + Send>>,
        on_member_get_each: Option<Arc<dyn Fn() + Send + Sync>>,
        fail_sync_meta: Option<&'static str>,
        sync_meta_threads: Option<Vec<std::thread::ThreadId>>,
        member_reads: usize,
    }

    struct FaultBackend {
        inner: MemoryBackend,
        faults: Mutex<FaultState>,
    }

    impl FaultBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                faults: Mutex::new(FaultState::default()),
            })
        }

        fn with_faults<R>(&self, f: impl FnOnce(&mut FaultState) -> R) -> R {
            f(&mut self.faults.lock().unwrap())
        }

        fn clear(&self) {
            *self.faults.lock().unwrap() = FaultState::default();
        }
    }

    impl StoreBackend for FaultBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }

        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(req, StoreRead::SyncMeta) {
                let mut st = self.faults.lock().unwrap();
                if let Some(ref mut ids) = st.sync_meta_threads {
                    ids.push(std::thread::current().id());
                }
                if let Some(msg) = st.fail_sync_meta {
                    return Err(msg.to_string());
                }
            }
            if let StoreRead::Node { ref id } = req {
                if let Some(fault) = self.faults.lock().unwrap().node_faults.get(id).cloned() {
                    return match fault {
                        NodeFault::Err(msg) => Err(msg.to_string()),
                        NodeFault::Unexpected => Ok(StoreReadResult::Nodes(Vec::new())),
                        NodeFault::Tombstone(node) => Ok(StoreReadResult::Node(Some(node))),
                    };
                }
            }
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            let mut hook = None;
            let mut each_hook = None;
            if spec.name == "store_members" {
                let mut st = self.faults.lock().unwrap();
                st.member_reads += 1;
                match &req {
                    StoreRead::TableGet { .. } => {
                        if let Some(msg) = st.fail_member_get {
                            return Err(msg.to_string());
                        }
                        if st.unexpected_member_get {
                            return Ok(Some(StoreReadResult::Nodes(Vec::new())));
                        }
                        hook = st.on_member_get.take();
                        each_hook = st.on_member_get_each.clone();
                    }
                    StoreRead::TableQuery { .. } => {
                        if let Some(msg) = st.fail_member_query {
                            return Err(msg.to_string());
                        }
                    }
                    _ => {}
                }
            }
            if let Some(f) = hook {
                f();
            }
            if let Some(f) = each_hook {
                f();
            }
            let mut res = self.inner.try_read_table_spec(spec, req)?;
            if spec.name == "store_members" {
                if let Some(StoreReadResult::TableRow(Some(ref mut row))) = res {
                    if let Some(SqlVal::Text(pk)) = row.columns.get("principal").cloned() {
                        if let Some(patch) = self.faults.lock().unwrap().member_patches.get(&pk) {
                            patch.apply(row);
                        }
                    }
                }
            }
            Ok(res)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn members_spec() -> TableSpec {
        TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: true,
        }
    }

    fn upsert_member(backend: &MemoryBackend, principal: &str, role: &str, status: &str) {
        backend.ensure_table_spec(&members_spec()).unwrap();
        let values = BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
        ]);
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values,
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn delete_member(backend: &MemoryBackend, principal: &str) {
        backend
            .commit(
                &[],
                &[CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn put_node(backend: &MemoryBackend, id: &str, tags: &[&str], body: Value) {
        backend
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: "store".into(),
                    body,
                }],
            )
            .unwrap();
    }

    fn delete_node(backend: &MemoryBackend, id: &str) {
        backend
            .commit(
                &[],
                &[CommitOp::DeleteNode {
                    id: id.into(),
                    actor: "store".into(),
                }],
            )
            .unwrap();
    }

    fn tombstone(id: &str, tags: &[&str], body: Value) -> Node {
        Node {
            id: id.into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: "store".into(),
            body,
            version: 2,
            updated_at: 1_700_000_000_000,
            deleted: true,
        }
    }

    fn issue_device(dev: &DeviceAuthStore, principal: &str, scope: DeviceScope) -> TokenPairOutput {
        dev.issue_direct_device_tokens(
            principal,
            scope,
            Some(principal),
            None,
            None,
            dev.instance_id(),
        )
        .expect("issue device")
    }

    fn is_revoked(dev: &DeviceAuthStore, device_id: &str) -> bool {
        dev.list_devices(None)
            .unwrap()
            .into_iter()
            .find(|d| d.device_id == device_id)
            .expect("device exists")
            .revoked_at_ms
            .is_some()
    }

    async fn post_refresh(http: &Client, base: &str, refresh_token: &str) -> reqwest::Response {
        http.post(format!("{base}/api/auth/token"))
            .json(&json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
            }))
            .send()
            .await
            .unwrap()
    }

    async fn assert_member_revoked(resp: reqwest::Response, ctx: &str) {
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"], "member_revoked", "{ctx}");
    }

    async fn assert_sanitized_500(resp: reqwest::Response, secret: &str, ctx: &str) {
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR, "{ctx}");
        let text = resp.text().await.unwrap();
        assert!(!text.contains(secret), "{ctx}: leaked error: {text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["error"], "internal server error", "{ctx}");
    }

    async fn spawn_refresh_server(
        fb: &Arc<FaultBackend>,
        dev: &DeviceAuthStore,
        _server_mu: bool,
        push: bool,
        grants: &[(&str, &str, AuthScope)],
    ) -> StoreHttpHandle {
        let auth = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
        for &(tok, principal, scope) in grants {
            auth.insert(tok, TokenGrant::bearer(Principal::parse(principal).unwrap(), scope))
                .unwrap();
        }
        let mut builder = StoreHttpServer::builder(Arc::clone(fb) as Arc<dyn StoreBackend>)
            .server_auth(StoreServerAuth::with_secret([0x33u8; 32], None))
            .auth_backend(auth)
            .device_auth(dev.clone());
        if push {
            builder = builder.push_config(PushConfig {
                enabled: true,
                allowed_relays: vec![TEST_RELAY_URL.into()],
                vapid_subject: None,
            });
        }
        spawn(builder.build().unwrap()).await
    }

    async fn put_push_sub(http: &Client, base: &str, tok: &str, sub_id: &str) {
        let resp = http
            .put(format!("{base}/api/push/subscriptions/{sub_id}"))
            .bearer_auth(tok)
            .json(&json!({
                "transport": "relay",
                "relay_url": TEST_RELAY_URL,
                "relay_token": format!("relay-tok-{sub_id}"),
                "route_id": format!("route-{sub_id}"),
                "mode": "wake",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED, "put push sub {sub_id}");
    }

    fn append_agent_push_sub(path: &Path, sub_id: &str, principal: &str, device_id: Option<&str>) {
        let mut db: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let subs = db["subscriptions"].as_array_mut().unwrap();
        let mut rec = subs[0].clone();
        rec["id"] = json!(sub_id);
        rec["principal"] = json!(principal);
        rec["route_id"] = json!(format!("route-{sub_id}"));
        match device_id {
            Some(did) => rec["device_id"] = json!(did),
            None => {
                rec.as_object_mut().unwrap().remove("device_id");
            }
        }
        subs.push(rec);
        std::fs::write(path, serde_json::to_vec(&db).unwrap()).unwrap();
    }

    fn push_sub_ids(path: &Path) -> Vec<String> {
        let db: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let mut ids: Vec<String> = db["subscriptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn device_refresh_unseeded_multi_user_and_tenancy_shapes() {
        let dir = TempDir::new().unwrap();
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let fb = FaultBackend::new();
        let handle = spawn_refresh_server(&fb, &dev, false, false, &[]).await;
        let base = handle.base_url();
        let http = client();

        // S = 0 (absent & deleted store:meta): human:owner refreshes 200; disabled alice is 403.
        let mut owner = issue_device(&dev, "human:owner", DeviceScope::Owner);
        let mut alice = issue_device(&dev, "human:alice", DeviceScope::Full);
        put_node(&fb.inner, "human:alice", &["disabled"], json!({}));
        let r = post_refresh(&http, &base, &owner.refresh_token).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        fb.with_faults(|st| {
            st.node_faults.insert(
                "store:meta".into(),
                NodeFault::Tombstone(tombstone(
                    "store:meta",
                    &["mode:multi-user"],
                    json!({ "tenancy": "multi_user", "profile": "SHARED" }),
                )),
            );
        });
        // ADR 0001: node revocation applies uniformly even at S = 0, while a tombstoned
        // store:meta still keeps unrevoked alice refreshing at 200.
        let r = post_refresh(&http, &base, &alice.refresh_token).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        delete_node(&fb.inner, "human:alice");
        alice = issue_device(&dev, "human:alice", DeviceScope::Full);
        let mut w1 = issue_device(&dev, "agent:alice--w1", DeviceScope::Peer);
        let r = post_refresh(&http, &base, &alice.refresh_token).await;
        assert_eq!(r.status(), StatusCode::OK);
        alice = r.json().await.unwrap();
        fb.clear();

        // Unseeded MultiUser across all store:meta shapes (including uppercase profile & tag):
        // human:alice and agent:alice--w1 refresh 200 unrevoked; human:owner gets 403 unrevoked.
        fb.inner.ensure_table_spec(&members_spec()).unwrap();
        let shapes: [(&str, &[&str], Value); 4] = [
            ("tenancy-str", &[], json!({ "tenancy": "multi_user" })),
            ("tenancy-mode", &[], json!({ "tenancy": { "mode": "multi_user" } })),
            ("profile-upper", &[], json!({ "profile": "SHARED" })),
            ("mode-tag", &["mode:multi-user"], json!({})),
        ];
        for (label, tags, body) in shapes {
            put_node(&fb.inner, "store:meta", tags, body);
            let ra = post_refresh(&http, &base, &alice.refresh_token).await;
            assert_eq!(ra.status(), StatusCode::OK, "unseeded {label} alice");
            alice = ra.json().await.unwrap();
            assert!(!is_revoked(&dev, &alice.device_id), "unseeded {label} alice revoked");

            let rw = post_refresh(&http, &base, &w1.refresh_token).await;
            assert_eq!(rw.status(), StatusCode::OK, "unseeded {label} w1");
            w1 = rw.json().await.unwrap();
            assert!(!is_revoked(&dev, &w1.device_id), "unseeded {label} w1 revoked");

            let ro = post_refresh(&http, &base, &owner.refresh_token).await;
            assert_eq!(ro.status(), StatusCode::FORBIDDEN, "unseeded {label} owner");
            assert!(!is_revoked(&dev, &owner.device_id), "unseeded {label} owner must stay unrevoked");
            // Issue a fresh owner token per shape so each shape also exercises initial rotation.
            owner = issue_device(&dev, "human:owner", DeviceScope::Owner);
        }

        // Populated MultiUser also rejects human:owner with 403 without revoking its device.
        upsert_member(&fb.inner, "human:alice", "owner", "active");
        let ro = post_refresh(&http, &base, &owner.refresh_token).await;
        assert_eq!(ro.status(), StatusCode::FORBIDDEN);
        assert!(!is_revoked(&dev, &owner.device_id));

        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn device_refresh_transient_errors_and_malformed_rows_return_500_without_revoking() {
        let dir = TempDir::new().unwrap();
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let fb = FaultBackend::new();
        upsert_member(&fb.inner, "human:alice", "member", "active");
        let handle = spawn_refresh_server(&fb, &dev, true, false, &[]).await;
        let base = handle.base_url();
        let http = client();

        let mut alice = issue_device(&dev, "human:alice", DeviceScope::Full);
        let mut team = issue_device(&dev, "agent:team", DeviceScope::Peer);
        let mut w1 = issue_device(&dev, "agent:alice--w1", DeviceScope::Peer);

        // Node read Err and unexpected variant return 500 without revoking, and retrying
        // the same refresh_token inside the 10 s grace window succeeds once cleared.
        for (label, fault) in [
            ("err", NodeFault::Err("SECRET_REFRESH_ERR")),
            ("unexpected", NodeFault::Unexpected),
        ] {
            for (target, who) in [
                ("human:alice", 0usize),
                ("agent:team", 1),
                ("agent:alice--w1", 2),
                ("human:alice", 2),
            ] {
                let pair = match who {
                    0 => &mut alice,
                    1 => &mut team,
                    _ => &mut w1,
                };
                fb.clear();
                fb.with_faults(|st| {
                    st.node_faults.insert(target.into(), fault.clone());
                });
                let ctx = format!("{label} {target} for {}", pair.principal);
                let bad = post_refresh(&http, &base, &pair.refresh_token).await;
                assert_sanitized_500(bad, "SECRET_REFRESH_ERR", &ctx).await;
                assert!(!is_revoked(&dev, &pair.device_id), "{ctx}: device was revoked");

                fb.clear();
                let retry = post_refresh(&http, &base, &pair.refresh_token).await;
                assert_eq!(retry.status(), StatusCode::OK, "{ctx}: grace retry failed");
                *pair = retry.json().await.unwrap();
            }
        }

        // Table read errors, unexpected TableGet variant, and malformed role/status (including
        // malformed role paired with revoked status) return 500 without revoking + grace retry.
        type Inject = Box<dyn FnOnce(&mut FaultState)>;
        let table_cases: Vec<(&str, Inject)> = vec![
            ("member-query-err", Box::new(|st| st.fail_member_query = Some("SECRET_REFRESH_ERR"))),
            ("member-get-err", Box::new(|st| st.fail_member_get = Some("SECRET_REFRESH_ERR"))),
            ("member-get-unexpected", Box::new(|st| st.unexpected_member_get = true)),
            (
                "missing-role",
                Box::new(|st| {
                    st.member_patches.insert(
                        "human:alice".into(),
                        MemberPatch { role: Some(None), status: None },
                    );
                }),
            ),
            (
                "non-text-role",
                Box::new(|st| {
                    st.member_patches.insert(
                        "human:alice".into(),
                        MemberPatch { role: Some(Some(SqlVal::Int(9))), status: None },
                    );
                }),
            ),
            (
                "unknown-role",
                Box::new(|st| {
                    st.member_patches.insert(
                        "human:alice".into(),
                        MemberPatch { role: Some(Some(SqlVal::Text("wizard".into()))), status: None },
                    );
                }),
            ),
            (
                "unknown-role-revoked-status",
                Box::new(|st| {
                    st.member_patches.insert(
                        "human:alice".into(),
                        MemberPatch {
                            role: Some(Some(SqlVal::Text("wizard".into()))),
                            status: Some(Some(SqlVal::Text("revoked".into()))),
                        },
                    );
                }),
            ),
            (
                "missing-status",
                Box::new(|st| {
                    st.member_patches.insert(
                        "human:alice".into(),
                        MemberPatch { role: None, status: Some(None) },
                    );
                }),
            ),
            (
                "non-text-status",
                Box::new(|st| {
                    st.member_patches.insert(
                        "human:alice".into(),
                        MemberPatch { role: None, status: Some(Some(SqlVal::Bool(true))) },
                    );
                }),
            ),
            (
                "unknown-status",
                Box::new(|st| {
                    st.member_patches.insert(
                        "human:alice".into(),
                        MemberPatch { role: None, status: Some(Some(SqlVal::Text("paused".into()))) },
                    );
                }),
            ),
        ];
        for (label, inject) in table_cases {
            fb.clear();
            fb.with_faults(inject);
            let bad = post_refresh(&http, &base, &alice.refresh_token).await;
            assert_sanitized_500(bad, "SECRET_REFRESH_ERR", label).await;
            assert!(!is_revoked(&dev, &alice.device_id), "{label}: device was revoked");

            fb.clear();
            let retry = post_refresh(&http, &base, &alice.refresh_token).await;
            assert_eq!(retry.status(), StatusCode::OK, "{label}: grace retry failed");
            alice = retry.json().await.unwrap();
        }

        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn device_refresh_four_tag_node_revocation_and_tombstones() {
        for populated in [false, true] {
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let fb = FaultBackend::new();
            if populated {
                upsert_member(&fb.inner, "human:alice", "member", "active");
            } else {
                put_node(&fb.inner, "store:meta", &[], json!({ "tenancy": { "mode": "multi_user" } }));
            }
            let handle = spawn_refresh_server(&fb, &dev, false, false, &[]).await;
            let base = handle.base_url();
            let http = client();

            for tag in REVOCATION_TAGS {
                for (principal, scope, target) in [
                    ("human:alice", DeviceScope::Full, "human:alice"),
                    ("agent:team", DeviceScope::Peer, "agent:team"),
                    ("agent:alice--w1", DeviceScope::Peer, "agent:alice--w1"),
                    ("agent:alice--w1", DeviceScope::Peer, "human:alice"),
                ] {
                    let pair = issue_device(&dev, principal, scope);
                    put_node(&fb.inner, target, &[tag], json!({}));
                    let ctx = format!("pop={populated} {principal} via {target} tag={tag}");
                    assert_member_revoked(
                        post_refresh(&http, &base, &pair.refresh_token).await,
                        &ctx,
                    )
                    .await;
                    assert!(is_revoked(&dev, &pair.device_id), "{ctx}: expected device revoked");
                    delete_node(&fb.inner, target);
                }
            }

            // Deleted agent:* tombstones revoke; deleted human:* tombstone is treated as absent.
            for agent in ["agent:team", "agent:alice--w1"] {
                let pair = issue_device(&dev, agent, DeviceScope::Peer);
                fb.with_faults(|st| {
                    st.node_faults
                        .insert(agent.into(), NodeFault::Tombstone(tombstone(agent, &[], json!({}))));
                });
                let ctx = format!("pop={populated} tombstone {agent}");
                assert_member_revoked(post_refresh(&http, &base, &pair.refresh_token).await, &ctx)
                    .await;
                assert!(is_revoked(&dev, &pair.device_id), "{ctx}");
                fb.clear();
            }

            fb.with_faults(|st| {
                st.node_faults.insert(
                    "human:alice".into(),
                    NodeFault::Tombstone(tombstone("human:alice", &REVOCATION_TAGS, json!({}))),
                );
            });
            for (principal, scope) in [
                ("human:alice", DeviceScope::Full),
                ("agent:alice--w1", DeviceScope::Peer),
            ] {
                let pair = issue_device(&dev, principal, scope);
                let resp = post_refresh(&http, &base, &pair.refresh_token).await;
                assert_eq!(resp.status(), StatusCode::OK, "pop={populated} human tomb {principal}");
                assert!(!is_revoked(&dev, &pair.device_id));
            }

            handle.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn device_refresh_revocation_prunes_push_and_propagates_revoke_error() {
        let dir = TempDir::new().unwrap();
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let push_db = dir.path().join(PUSH_DB_FILENAME);
        let devices_db = dir.path().join(DEVICES_DB_FILENAME);
        let fb = FaultBackend::new();
        for (p, role) in [
            ("human:founder", "owner"),
            ("human:alice", "member"),
            ("human:bob", "member"),
            ("human:carol", "member"),
            ("human:dana", "member"),
            ("human:frank", "member"),
        ] {
            upsert_member(&fb.inner, p, role, "active");
        }
        let grants = [
            ("tok-founder", "human:founder", AuthScope::Owner),
            ("tok-alice", "human:alice", AuthScope::Peer),
            ("tok-bob", "human:bob", AuthScope::Peer),
            ("tok-carol", "human:carol", AuthScope::Peer),
            ("tok-dana", "human:dana", AuthScope::Peer),
            ("tok-frank", "human:frank", AuthScope::Peer),
        ];
        let handle = spawn_refresh_server(&fb, &dev, true, true, &grants).await;
        let base = handle.base_url();
        let http = client();

        let founder = issue_device(&dev, "human:founder", DeviceScope::Owner);
        let alice = issue_device(&dev, "human:alice", DeviceScope::Full);
        let w1 = issue_device(&dev, "agent:alice--w1", DeviceScope::Peer);
        let w2 = issue_device(&dev, "agent:alice--w2", DeviceScope::Peer);
        let bob = issue_device(&dev, "human:bob", DeviceScope::Peer);
        let carol = issue_device(&dev, "human:carol", DeviceScope::Peer);
        let dana = issue_device(&dev, "human:dana", DeviceScope::Peer);
        let frank = issue_device(&dev, "human:frank", DeviceScope::Peer);

        for (name, bearer, dev_pair) in [
            ("founder", "tok-founder", &founder),
            ("alice", "tok-alice", &alice),
            ("bob", "tok-bob", &bob),
            ("carol", "tok-carol", &carol),
            ("dana", "tok-dana", &dana),
            ("frank", "tok-frank", &frank),
        ] {
            put_push_sub(&http, &base, bearer, &format!("{name}-none")).await;
            put_push_sub(&http, &base, &dev_pair.access_token, &format!("{name}-dev")).await;
        }
        // HTTP push subscription upsert requires a human caller; seed owned-agent records
        // directly in push_subscriptions.db to verify namespace pruning and isolation.
        append_agent_push_sub(&push_db, "w1-none", "agent:alice--w1", None);
        append_agent_push_sub(&push_db, "w1-dev", "agent:alice--w1", Some(&w1.device_id));
        append_agent_push_sub(&push_db, "w2-none", "agent:alice--w2", None);
        append_agent_push_sub(&push_db, "w2-dev", "agent:alice--w2", Some(&w2.device_id));

        // 1. Revoking only agent:alice--w1 leaves human:alice and agent:alice--w2 intact.
        put_node(&fb.inner, "agent:alice--w1", &["rbac:denied"], json!({}));
        assert_member_revoked(post_refresh(&http, &base, &w1.refresh_token).await, "w1").await;
        assert!(is_revoked(&dev, &w1.device_id));
        assert!(!is_revoked(&dev, &alice.device_id));
        assert!(!is_revoked(&dev, &w2.device_id));
        let ids = push_sub_ids(&push_db);
        assert!(!ids.iter().any(|i| i == "w1-none" || i == "w1-dev"));
        for keep in ["alice-none", "alice-dev", "w2-none", "w2-dev", "founder-none", "founder-dev"] {
            assert!(ids.iter().any(|i| i == keep), "missing {keep} in {ids:?}");
        }

        // 2. Suspending human:alice cascades device revocation and push pruning to agent:alice--*.
        upsert_member(&fb.inner, "human:alice", "member", "suspended");
        assert_member_revoked(post_refresh(&http, &base, &alice.refresh_token).await, "alice").await;
        assert!(is_revoked(&dev, &alice.device_id));
        assert!(is_revoked(&dev, &w2.device_id));
        assert!(!is_revoked(&dev, &founder.device_id));
        let ids = push_sub_ids(&push_db);
        for gone in ["alice-none", "alice-dev", "w2-none", "w2-dev"] {
            assert!(!ids.iter().any(|i| i == gone), "stale {gone} in {ids:?}");
        }

        // 3. Revoked status, unlisted (when has_members), and revoked human node all prune push.
        upsert_member(&fb.inner, "human:bob", "member", "revoked");
        assert_member_revoked(post_refresh(&http, &base, &bob.refresh_token).await, "bob").await;
        assert!(is_revoked(&dev, &bob.device_id));

        delete_member(&fb.inner, "human:carol");
        assert_member_revoked(post_refresh(&http, &base, &carol.refresh_token).await, "carol").await;
        assert!(is_revoked(&dev, &carol.device_id));

        put_node(&fb.inner, "human:dana", &["disabled"], json!({}));
        assert_member_revoked(post_refresh(&http, &base, &dana.refresh_token).await, "dana").await;
        assert!(is_revoked(&dev, &dana.device_id));

        assert_eq!(
            push_sub_ids(&push_db),
            vec!["founder-dev", "founder-none", "frank-dev", "frank-none"]
        );

        // 4. revoke_devices_for_principal failure still prunes push and returns sanitized 500.
        upsert_member(&fb.inner, "human:frank", "member", "revoked");
        fb.with_faults(|st| {
            st.on_member_get = Some(Box::new(move || {
                std::fs::write(&devices_db, b"not-valid-json").unwrap();
            }));
        });
        let frank_resp = post_refresh(&http, &base, &frank.refresh_token).await;
        assert_sanitized_500(frank_resp, "not-valid-json", "frank revoke error").await;
        assert_eq!(push_sub_ids(&push_db), vec!["founder-dev", "founder-none"]);

        handle.shutdown().await.unwrap();
    }

    fn device_db_snapshot(path: &Path, device_id: &str) -> (Vec<u8>, Value, Value, Value) {
        let bytes = std::fs::read(path).unwrap();
        let db: Value = serde_json::from_slice(&bytes).unwrap();
        let dev = db["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["device_id"] == device_id)
            .expect("device in devices.db");
        let access: Vec<Value> = db["access_tokens"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["device_id"] == device_id)
            .cloned()
            .collect();
        (
            bytes,
            dev["refresh_token_hash"].clone(),
            dev["retired_refresh_tokens"].clone(),
            Value::Array(access),
        )
    }

    fn assert_device_db_unchanged(
        path: &Path,
        device_id: &str,
        before: &(Vec<u8>, Value, Value, Value),
        ctx: &str,
    ) {
        let after = device_db_snapshot(path, device_id);
        assert_eq!(after.1, before.1, "{ctx}: refresh_token_hash changed");
        assert_eq!(after.2, before.2, "{ctx}: retired_refresh_tokens changed");
        assert_eq!(after.3, before.3, "{ctx}: access_tokens changed");
        assert_eq!(after.0, before.0, "{ctx}: devices.db bytes changed");
    }

    fn mutate_device_in_db(path: &Path, device_id: &str, edit: impl FnOnce(&mut Value)) {
        let mut db: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let dev = db["devices"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|d| d["device_id"] == device_id)
            .expect("device in devices.db");
        edit(dev);
        std::fs::write(path, serde_json::to_vec(&db).unwrap()).unwrap();
    }

    fn live_store_uid(fb: &FaultBackend) -> String {
        match fb.inner.read(StoreRead::SyncMeta).unwrap() {
            StoreReadResult::SyncMeta(meta) => meta.store_uid,
            other => panic!("expected SyncMeta, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn device_refresh_validates_before_rotation_and_recovers_after_500_or_403() {
        let dir = TempDir::new().unwrap();
        let devices_db = dir.path().join(DEVICES_DB_FILENAME);
        let push_db = dir.path().join(PUSH_DB_FILENAME);
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let fb = FaultBackend::new();
        upsert_member(&fb.inner, "human:founder", "owner", "active");
        upsert_member(&fb.inner, "human:alice", "member", "active");
        upsert_member(&fb.inner, "human:bob", "member", "revoked");
        let handle = spawn_refresh_server(
            &fb,
            &dev,
            true,
            true,
            &[("tok-alice", "human:alice", AuthScope::Peer)],
        )
        .await;
        let base = handle.base_url();
        let http = client();
        let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));

        // 1. Transient 500s (incl. unknown status and !active_member + node-read Err) leave
        //    refresh_token_hash, retired_refresh_tokens, access_tokens, and devices.db untouched;
        //    prior access_token stays valid, and retrying past the 10 s grace window or on a
        //    reloaded DeviceAuthStore succeeds without triggering refresh_token_reuse.
        let mut alice = issue_device(&dev, "human:alice", DeviceScope::Full);
        for case in [
            "node-err",
            "node-unexpected",
            "member-get-err",
            "member-query-err",
            "unknown-status",
            "suspended-plus-node-err",
            "revoked-plus-node-err",
            "removed-plus-node-err",
        ] {
            fb.clear();
            upsert_member(&fb.inner, "human:alice", "member", "active");
            let before = device_db_snapshot(&devices_db, &alice.device_id);
            match case {
                "node-err" => fb.with_faults(|st| {
                    st.node_faults
                        .insert("human:alice".into(), NodeFault::Err("SECRET_PRE_ROT"));
                }),
                "node-unexpected" => fb.with_faults(|st| {
                    st.node_faults
                        .insert("human:alice".into(), NodeFault::Unexpected);
                }),
                "meta-err" => fb.with_faults(|st| {
                    st.node_faults
                        .insert("store:meta".into(), NodeFault::Err("SECRET_PRE_ROT"));
                }),
                "member-get-err" => fb.with_faults(|st| st.fail_member_get = Some("SECRET_PRE_ROT")),
                "member-query-err" => {
                    fb.with_faults(|st| st.fail_member_query = Some("SECRET_PRE_ROT"));
                }
                "unknown-status" => fb.with_faults(|st| {
                    st.member_patches.insert(
                        "human:alice".into(),
                        MemberPatch {
                            role: None,
                            status: Some(Some(SqlVal::Text("paused".into()))),
                        },
                    );
                }),
                "suspended-plus-node-err" => {
                    upsert_member(&fb.inner, "human:alice", "member", "suspended");
                    fb.with_faults(|st| {
                        st.node_faults
                            .insert("human:alice".into(), NodeFault::Err("SECRET_PRE_ROT"));
                    });
                }
                "revoked-plus-node-err" => {
                    upsert_member(&fb.inner, "human:alice", "member", "revoked");
                    fb.with_faults(|st| {
                        st.node_faults
                            .insert("human:alice".into(), NodeFault::Err("SECRET_PRE_ROT"));
                    });
                }
                "removed-plus-node-err" => {
                    delete_member(&fb.inner, "human:alice");
                    fb.with_faults(|st| {
                        st.node_faults
                            .insert("human:alice".into(), NodeFault::Err("SECRET_PRE_ROT"));
                    });
                }
                _ => unreachable!(),
            }
            let bad = post_refresh(&http, &base, &alice.refresh_token).await;
            assert_sanitized_500(bad, "SECRET_PRE_ROT", case).await;
            assert_device_db_unchanged(&devices_db, &alice.device_id, &before, case);
            assert!(!is_revoked(&dev, &alice.device_id), "{case}: revoked");
        }
        // Notice 9 consecutive 500s also did not trigger the 4-failure auth backoff.
        fb.clear();
        upsert_member(&fb.inner, "human:alice", "member", "active");
        let old_acc_status = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&alice.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(old_acc_status.status(), StatusCode::OK, "prior access_token dropped");

        // Retry past the 10 s grace window on a reloaded DeviceAuthStore (empty grace_cache).
        let reloaded = DeviceAuthStore::open(dir.path()).unwrap();
        let future_ms = epoch_now_ms() + REFRESH_GRACE_WINDOW_MS + 5_000;
        alice = reloaded
            .refresh_token_at(&alice.refresh_token, ip, reloaded.instance_id(), future_ms)
            .expect("retry past grace window on reloaded store");
        assert!(!is_revoked(&reloaded, &alice.device_id));

        // 2. Existing grace_cache entry survives a 500 on p2 and on grace replay of p1,
        //    and grace replay of p1 still enforces membership revocation + push pruning.
        let p1 = issue_device(&dev, "human:alice", DeviceScope::Full);
        put_push_sub(&http, &base, &p1.access_token, "alice-grace-dev").await;
        put_push_sub(&http, &base, "tok-alice", "alice-grace-none").await;
        let p2: TokenPairOutput = post_refresh(&http, &base, &p1.refresh_token)
            .await
            .json()
            .await
            .unwrap();
        let snap_p2 = device_db_snapshot(&devices_db, &p1.device_id);
        fb.with_faults(|st| {
            st.node_faults
                .insert("human:alice".into(), NodeFault::Err("SECRET_GRACE"));
        });
        assert_sanitized_500(
            post_refresh(&http, &base, &p2.refresh_token).await,
            "SECRET_GRACE",
            "p2 500",
        )
        .await;
        assert_device_db_unchanged(&devices_db, &p1.device_id, &snap_p2, "p2 500");
        assert_sanitized_500(
            post_refresh(&http, &base, &p1.refresh_token).await,
            "SECRET_GRACE",
            "p1 grace 500",
        )
        .await;
        assert_device_db_unchanged(&devices_db, &p1.device_id, &snap_p2, "p1 grace 500");
        fb.clear();
        let replay_ok = post_refresh(&http, &base, &p1.refresh_token).await;
        assert_eq!(replay_ok.status(), StatusCode::OK, "p1 grace entry preserved");
        let p2_again: TokenPairOutput = replay_ok.json().await.unwrap();
        assert_eq!(p2_again.refresh_token, p2.refresh_token);
        assert_eq!(p2_again.access_token, p2.access_token);

        upsert_member(&fb.inner, "human:alice", "member", "suspended");
        assert_member_revoked(
            post_refresh(&http, &base, &p1.refresh_token).await,
            "p1 grace replay while suspended",
        )
        .await;
        assert!(is_revoked(&dev, &p1.device_id));
        assert!(push_sub_ids(&push_db).is_empty());
        upsert_member(&fb.inner, "human:alice", "member", "active");

        // 3. Raw unnormalized revocation tags revoke on device refresh; deleted tombstone stays 200.
        let raw_tags = [" DISABLED ", "Role:Revoked", "STATUS:SUSPENDED", " rbac:denied "];
        for raw in raw_tags {
            let pair = issue_device(&dev, "human:alice", DeviceScope::Full);
            fb.with_faults(|st| {
                st.node_faults.insert(
                    "human:alice".into(),
                    NodeFault::Tombstone(Node {
                        id: "human:alice".into(),
                        tags: vec![raw.into()],
                        owner: "store".into(),
                        body: json!({}),
                        version: 1,
                        updated_at: 1,
                        deleted: false,
                    }),
                );
            });
            assert_member_revoked(
                post_refresh(&http, &base, &pair.refresh_token).await,
                &format!("raw tag {raw:?}"),
            )
            .await;
            assert!(is_revoked(&dev, &pair.device_id));
            fb.clear();
        }
        let tomb_pair = issue_device(&dev, "human:alice", DeviceScope::Full);
        fb.with_faults(|st| {
            st.node_faults.insert(
                "human:alice".into(),
                NodeFault::Tombstone(tombstone("human:alice", &raw_tags, json!({}))),
            );
        });
        assert_eq!(
            post_refresh(&http, &base, &tomb_pair.refresh_token).await.status(),
            StatusCode::OK
        );
        fb.clear();

        // 4. Deadlock safety: StoreBackend I/O runs without holding DeviceAuthStore's mutex or flock.
        let lock_pair = issue_device(&dev, "human:alice", DeviceScope::Full);
        let dev_in_hook = dev.clone();
        fb.with_faults(|st| {
            st.on_member_get = Some(Box::new(move || {
                let _ = dev_in_hook.list_devices(None).expect("list_devices without deadlock");
                let _ = issue_device(&dev_in_hook, "human:founder", DeviceScope::Owner);
            }));
        });
        let lock_resp = tokio::time::timeout(
            Duration::from_secs(5),
            post_refresh(&http, &base, &lock_pair.refresh_token),
        )
        .await
        .expect("refresh must not deadlock during StoreBackend read");
        assert_eq!(lock_resp.status(), StatusCode::OK);

        // 5. Concurrent principal change during StoreBackend check is re-checked before rotation.
        let swap_owner = issue_device(&dev, "human:alice", DeviceScope::Full);
        let swap_owner_before = device_db_snapshot(&devices_db, &swap_owner.device_id);
        let db_for_swap = devices_db.clone();
        let did_for_swap = swap_owner.device_id.clone();
        fb.with_faults(|st| {
            st.on_member_get = Some(Box::new(move || {
                mutate_device_in_db(&db_for_swap, &did_for_swap, |d| {
                    d["principal"] = json!("human:owner");
                });
            }));
        });
        let swap_resp = post_refresh(&http, &base, &swap_owner.refresh_token).await;
        assert_eq!(swap_resp.status(), StatusCode::FORBIDDEN);
        let swap_owner_after = device_db_snapshot(&devices_db, &swap_owner.device_id);
        assert_eq!(swap_owner_after.1, swap_owner_before.1, "swap to owner rotated hash");
        assert_eq!(swap_owner_after.2, swap_owner_before.2, "swap to owner retired hash");
        assert_eq!(swap_owner_after.3, swap_owner_before.3, "swap to owner changed access");
        assert!(!is_revoked(&dev, &swap_owner.device_id));

        let swap_bob = issue_device(&dev, "human:alice", DeviceScope::Full);
        let db_for_bob = devices_db.clone();
        let did_for_bob = swap_bob.device_id.clone();
        fb.with_faults(|st| {
            st.on_member_get = Some(Box::new(move || {
                mutate_device_in_db(&db_for_bob, &did_for_bob, |d| {
                    d["principal"] = json!("human:bob");
                });
            }));
        });
        assert_member_revoked(
            post_refresh(&http, &base, &swap_bob.refresh_token).await,
            "swap to revoked bob",
        )
        .await;
        assert!(is_revoked(&dev, &swap_bob.device_id));

        // 6. Expired 401, revoked 401, and post-grace refresh_token_reuse run before Store reads.
        let exp_pair = issue_device(&dev, "human:alice", DeviceScope::Full);
        mutate_device_in_db(&devices_db, &exp_pair.device_id, |d| {
            d["refresh_expires_at_ms"] = json!(1);
        });
        let rev_pair = issue_device(&dev, "human:alice", DeviceScope::Full);
        mutate_device_in_db(&devices_db, &rev_pair.device_id, |d| {
            d["revoked_at_ms"] = json!(1);
            d["revoke_reason"] = json!("manual");
        });
        let reuse_pair = issue_device(&dev, "human:alice", DeviceScope::Full);
        let past_ms = epoch_now_ms() - REFRESH_GRACE_WINDOW_MS - 2_000;
        let reuse_next = dev
            .refresh_token_at(&reuse_pair.refresh_token, ip, dev.instance_id(), past_ms)
            .unwrap();
        // The client used the new pair, so a later replay of the old token is reuse.
        assert!(dev
            .authenticate(&AuthCredential::Bearer(reuse_next.access_token.clone().into()))
            .await
            .is_ok());
        // Lost response: the new pair was never used, so a late HTTP retry recovers.
        let lost_pair = issue_device(&dev, "human:alice", DeviceScope::Full);
        dev.refresh_token_at(&lost_pair.refresh_token, ip, dev.instance_id(), past_ms)
            .unwrap();
        let lost_resp = post_refresh(&http, &base, &lost_pair.refresh_token).await;
        assert_eq!(lost_resp.status(), StatusCode::OK);
        assert!(!is_revoked(&dev, &lost_pair.device_id));

        fb.with_faults(|st| {
            st.fail_member_get = Some("MUST_NOT_READ");
            st.member_reads = 0;
        });
        let exp_resp = post_refresh(&http, &base, &exp_pair.refresh_token).await;
        assert_eq!(exp_resp.status(), StatusCode::UNAUTHORIZED);
        let exp_body: Value = exp_resp.json().await.unwrap();
        assert_eq!(exp_body["error"], "refresh token expired");

        let rev_resp = post_refresh(&http, &base, &rev_pair.refresh_token).await;
        assert_eq!(rev_resp.status(), StatusCode::UNAUTHORIZED);

        let reuse_resp = post_refresh(&http, &base, &reuse_pair.refresh_token).await;
        assert_eq!(reuse_resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(fb.with_faults(|st| st.member_reads), 0);
        let reuse_summary = dev
            .list_devices(None)
            .unwrap()
            .into_iter()
            .find(|d| d.device_id == reuse_pair.device_id)
            .unwrap();
        assert!(reuse_summary.revoked_at_ms.is_some());
        assert_eq!(reuse_summary.revoke_reason.as_deref(), Some("refresh_token_reuse"));
        assert!(matches!(
            dev.refresh_token_at(&reuse_next.refresh_token, ip, dev.instance_id(), epoch_now_ms()),
            Err(DeviceAuthError::Unauthorized(_))
        ));

        // 7. Invalid MultiUser principal (403) does not rotate active token or clear grace_cache;
        //    retrying on a reloaded server after returning to SingleUser succeeds.
        handle.shutdown().await.unwrap();
        let owner_dir = TempDir::new().unwrap();
        let owner_db = owner_dir.path().join(DEVICES_DB_FILENAME);
        let owner_dev = DeviceAuthStore::open(owner_dir.path()).unwrap();
        let owner_fb = FaultBackend::new();
        impromptu_store::seed_store_owner(&owner_fb.inner, "human:owner").unwrap();
        let owner_handle = spawn_refresh_server(&owner_fb, &owner_dev, false, false, &[]).await;
        let owner_base = owner_handle.base_url();
        let o1 = issue_device(&owner_dev, "human:owner", DeviceScope::Owner);
        let o2: TokenPairOutput = post_refresh(&http, &owner_base, &o1.refresh_token)
            .await
            .json()
            .await
            .unwrap();
        let o_snap = device_db_snapshot(&owner_db, &o1.device_id);
        owner_fb.inner.commit(&[], &[CommitOp::TableDelete { table: "store_members".into(), pk: SqlVal::Text("human:owner".into()), actor: "store".into(), silent: false }]).unwrap();
        assert_eq!(
            post_refresh(&http, &owner_base, &o2.refresh_token).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_device_db_unchanged(&owner_db, &o1.device_id, &o_snap, "owner active 403");
        assert_eq!(
            post_refresh(&http, &owner_base, &o1.refresh_token).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_device_db_unchanged(&owner_db, &o1.device_id, &o_snap, "owner grace 403");
        impromptu_store::seed_store_owner(&owner_fb.inner, "human:owner").unwrap();
        let o_grace: TokenPairOutput = post_refresh(&http, &owner_base, &o1.refresh_token)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(o_grace.refresh_token, o2.refresh_token);
        owner_handle.shutdown().await.unwrap();

        let owner_reloaded = DeviceAuthStore::open(owner_dir.path()).unwrap();
        let o3 = owner_reloaded
            .refresh_token_at(
                &o2.refresh_token,
                ip,
                owner_reloaded.instance_id(),
                epoch_now_ms() + REFRESH_GRACE_WINDOW_MS + 5_000,
            )
            .expect("owner retry past grace window on reloaded store");
        assert_ne!(o3.refresh_token, o2.refresh_token);

        // 8. Rate limiting: each valid refresh consumes exactly 1 of 60/min (no double-counting),
        //    and 4 invalid tokens trigger 429 backoff on the 5th.
        let rl_dir = TempDir::new().unwrap();
        let rl_dev = DeviceAuthStore::open(rl_dir.path()).unwrap();
        let rl_fb = FaultBackend::new();
        upsert_member(&rl_fb.inner, "human:owner", "owner", "active");
        let rl_handle = spawn_refresh_server(&rl_fb, &rl_dev, false, false, &[]).await;
        let rl_base = rl_handle.base_url();
        let mut rl_tok = issue_device(&rl_dev, "human:owner", DeviceScope::Owner).refresh_token;
        for i in 1..=60 {
            let r = post_refresh(&http, &rl_base, &rl_tok).await;
            assert_eq!(r.status(), StatusCode::OK, "refresh #{i} should fit in 60/min");
            let next: TokenPairOutput = r.json().await.unwrap();
            rl_tok = next.refresh_token;
        }
        let r61 = post_refresh(&http, &rl_base, &rl_tok).await;
        assert_eq!(r61.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(r61.headers().contains_key(header::RETRY_AFTER));
        rl_handle.shutdown().await.unwrap();

        let bf_dir = TempDir::new().unwrap();
        let bf_dev = DeviceAuthStore::open(bf_dir.path()).unwrap();
        let bf_fb = FaultBackend::new();
        let bf_handle = spawn_refresh_server(&bf_fb, &bf_dev, true, false, &[]).await;
        let bf_base = bf_handle.base_url();
        bf_fb.with_faults(|st| st.member_reads = 0);
        for i in 1..=4 {
            let r = post_refresh(&http, &bf_base, "not-a-valid-token").await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "bad #{i}");
        }
        let r5 = post_refresh(&http, &bf_base, "not-a-valid-token").await;
        assert_eq!(r5.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(bf_fb.with_faults(|st| st.member_reads), 0);
        bf_handle.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn post_token_runs_sync_meta_in_blocking_pool_and_preserves_uid_precedence() {
        let rt_thread = std::thread::current().id();
        let http = client();
        let wrong_uid = "ffffffffffffffffffffffffffffffff";

        let assert_blocking_sync_meta = |fb: &FaultBackend, ctx: &str| {
            let threads = fb.with_faults(|st| st.sync_meta_threads.take().unwrap_or_default());
            assert!(!threads.is_empty(), "{ctx}: expected sync_meta read");
            assert!(
                !threads.contains(&rt_thread),
                "{ctx}: sync_meta ran on async runtime thread"
            );
        };

        // Device auth disabled: 400 (grant_type) -> 500 (sync_meta) -> 403 (uid) -> 404 (disabled).
        let fb_off = FaultBackend::new();
        let uid_off = live_store_uid(&fb_off);
        let auth_off = Arc::new(DigestTokenAuthBackend::new("inst_uid_off"));
        let srv_off = StoreHttpServer::builder(Arc::clone(&fb_off) as Arc<dyn StoreBackend>)
            .auth_backend(auth_off)
            .sse_catchup_poll_interval(Duration::from_secs(60))
            .build()
            .unwrap();
        let h_off = spawn(srv_off).await;
        let base_off = h_off.base_url();

        fb_off.with_faults(|st| st.fail_sync_meta = Some("SECRET_SYNC_META"));
        let bad_gt = http
            .post(format!("{base_off}/api/auth/token"))
            .header(STORE_UID_HEADER, wrong_uid)
            .json(&json!({ "grant_type": "password", "refresh_token": "tok" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_gt.status(), StatusCode::BAD_REQUEST);

        for tok in ["opaque-tok", "impr1.bad"] {
            fb_off.with_faults(|st| {
                st.fail_sync_meta = Some("SECRET_SYNC_META");
                st.sync_meta_threads = Some(Vec::new());
            });
            let r = http
                .post(format!("{base_off}/api/auth/token"))
                .header(STORE_UID_HEADER, wrong_uid)
                .json(&json!({ "grant_type": "refresh_token", "refresh_token": tok }))
                .send()
                .await
                .unwrap();
            assert_sanitized_500(r, "SECRET_SYNC_META", &format!("off sync_meta {tok}")).await;
            assert_blocking_sync_meta(&fb_off, &format!("off sync_meta {tok}"));
        }
        fb_off.clear();

        for tok in ["opaque-tok", "impr1.bad"] {
            fb_off.with_faults(|st| st.sync_meta_threads = Some(Vec::new()));
            let r = http
                .post(format!("{base_off}/api/auth/token"))
                .header(STORE_UID_HEADER, wrong_uid)
                .json(&json!({ "grant_type": "refresh_token", "refresh_token": tok }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "off wrong uid {tok}");
            assert_blocking_sync_meta(&fb_off, &format!("off wrong uid {tok}"));
        }

        fb_off.with_faults(|st| st.sync_meta_threads = Some(Vec::new()));
        let dup = http
            .post(format!("{base_off}/api/auth/token"))
            .header(STORE_UID_HEADER, &uid_off)
            .header(STORE_UID_HEADER, &uid_off)
            .json(&json!({ "grant_type": "refresh_token", "refresh_token": "opaque-tok" }))
            .send()
            .await
            .unwrap();
        assert_eq!(dup.status(), StatusCode::FORBIDDEN);
        assert_blocking_sync_meta(&fb_off, "off dup uid");

        fb_off.with_faults(|st| st.sync_meta_threads = Some(Vec::new()));
        let not_found = http
            .post(format!("{base_off}/api/auth/token"))
            .header(STORE_UID_HEADER, &uid_off)
            .json(&json!({ "grant_type": "refresh_token", "refresh_token": "opaque-tok" }))
            .send()
            .await
            .unwrap();
        assert_eq!(not_found.status(), StatusCode::NOT_FOUND);
        assert_blocking_sync_meta(&fb_off, "off matching uid");

        fb_off.with_faults(|st| st.sync_meta_threads = Some(Vec::new()));
        let bad_scoped = http
            .post(format!("{base_off}/api/auth/token"))
            .header(STORE_UID_HEADER, &uid_off)
            .json(&json!({ "grant_type": "refresh_token", "refresh_token": "impr1.bad" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_scoped.status(), StatusCode::UNAUTHORIZED);
        assert_blocking_sync_meta(&fb_off, "off scoped matching uid");
        h_off.shutdown().await.unwrap();

        // Device auth enabled: wrong uid returns 403 before rotating or authenticating.
        let dir = TempDir::new().unwrap();
        let devices_db = dir.path().join(DEVICES_DB_FILENAME);
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let fb_on = FaultBackend::new();
        let uid_on = live_store_uid(&fb_on);
        let srv_on = StoreHttpServer::builder(Arc::clone(&fb_on) as Arc<dyn StoreBackend>)
            .device_auth(dev.clone())
            .sse_catchup_poll_interval(Duration::from_secs(60))
            .build()
            .unwrap();
        let h_on = spawn(srv_on).await;
        let base_on = h_on.base_url();
        let pair = issue_device(&dev, "human:owner", DeviceScope::Owner);
        let before = device_db_snapshot(&devices_db, &pair.device_id);

        fb_on.with_faults(|st| st.sync_meta_threads = Some(Vec::new()));
        let mismatch = http
            .post(format!("{base_on}/api/auth/token"))
            .header(STORE_UID_HEADER, wrong_uid)
            .json(&json!({ "grant_type": "refresh_token", "refresh_token": pair.refresh_token }))
            .send()
            .await
            .unwrap();
        assert_eq!(mismatch.status(), StatusCode::FORBIDDEN);
        assert_device_db_unchanged(&devices_db, &pair.device_id, &before, "on wrong uid");
        assert_blocking_sync_meta(&fb_on, "on wrong uid");

        impromptu_store::seed_store_owner(&fb_on.inner, "human:owner").unwrap();
        fb_on.with_faults(|st| st.sync_meta_threads = Some(Vec::new()));
        let ok = http
            .post(format!("{base_on}/api/auth/token"))
            .header(STORE_UID_HEADER, &uid_on)
            .json(&json!({ "grant_type": "refresh_token", "refresh_token": pair.refresh_token }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert_blocking_sync_meta(&fb_on, "on matching uid");
        h_on.shutdown().await.unwrap();
    }

    const PAIR_ENDPOINTS: [&str; 2] = ["/api/auth/pair/exchange", "/api/auth/pair/web"];

    fn mint_pairing(dev: &DeviceAuthStore, principal: &str, scope: DeviceScope) -> PairStartOutput {
        dev.start_pairing(PairStartInput {
            principal: principal.into(),
            scope,
            label: Some(principal.into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: dev.instance_id().into(),
        })
        .expect("start pairing")
    }

    fn mint_pairing_at(
        dev: &DeviceAuthStore,
        principal: &str,
        scope: DeviceScope,
        now_ms: i64,
    ) -> PairStartOutput {
        dev.start_pairing_at(
            PairStartInput {
                principal: principal.into(),
                scope,
                label: Some(principal.into()),
                ttl_secs: 300,
                base_url: None,
                instance_id: dev.instance_id().into(),
            },
            now_ms,
        )
        .expect("start pairing at")
    }

    fn pairing_record(path: &Path, pairing_id: &str) -> Value {
        let db: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        db["pairings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pairing_id"] == pairing_id)
            .cloned()
            .expect("pairing record in devices.db")
    }

    fn assert_pairing_unconsumed(path: &Path, pairing_id: &str, ctx: &str) {
        let rec = pairing_record(path, pairing_id);
        assert!(rec["consumed_at_ms"].is_null(), "{ctx}: pairing consumed");
        assert!(rec["burned_at_ms"].is_null(), "{ctx}: pairing burned");
        assert_eq!(rec["failed_attempts"], 0, "{ctx}: failed_attempts bumped");
    }

    fn mutate_pairing_in_db(path: &Path, pairing_id: &str, edit: impl FnOnce(&mut Value)) {
        let mut db: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let rec = db["pairings"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|p| p["pairing_id"] == pairing_id)
            .expect("pairing in devices.db");
        edit(rec);
        std::fs::write(path, serde_json::to_vec(&db).unwrap()).unwrap();
    }

    async fn spawn_pair_server(
        fb: &Arc<FaultBackend>,
        dev: &DeviceAuthStore,
        _server_mu: bool,
        push: bool,
        grants: &[(&str, &str, AuthScope)],
    ) -> StoreHttpHandle {
        let auth = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
        for &(tok, principal, scope) in grants {
            auth.insert(tok, TokenGrant::bearer(Principal::parse(principal).unwrap(), scope))
                .unwrap();
        }
        let mut builder = StoreHttpServer::builder(Arc::clone(fb) as Arc<dyn StoreBackend>)
            .config(StoreHttpConfig {
                trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
                ..Default::default()
            })
            .server_auth(StoreServerAuth::with_secret([0x44u8; 32], None))
            .auth_backend(auth)
            .device_auth(dev.clone());
        if push {
            builder = builder.push_config(PushConfig {
                enabled: true,
                allowed_relays: vec![TEST_RELAY_URL.into()],
                vapid_subject: None,
            });
        }
        spawn(builder.build().unwrap()).await
    }

    async fn post_std_pair(
        http: &Client,
        base: &str,
        endpoint: &str,
        code: &str,
        ip: &str,
    ) -> reqwest::Response {
        http.post(format!("{base}{endpoint}"))
            .header("origin", base)
            .header("x-forwarded-for", ip)
            .json(&json!({ "code": code, "mode": "standard" }))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn standard_pairing_exchange_enforces_multi_user_revocation_and_single_user_parity() {
        let http = client();
        const SECRET: &str = "SECRET_PAIR_READ_ERR";

        for endpoint in PAIR_ENDPOINTS {
            // 1. Populated store_members (server_mu=false): suspended, revoked, unlisted,
            //    node-revoked, and agent:alice--* (revoked agent / tombstone / revoked controller)
            //    return 403 member_revoked, persist 0 new devices, revoke devices + pending offers,
            //    and prune push (including when revoke_devices_for_principal fails -> 500).
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let push_db = dir.path().join(PUSH_DB_FILENAME);
            let devices_db = dir.path().join(DEVICES_DB_FILENAME);
            let fb = FaultBackend::new();
            for (p, role) in [
                ("human:founder", "owner"),
                ("human:alice", "member"),
                ("human:bob", "member"),
                ("human:carol", "member"),
                ("human:dana", "member"),
                ("human:frank", "member"),
            ] {
                upsert_member(&fb.inner, p, role, "active");
            }
            let grants = [
                ("tok-founder", "human:founder", AuthScope::Owner),
                ("tok-alice", "human:alice", AuthScope::Peer),
                ("tok-bob", "human:bob", AuthScope::Peer),
                ("tok-carol", "human:carol", AuthScope::Peer),
                ("tok-dana", "human:dana", AuthScope::Peer),
                ("tok-frank", "human:frank", AuthScope::Peer),
            ];
            let handle = spawn_pair_server(&fb, &dev, false, true, &grants).await;
            let base = handle.base_url();

            let founder = issue_device(&dev, "human:founder", DeviceScope::Owner);
            let alice = issue_device(&dev, "human:alice", DeviceScope::Full);
            let w1 = issue_device(&dev, "agent:alice--w1", DeviceScope::Peer);
            let w2 = issue_device(&dev, "agent:alice--w2", DeviceScope::Peer);
            let w3 = issue_device(&dev, "agent:alice--w3", DeviceScope::Peer);
            let bob = issue_device(&dev, "human:bob", DeviceScope::Peer);
            let carol = issue_device(&dev, "human:carol", DeviceScope::Peer);
            let dana = issue_device(&dev, "human:dana", DeviceScope::Peer);
            let frank = issue_device(&dev, "human:frank", DeviceScope::Peer);
            let initial_devices = dev.list_devices(None).unwrap().len();

            for (name, bearer, dev_pair) in [
                ("founder", "tok-founder", &founder),
                ("alice", "tok-alice", &alice),
                ("bob", "tok-bob", &bob),
                ("carol", "tok-carol", &carol),
                ("dana", "tok-dana", &dana),
                ("frank", "tok-frank", &frank),
            ] {
                put_push_sub(&http, &base, bearer, &format!("{name}-none")).await;
                put_push_sub(&http, &base, &dev_pair.access_token, &format!("{name}-dev")).await;
            }
            append_agent_push_sub(&push_db, "w1-dev", "agent:alice--w1", Some(&w1.device_id));
            append_agent_push_sub(&push_db, "w2-dev", "agent:alice--w2", Some(&w2.device_id));
            append_agent_push_sub(&push_db, "w3-dev", "agent:alice--w3", Some(&w3.device_id));

            // Invalid code fails 401 with 0 Store member reads.
            fb.with_faults(|st| st.member_reads = 0);
            let bad = post_std_pair(&http, &base, endpoint, "ZZZZ-ZZZZ", "10.1.0.1").await;
            assert_eq!(bad.status(), StatusCode::UNAUTHORIZED, "{endpoint} invalid");
            assert_eq!(fb.with_faults(|st| st.member_reads), 0, "{endpoint} invalid read Store");

            // Mint codes before revocation.
            let p_w1 = mint_pairing(&dev, "agent:alice--w1", DeviceScope::Peer);
            let p_w2 = mint_pairing(&dev, "agent:alice--w2", DeviceScope::Peer);
            let p_w3 = mint_pairing(&dev, "agent:alice--w3", DeviceScope::Peer);
            let p_alice = mint_pairing(&dev, "human:alice", DeviceScope::Full);
            let p_bob = mint_pairing(&dev, "human:bob", DeviceScope::Peer);
            let p_carol = mint_pairing(&dev, "human:carol", DeviceScope::Peer);
            let p_dana = mint_pairing(&dev, "human:dana", DeviceScope::Peer);
            let p_frank = mint_pairing(&dev, "human:frank", DeviceScope::Peer);

            // Revoked agent node (w1) leaves alice/w2/w3 intact and burns p_w1.
            put_node(&fb.inner, "agent:alice--w1", &["rbac:denied"], json!({}));
            assert_member_revoked(
                post_std_pair(&http, &base, endpoint, &p_w1.qr_code, "10.1.0.2").await,
                &format!("{endpoint} w1"),
            )
            .await;
            assert_eq!(dev.list_devices(None).unwrap().len(), initial_devices);
            assert!(is_revoked(&dev, &w1.device_id));
            assert!(!is_revoked(&dev, &alice.device_id));
            assert!(!is_revoked(&dev, &w2.device_id));
            assert!(!push_sub_ids(&push_db).iter().any(|id| id == "w1-dev"));
            let w1_again =
                post_std_pair(&http, &base, endpoint, &p_w1.qr_code, "10.1.0.3").await;
            assert_eq!(w1_again.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(w1_again.json::<Value>().await.unwrap()["error"], "pairing code revoked");

            // Revoked controller (alice suspended) blocks w2 pairing and revokes w2 + prunes push.
            upsert_member(&fb.inner, "human:alice", "member", "suspended");
            assert_member_revoked(
                post_std_pair(&http, &base, endpoint, &p_w2.code, "10.1.0.2").await,
                &format!("{endpoint} w2 revoked controller"),
            )
            .await;
            assert_eq!(dev.list_devices(None).unwrap().len(), initial_devices);
            assert!(is_revoked(&dev, &w2.device_id));
            assert!(!push_sub_ids(&push_db).iter().any(|id| id == "w2-dev"));

            // Suspended human:alice cascades to w3 device, p_w3 offer, and push subscriptions.
            assert_member_revoked(
                post_std_pair(&http, &base, endpoint, &p_alice.qr_code, "10.1.0.2").await,
                &format!("{endpoint} alice suspended"),
            )
            .await;
            assert_eq!(dev.list_devices(None).unwrap().len(), initial_devices);
            assert!(is_revoked(&dev, &alice.device_id));
            assert!(is_revoked(&dev, &w3.device_id));
            assert!(pairing_record(&devices_db, &p_w3.pairing_id)["burned_at_ms"].is_number());
            assert!(!is_revoked(&dev, &founder.device_id));

            // Revoked, unlisted, and node-revoked (same IP 10.1.0.2: no failure backoff on 403).
            upsert_member(&fb.inner, "human:bob", "member", "revoked");
            assert_member_revoked(
                post_std_pair(&http, &base, endpoint, &p_bob.qr_code, "10.1.0.2").await,
                &format!("{endpoint} bob revoked"),
            )
            .await;
            assert!(is_revoked(&dev, &bob.device_id));

            delete_member(&fb.inner, "human:carol");
            assert_member_revoked(
                post_std_pair(&http, &base, endpoint, &p_carol.qr_code, "10.1.0.2").await,
                &format!("{endpoint} carol unlisted"),
            )
            .await;
            assert!(is_revoked(&dev, &carol.device_id));

            fb.with_faults(|st| {
                st.node_faults.insert(
                    "human:dana".into(),
                    NodeFault::Tombstone(Node {
                        id: "human:dana".into(),
                        tags: vec![" Role:Revoked ".into()],
                        owner: "store".into(),
                        body: json!({}),
                        version: 1,
                        updated_at: 1,
                        deleted: false,
                    }),
                );
            });
            assert_member_revoked(
                post_std_pair(&http, &base, endpoint, &p_dana.qr_code, "10.1.0.2").await,
                &format!("{endpoint} dana node-revoked"),
            )
            .await;
            fb.clear();
            assert!(is_revoked(&dev, &dana.device_id));
            assert_eq!(dev.list_devices(None).unwrap().len(), initial_devices);
            assert_eq!(
                push_sub_ids(&push_db),
                vec!["founder-dev", "founder-none", "frank-dev", "frank-none"]
            );

            // Transient backend read errors & malformed row return sanitized 500 unconsumed,
            // then retry succeeds 200.
            let p_founder = mint_pairing(&dev, "human:founder", DeviceScope::Owner);
            let before_bytes = std::fs::read(&devices_db).unwrap();
            type Inject = Box<dyn FnOnce(&mut FaultState)>;
            let faults: Vec<(&str, Inject)> = vec![
                ("member-query", Box::new(|st| st.fail_member_query = Some(SECRET))),
                ("member-get", Box::new(|st| st.fail_member_get = Some(SECRET))),
                (
                    "founder-node",
                    Box::new(|st| {
                        st.node_faults.insert("human:founder".into(), NodeFault::Err(SECRET));
                    }),
                ),
                (
                    "bad-role",
                    Box::new(|st| {
                        st.member_patches.insert(
                            "human:founder".into(),
                            MemberPatch {
                                role: Some(Some(SqlVal::Text("wizard".into()))),
                                status: None,
                            },
                        );
                    }),
                ),
            ];
            for (label, inject) in faults {
                fb.clear();
                fb.with_faults(inject);
                let ctx = format!("{endpoint} {label}");
                let resp =
                    post_std_pair(&http, &base, endpoint, &p_founder.qr_code, "10.1.0.2").await;
                assert_sanitized_500(resp, SECRET, &ctx).await;
                assert_pairing_unconsumed(&devices_db, &p_founder.pairing_id, &ctx);
                assert_eq!(std::fs::read(&devices_db).unwrap(), before_bytes, "{ctx}: db changed");
            }
            fb.clear();
            let ok = post_std_pair(&http, &base, endpoint, &p_founder.qr_code, "10.1.0.2").await;
            assert_eq!(ok.status(), StatusCode::OK, "{endpoint} founder retry");
            assert_eq!(dev.list_devices(None).unwrap().len(), initial_devices + 1);

            // revoke_devices_for_principal failure still prunes push and returns sanitized 500.
            upsert_member(&fb.inner, "human:frank", "member", "revoked");
            let db_corrupt = devices_db.clone();
            fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move || {
                    std::fs::write(&db_corrupt, b"not-valid-json").unwrap();
                }));
            });
            let frank_resp =
                post_std_pair(&http, &base, endpoint, &p_frank.qr_code, "10.1.0.2").await;
            assert_sanitized_500(frank_resp, "not-valid-json", &format!("{endpoint} frank")).await;
            assert_eq!(push_sub_ids(&push_db), vec!["founder-dev", "founder-none"]);
            handle.shutdown().await.unwrap();

            // 2. Unseeded MultiUser via server_multi_user and store:meta + SingleUser parity +
            //    human:owner code minted before a MultiUser flip stays unconsumed.
            for mode in ["server_mu", "store_meta"] {
                let u_dir = TempDir::new().unwrap();
                let u_dev = DeviceAuthStore::open(u_dir.path()).unwrap();
                let u_db = u_dir.path().join(DEVICES_DB_FILENAME);
                let u_fb = FaultBackend::new();
                let owner_code = mint_pairing(&u_dev, "human:owner", DeviceScope::Owner);
                let alice_code = mint_pairing(&u_dev, "human:alice", DeviceScope::Full);
                let bot_code = mint_pairing(&u_dev, "agent:alice--bot", DeviceScope::Peer);
                let tomb_code = mint_pairing(&u_dev, "agent:alice--gone", DeviceScope::Peer);
                if mode == "store_meta" {
                    put_node(&u_fb.inner, "store:meta", &[], json!({ "profile": "shared" }));
                }
                let u_h = spawn_pair_server(&u_fb, &u_dev, mode == "server_mu", false, &[]).await;
                let u_base = u_h.base_url();

                let ro =
                    post_std_pair(&http, &u_base, endpoint, &owner_code.qr_code, "10.2.0.1").await;
                assert_eq!(ro.status(), StatusCode::FORBIDDEN, "{endpoint} {mode} owner");
                assert_eq!(
                    ro.json::<Value>().await.unwrap()["error"],
                    "principal is not permitted"
                );
                assert_pairing_unconsumed(&u_db, &owner_code.pairing_id, "owner pre-flip");
                assert!(u_dev.list_devices(None).unwrap().is_empty());

                // Deleted agent tombstone -> 403 member_revoked.
                u_fb.with_faults(|st| {
                    st.node_faults.insert(
                        "agent:alice--gone".into(),
                        NodeFault::Tombstone(tombstone("agent:alice--gone", &[], json!({}))),
                    );
                });
                assert_member_revoked(
                    post_std_pair(&http, &u_base, endpoint, &tomb_code.qr_code, "10.2.0.1").await,
                    &format!("{endpoint} {mode} agent tombstone"),
                )
                .await;
                u_fb.clear();

                // Node-revoked controller blocks agent:alice--bot and human:alice.
                put_node(&u_fb.inner, "human:alice", &["disabled"], json!({}));
                assert_member_revoked(
                    post_std_pair(&http, &u_base, endpoint, &bot_code.qr_code, "10.2.0.1").await,
                    &format!("{endpoint} {mode} bot"),
                )
                .await;
                assert_member_revoked(
                    post_std_pair(&http, &u_base, endpoint, &alice_code.qr_code, "10.2.0.1").await,
                    &format!("{endpoint} {mode} alice"),
                )
                .await;
                assert!(u_dev.list_devices(None).unwrap().is_empty());

                if mode == "store_meta" {
                    // Also check store_members-only flip keeps owner_code unconsumed.
                    delete_node(&u_fb.inner, "store:meta");
                    upsert_member(&u_fb.inner, "human:founder", "owner", "active");
                    let ro2 =
                        post_std_pair(&http, &u_base, endpoint, &owner_code.qr_code, "10.2.0.1")
                            .await;
                    assert_eq!(ro2.status(), StatusCode::FORBIDDEN);
                    assert_eq!(
                        ro2.json::<Value>().await.unwrap()["error"],
                        "principal is not permitted"
                    );
                    assert_pairing_unconsumed(&u_db, &owner_code.pairing_id, "owner members flip");

                    // Back to S = 0: unconsumed owner_code is 200, while disabled-tagged alice
                    // stays 403 (uniform revocation across all N, ADR 0001) until un-disabled.
                    delete_member(&u_fb.inner, "human:founder");
                    let ok_owner =
                        post_std_pair(&http, &u_base, endpoint, &owner_code.qr_code, "10.2.0.1")
                            .await;
                    assert_eq!(ok_owner.status(), StatusCode::FORBIDDEN, "{endpoint} unrostered owner at S=0");
                    let su_alice = mint_pairing(&u_dev, "human:alice", DeviceScope::Full);
                    let rev_alice =
                        post_std_pair(&http, &u_base, endpoint, &su_alice.qr_code, "10.2.0.1")
                            .await;
                    assert_eq!(rev_alice.status(), StatusCode::FORBIDDEN, "{endpoint} su disabled alice");
                    delete_node(&u_fb.inner, "human:alice");
                    let su_alice2 = mint_pairing(&u_dev, "human:alice", DeviceScope::Full);
                    let ok_alice =
                        post_std_pair(&http, &u_base, endpoint, &su_alice2.qr_code, "10.2.0.1")
                            .await;
                    assert_eq!(ok_alice.status(), StatusCode::OK, "{endpoint} su active alice");
                }
                u_h.shutdown().await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn revoke_devices_for_principal_burns_pending_offers_and_pairing_callback_is_lock_free() {
        let http = client();

        // 1. 0 paired devices: returns Ok(0), burns alice + agent:alice--bot pairings, leaves bob
        //    untouched, expires + zeroes alice cloud_bootstrap across reload, keeps revocation_gen.
        let dir = TempDir::new().unwrap();
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let db_path = dir.path().join(DEVICES_DB_FILENAME);
        let gen_before = dev.revocation_gen();

        let p_alice = mint_pairing(&dev, "human:alice", DeviceScope::Full);
        let p_alice_web = mint_pairing(&dev, "human:alice", DeviceScope::Peer);
        let p_bot = mint_pairing(&dev, "agent:alice--bot", DeviceScope::Peer);
        let p_bob = mint_pairing(&dev, "human:bob", DeviceScope::Full);
        let cb_alice = dev
            .start_cloud_bootstrap(CloudBootstrapInput {
                principal: "human:alice".into(),
                ttl_secs: 900,
                label: Some("Alice Cloud".into()),
                base_url: Some("https://imp.example.com".into()),
                instance_id: dev.instance_id().into(),
                allow_add_device: false,
            })
            .unwrap();
        let cb_digest = digest_cloud_bootstrap_token(&cb_alice.token).unwrap();
        assert!(std::fs::read_to_string(&db_path).unwrap().contains(&cb_digest));

        assert_eq!(dev.revoke_devices_for_principal("human:alice").unwrap(), 0);
        assert_eq!(dev.revocation_gen(), gen_before, "revocation_gen must not bump on count == 0");

        let raw_text = std::fs::read_to_string(&db_path).unwrap();
        assert!(!raw_text.contains(&cb_digest), "cloud bootstrap digest leaked after revoke");
        let raw_json: Value = serde_json::from_str(&raw_text).unwrap();
        assert_eq!(raw_json["revocation_gen"].as_u64(), Some(gen_before));
        assert!(
            raw_json["cloud_bootstrap"]
                .get("token_hash")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty),
            "cloud bootstrap token_hash must be cleared"
        );

        let reloaded = DeviceAuthStore::open(dir.path()).unwrap();
        assert_eq!(reloaded.revocation_gen(), gen_before);
        assert_eq!(
            reloaded.cloud_bootstrap_status().unwrap().unwrap().state,
            CloudBootstrapState::Expired
        );
        // Redeeming revoked pairings returns 401 "pairing code revoked" (direct & HTTP).
        assert_eq!(
            reloaded
                .exchange_pairing(
                    PairExchangeInput { code: p_bot.qr_code, ..Default::default() },
                    IpAddr::V4(Ipv4Addr::new(10, 3, 0, 1)),
                    reloaded.instance_id(),
                )
                .unwrap_err(),
            DeviceAuthError::Unauthorized("pairing code revoked")
        );
        let fb = FaultBackend::new();
        let handle = spawn_pair_server(&fb, &reloaded, false, false, &[]).await;
        let base = handle.base_url();
        for (ep, code, ip) in [
            ("/api/auth/pair/exchange", &p_alice.qr_code, "10.3.0.2"),
            ("/api/auth/pair/web", &p_alice_web.code, "10.3.0.3"),
        ] {
            let r = post_std_pair(&http, &base, ep, code, ip).await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{ep}");
            assert_eq!(r.json::<Value>().await.unwrap()["error"], "pairing code revoked", "{ep}");
        }
        // human:bob pairing stays redeemable.
        let bob_ok =
            post_std_pair(&http, &base, "/api/auth/pair/exchange", &p_bob.qr_code, "10.3.0.4")
                .await;
        assert_eq!(bob_ok.status(), StatusCode::OK);

        // 5-attempt burn still reports "pairing code burned after too many failed attempts".
        let p_burn = mint_pairing(&reloaded, "human:bob", DeviceScope::Peer);
        for i in 1..=5u8 {
            let r = post_std_pair(
                &http,
                &base,
                "/api/auth/pair/exchange",
                "ZZZZ-ZZZZ",
                &format!("10.3.1.{i}"),
            )
            .await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        let burned =
            post_std_pair(&http, &base, "/api/auth/pair/exchange", &p_burn.qr_code, "10.3.1.9")
                .await;
        assert_eq!(burned.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            burned.json::<Value>().await.unwrap()["error"],
            "pairing code burned after too many failed attempts"
        );

        // human:bob's active cloud_bootstrap is untouched when revoking human:alice;
        // revoking human:bob with 1 paired device returns Ok(1), bumps revocation_gen, and expires it.
        let cb_bob = reloaded
            .regenerate_cloud_bootstrap(CloudBootstrapInput {
                principal: "human:bob".into(),
                ttl_secs: 900,
                label: None,
                base_url: Some("https://imp.example.com".into()),
                instance_id: reloaded.instance_id().into(),
                allow_add_device: true,
            })
            .unwrap();
        let cb_bob_digest = digest_cloud_bootstrap_token(&cb_bob.token).unwrap();
        assert_eq!(reloaded.revoke_devices_for_principal("human:alice").unwrap(), 0);
        assert_eq!(
            reloaded.cloud_bootstrap_status().unwrap().unwrap().state,
            CloudBootstrapState::Active
        );
        assert!(std::fs::read_to_string(&db_path).unwrap().contains(&cb_bob_digest));
        assert_eq!(reloaded.revoke_devices_for_principal("human:bob").unwrap(), 1);
        assert!(reloaded.revocation_gen() > gen_before);
        assert_eq!(
            reloaded.cloud_bootstrap_status().unwrap().unwrap().state,
            CloudBootstrapState::Expired
        );
        assert!(!std::fs::read_to_string(&db_path).unwrap().contains(&cb_bob_digest));

        // Terminal LockedOut cloud_bootstrap state is preserved (not rewritten to Expired).
        let _ = reloaded
            .regenerate_cloud_bootstrap(CloudBootstrapInput {
                principal: "human:alice".into(),
                ttl_secs: 900,
                label: None,
                base_url: Some("https://imp.example.com".into()),
                instance_id: reloaded.instance_id().into(),
                allow_add_device: true,
            })
            .unwrap();
        {
            let mut db: Value = serde_json::from_slice(&std::fs::read(&db_path).unwrap()).unwrap();
            db["cloud_bootstrap"]["state"] = json!("locked_out");
            db["cloud_bootstrap"].as_object_mut().unwrap().remove("token_hash");
            std::fs::write(&db_path, serde_json::to_vec(&db).unwrap()).unwrap();
        }
        assert_eq!(reloaded.revoke_devices_for_principal("human:alice").unwrap(), 0);
        assert_eq!(
            reloaded.cloud_bootstrap_status().unwrap().unwrap().state,
            CloudBootstrapState::LockedOut
        );
        handle.shutdown().await.unwrap();

        // 2. Custom clock (self.now_ms()): revoke_devices_for_principal and /api/auth/pair/web
        //    honor the store clock even when far in the past relative to wall-clock time.
        let clk_dir = TempDir::new().unwrap();
        let past_ms = 1_000_000_000_000i64;
        let clock = Arc::new(AtomicI64::new(past_ms));
        let clock_c = Arc::clone(&clock);
        let clk_dev = DeviceAuthStore::open_with_clock(
            clk_dir.path(),
            &[],
            Arc::new(move || clock_c.load(Ordering::SeqCst)),
        )
        .unwrap();
        let clk_alice = mint_pairing_at(&clk_dev, "human:alice", DeviceScope::Full, past_ms);
        let clk_bob = mint_pairing_at(&clk_dev, "human:bob", DeviceScope::Full, past_ms);
        assert_eq!(clk_dev.revoke_devices_for_principal("human:alice").unwrap(), 0);
        assert_eq!(
            clk_dev
                .exchange_pairing_at(
                    PairExchangeInput { code: clk_alice.qr_code, ..Default::default() },
                    IpAddr::V4(Ipv4Addr::new(10, 4, 0, 1)),
                    clk_dev.instance_id(),
                    past_ms + 10,
                )
                .unwrap_err(),
            DeviceAuthError::Unauthorized("pairing code revoked")
        );
        let clk_fb = FaultBackend::new();
        let clk_h = spawn_pair_server(&clk_fb, &clk_dev, false, false, &[]).await;
        let clk_ok = post_std_pair(
            &http,
            &clk_h.base_url(),
            "/api/auth/pair/web",
            &clk_bob.qr_code,
            "10.4.0.2",
        )
        .await;
        assert_eq!(clk_ok.status(), StatusCode::OK, "web pairing uses store clock");
        clk_h.shutdown().await.unwrap();

        // 3. Standard pairing callback drops mutex & flock, re-checks (pairing_id, principal),
        //    bounds churn at 4 checks, handles concurrent removal, and counts rate limit once.
        for endpoint in PAIR_ENDPOINTS {
            let l_dir = TempDir::new().unwrap();
            let l_dev = DeviceAuthStore::open(l_dir.path()).unwrap();
            let l_db = l_dir.path().join(DEVICES_DB_FILENAME);
            let l_lock = l_dir.path().join(".devices.db.lock");
            let l_fb = FaultBackend::new();
            upsert_member(&l_fb.inner, "human:alice", "member", "active");
            upsert_member(&l_fb.inner, "human:bob", "member", "revoked");
            let l_h = spawn_pair_server(&l_fb, &l_dev, true, false, &[]).await;
            let l_base = l_h.base_url();

            let off = mint_pairing(&l_dev, "human:alice", DeviceScope::Full);
            let dev_h = l_dev.clone();
            let lock_h = l_lock.clone();
            let ran = Arc::new(AtomicUsize::new(0));
            let ran_c = Arc::clone(&ran);
            l_fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move || {
                    assert!(dev_h.cloud_bootstrap_status().unwrap().is_none());
                    assert!(dev_h.list_devices(None).unwrap().is_empty());
                    let probe = OpenOptions::new().read(true).write(true).open(&lock_h).unwrap();
                    probe.try_lock().expect("exclusive flock must be released during callback");
                    drop(probe);
                    ran_c.fetch_add(1, Ordering::SeqCst);
                }));
            });
            let r = tokio::time::timeout(
                Duration::from_secs(5),
                post_std_pair(&http, &l_base, endpoint, &off.qr_code, "10.5.0.1"),
            )
            .await
            .expect("standard pairing must not deadlock");
            assert_eq!(r.status(), StatusCode::OK, "{endpoint} lock-free");
            assert_eq!(ran.load(Ordering::SeqCst), 1);

            // Concurrent principal swap to revoked human:bob is re-checked -> 403 member_revoked.
            let swap = mint_pairing(&l_dev, "human:alice", DeviceScope::Full);
            let db_s = l_db.clone();
            let pid_s = swap.pairing_id.clone();
            l_fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move || {
                    mutate_pairing_in_db(&db_s, &pid_s, |p| p["principal"] = json!("human:bob"));
                }));
            });
            assert_member_revoked(
                post_std_pair(&http, &l_base, endpoint, &swap.qr_code, "10.5.0.2").await,
                &format!("{endpoint} swap to bob"),
            )
            .await;
            assert_eq!(l_dev.list_devices(None).unwrap().len(), 1);

            // Concurrent pairing_id change (same token) triggers a second check.
            let rot = mint_pairing(&l_dev, "human:alice", DeviceScope::Full);
            let db_r = l_db.clone();
            let pid_r = rot.pairing_id.clone();
            let checks = Arc::new(AtomicUsize::new(0));
            let checks_c = Arc::clone(&checks);
            l_fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move || {
                    mutate_pairing_in_db(&db_r, &pid_r, |p| {
                        p["pairing_id"] = json!("pair_std_rotated");
                    });
                }));
                st.on_member_get_each = Some(Arc::new(move || {
                    checks_c.fetch_add(1, Ordering::SeqCst);
                }));
            });
            let r = post_std_pair(&http, &l_base, endpoint, &rot.qr_code, "10.5.0.3").await;
            assert_eq!(r.status(), StatusCode::OK, "{endpoint} pairing_id re-check");
            assert_eq!(checks.load(Ordering::SeqCst), 2, "{endpoint} expected 2 checks");
            l_fb.clear();

            // Continuous pairing_id churn stops at 4 checks -> 409 without consuming.
            let churn = mint_pairing(&l_dev, "human:alice", DeviceScope::Full);
            let db_c = l_db.clone();
            let cur_id = Arc::new(Mutex::new(churn.pairing_id.clone()));
            let cur_c = Arc::clone(&cur_id);
            let churn_n = Arc::new(AtomicUsize::new(0));
            let churn_c = Arc::clone(&churn_n);
            l_fb.with_faults(|st| {
                st.on_member_get_each = Some(Arc::new(move || {
                    let n = churn_c.fetch_add(1, Ordering::SeqCst) + 1;
                    let next = format!("pair_std_churn_{n}");
                    let mut guard = cur_c.lock().unwrap();
                    mutate_pairing_in_db(&db_c, &guard, |p| p["pairing_id"] = json!(next));
                    *guard = next;
                }));
            });
            let r = post_std_pair(&http, &l_base, endpoint, &churn.qr_code, "10.5.0.4").await;
            assert_eq!(r.status(), StatusCode::CONFLICT, "{endpoint} churn");
            assert_eq!(churn_n.load(Ordering::SeqCst), 4);
            assert_pairing_unconsumed(&l_db, "pair_std_churn_4", &format!("{endpoint} churn"));
            l_fb.clear();

            // Concurrent removal of matched pairing does not bump failed_attempts on sibling.
            let gone = mint_pairing(&l_dev, "human:alice", DeviceScope::Full);
            let db_g = l_db.clone();
            let pid_g = gone.pairing_id.clone();
            l_fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move || {
                    let mut db: Value =
                        serde_json::from_slice(&std::fs::read(&db_g).unwrap()).unwrap();
                    db["pairings"]
                        .as_array_mut()
                        .unwrap()
                        .retain(|p| p["pairing_id"] != pid_g);
                    std::fs::write(&db_g, serde_json::to_vec(&db).unwrap()).unwrap();
                }));
            });
            let r = post_std_pair(&http, &l_base, endpoint, &gone.qr_code, "10.5.0.5").await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{endpoint} removed");
            assert_pairing_unconsumed(&l_db, "pair_std_churn_4", &format!("{endpoint} sibling"));

            // Rate limit is checked once per request (60 valid exchanges fit in 60/min, 61st 429).
            for i in 1..=60 {
                let p = mint_pairing(&l_dev, "human:alice", DeviceScope::Peer);
                let r = post_std_pair(&http, &l_base, endpoint, &p.qr_code, "10.5.0.9").await;
                assert_eq!(r.status(), StatusCode::OK, "{endpoint} rl #{i}");
            }
            let p61 = mint_pairing(&l_dev, "human:alice", DeviceScope::Peer);
            let r61 = post_std_pair(&http, &l_base, endpoint, &p61.qr_code, "10.5.0.9").await;
            assert_eq!(r61.status(), StatusCode::TOO_MANY_REQUESTS, "{endpoint} rl #61");
            assert_pairing_unconsumed(&l_db, &p61.pairing_id, &format!("{endpoint} rl #61"));

            // MAX_ACTIVE_DEVICES (256) returns 409 before any Store reads.
            {
                let mut db: Value = serde_json::from_slice(&std::fs::read(&l_db).unwrap()).unwrap();
                let devs = db["devices"].as_array_mut().unwrap();
                let tmpl = devs[0].clone();
                let cur = devs.len();
                for i in cur..256 {
                    let mut d = tmpl.clone();
                    d["device_id"] = json!(format!("dev_fill_{i}"));
                    devs.push(d);
                }
                std::fs::write(&l_db, serde_json::to_vec(&db).unwrap()).unwrap();
            }
            l_fb.with_faults(|st| st.member_reads = 0);
            let full = post_std_pair(&http, &l_base, endpoint, &p61.qr_code, "10.5.0.10").await;
            assert_eq!(full.status(), StatusCode::CONFLICT, "{endpoint} max devices");
            assert_eq!(l_fb.with_faults(|st| st.member_reads), 0, "{endpoint} max dev read Store");
            assert_pairing_unconsumed(&l_db, &p61.pairing_id, &format!("{endpoint} max devices"));

            l_h.shutdown().await.unwrap();
        }
    }
}
