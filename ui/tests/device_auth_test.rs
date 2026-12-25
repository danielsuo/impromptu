//! Integration tests for Mobile M1.2 (`specs/mobile-native.md` §3.1–§3.2, §4.1–§4.2, §7 M1.2):
//! persistent `0600` `<auth_dir>/devices.db`, pairing lifecycle, refresh rotation/grace/replay
//! revocation, `imp_ui_session` bridge & logout, immediate API + live SSE revocation, `read_only`
//! scope & `x-impromptu-principal` non-escalation, Bearer vs cookie CSRF, strict Bearer-only CORS,
//! `private` blob caching, `auth_dir` fail-closed enforcement, and `Store` isolation.

use agent_test_common::http::raw_http;
use impromptu_store::{Caller, CommitOp, StoreFileAction, StoreFileResult, StoreRead, TableQuery};
use impromptu_ui::device_auth::{
    DeviceAuthStore, DeviceScope, PairStartInput, DEFAULT_PAIR_TTL_SECS, DEVICES_DB_FILENAME,
};
use impromptu_ui::{default_auth_dir, start_server, ServerConfig};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn header_vals<'a>(raw_headers: &'a str, name: &str) -> Vec<&'a str> {
    raw_headers
        .lines()
        .skip(1)
        .filter_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
        .collect()
}

fn header_val<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
    header_vals(raw_headers, name).into_iter().next()
}

fn extract_cookie_pair<'a>(raw_headers: &'a str, cookie_name: &str) -> Option<(&'a str, &'a str)> {
    for sc in header_vals(raw_headers, "set-cookie") {
        let pair = sc.split(';').next()?.trim();
        if let Some((k, v)) = pair.split_once('=') {
            if k.trim() == cookie_name {
                return Some((v.trim(), sc));
            }
        }
    }
    None
}

async fn send_raw_http_bytes(addr: SocketAddr, req: &[u8]) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req).await.unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf))
        .await
        .expect("raw response timeout")
        .unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (hdrs, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = hdrs
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, hdrs.to_string(), body.to_string())
}

async fn open_sse_stream(addr: SocketAddr, path: &str, auth_header: &str) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n{auth_header}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut collected = Vec::new();
    let mut chunk = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .expect("timed out waiting for SSE hello")
            .unwrap();
        assert!(n > 0, "SSE stream closed before hello: {}", String::from_utf8_lossy(&collected));
        collected.extend_from_slice(&chunk[..n]);
        let s = String::from_utf8_lossy(&collected);
        if s.contains("\r\n\r\n") && s.contains("event:") {
            assert!(s.starts_with("HTTP/1.1 200"), "expected 200 SSE, got: {s}");
            return (stream, s.into_owned());
        }
    }
}

async fn assert_sse_closes_promptly(mut stream: TcpStream, label: &str) {
    let mut chunk = [0u8; 1024];
    let mut tail = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .unwrap_or_else(|_| panic!("SSE stream '{label}' did not close promptly after revoke"))
            .unwrap_or(0);
        if n == 0 {
            return;
        }
        tail.extend_from_slice(&chunk[..n]);
        if String::from_utf8_lossy(&tail).ends_with("0\r\n\r\n") {
            return;
        }
    }
}

fn setup_dirs() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("store.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();
    (tmp, db, auth_dir)
}

#[tokio::test]
async fn pairing_lifecycle_refresh_replay_session_bridge_and_live_sse_revocation() {
    let (_tmp, db, auth_dir) = setup_dirs();
    let static_tok = "static-operator-secret-97";
    let static_hdr = format!("Bearer {static_tok}");

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.auth_token = Some(static_tok.into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.base_path = "/imp".into();
    cfg.public_url = Some("https://lab.example.com/imp".into());
    cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // 1. Discovery exposes device_pair + auth.device_tokens + auth.session_bridge with zero leak.
    let hello = raw_http(addr, "GET", "/imp/api/hello", &[], None).await;
    assert_eq!(hello.status, 200, "{}", hello.body());
    assert_eq!(header_val(&hello.headers, "cache-control"), Some("no-store"));
    let hj: Value = serde_json::from_str(hello.body()).unwrap();
    let instance_id = hj["instance_id"].as_str().unwrap().to_string();
    assert_eq!(
        hj["auth_modes"],
        json!(["device_pair", "bearer_token", "cookie"])
    );
    assert_eq!(
        hj["capabilities"],
        json!([
            "ops.dedupe_v1",
            "auth.device_tokens",
            "auth.session_bridge",
            "frame.cap_v1",
            "blobs.v1",
            "feedback.v1"
        ])
    );
    assert!(!hello.body().contains(static_tok));
    assert!(!hello.body().contains(&auth_dir.to_string_lossy().to_string()));
    assert!(!hello.body().contains(DEVICES_DB_FILENAME));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(auth_dir.join(DEVICES_DB_FILENAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // 2. pair/start requires auth; unauthenticated -> 401.
    let unauth_start = raw_http(addr, "POST", "/imp/api/auth/pair/start", &[], Some("{}")).await;
    assert_eq!(unauth_start.status, 401);

    let start_resp = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/start",
        &[
            ("Authorization", &static_hdr),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"label":"My Phone","ttl_secs":300,"scope":"owner"}"#),
    )
    .await;
    assert_eq!(start_resp.status, 200, "{}", start_resp.body());
    assert_eq!(header_val(&start_resp.headers, "cache-control"), Some("no-store"));
    let offer: Value = serde_json::from_str(start_resp.body()).unwrap();
    let short_code = offer["code"].as_str().unwrap().to_string();
    let qr_code = offer["qr_code"].as_str().unwrap().to_string();
    let qr_uri = offer["qr_uri"].as_str().unwrap();
    assert!(
        qr_uri.starts_with("impromptu://pair?v=1&url=https%3A%2F%2Flab.example.com%2Fimp&code="),
        "unexpected qr_uri: {qr_uri}"
    );
    assert!(qr_uri.ends_with(&format!("&iid={instance_id}")));
    assert_eq!(offer["expires_in"], 300);

    // 3. Exchange short code (lowercase, unhyphenated) from allowlisted Capacitor origin (no cookie).
    let raw_input_code = short_code.replace('-', "").to_ascii_lowercase();
    let ex_body = json!({
        "code": raw_input_code,
        "device_label": "Phone",
        "platform": "ios",
        "app_version": "1.0.0"
    })
    .to_string();
    let ex_resp = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/exchange",
        &[
            ("Content-Type", "application/json"),
            ("Origin", "capacitor://localhost"),
            ("X-Forwarded-For", "198.51.100.10"),
        ],
        Some(&ex_body),
    )
    .await;
    assert_eq!(ex_resp.status, 200, "{}", ex_resp.body());
    assert_eq!(
        header_val(&ex_resp.headers, "access-control-allow-origin"),
        Some("capacitor://localhost")
    );
    assert!(header_val(&ex_resp.headers, "access-control-allow-credentials").is_none());
    let p0: Value = serde_json::from_str(ex_resp.body()).unwrap();
    let dev_id = p0["device_id"].as_str().unwrap().to_string();
    assert!(dev_id.starts_with("dev_"));
    assert_eq!(p0["instance_id"], instance_id);
    assert_eq!(p0["principal"], "human:owner");
    assert_eq!(p0["scopes"], json!(["owner"]));
    assert_eq!(p0["access_expires_in"], 900);
    assert_eq!(p0["refresh_expires_in"], 2_592_000);
    let a0 = p0["access_token"].as_str().unwrap().to_string();
    let r0 = p0["refresh_token"].as_str().unwrap().to_string();

    // Single-use: neither short code nor paired QR secret can be exchanged again, and no leak.
    for (idx, reuse_code) in [short_code.as_str(), qr_code.as_str()].iter().enumerate() {
        let ip = format!("198.51.100.{}", 20 + idx);
        let reuse = raw_http(
            addr,
            "POST",
            "/imp/api/auth/pair/exchange",
            &[
                ("Content-Type", "application/json"),
                ("X-Forwarded-For", &ip),
            ],
            Some(&json!({ "code": reuse_code }).to_string()),
        )
        .await;
        assert_eq!(reuse.status, 401, "{}", reuse.body());
        assert!(!reuse.body().contains(reuse_code));
    }

    // Device token must NEVER be accepted via `/?token=` query parameter.
    let q_attempt = raw_http(
        addr,
        "GET",
        &format!("/imp/?token={a0}"),
        &[],
        None,
    )
    .await;
    assert_eq!(q_attempt.status, 401);
    assert!(!q_attempt.body().contains(&a0));

    // 4. Session-cookie bridge: requires device Bearer (static Bearer -> 403), honors Secure & Path.
    let static_sess = raw_http(
        addr,
        "POST",
        "/imp/api/auth/session",
        &[("Authorization", &static_hdr)],
        None,
    )
    .await;
    assert_eq!(static_sess.status, 403);

    let a0_hdr = format!("Bearer {a0}");
    let sess_https = raw_http(
        addr,
        "POST",
        "/imp/api/auth/session",
        &[
            ("Authorization", &a0_hdr),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "lab.example.com"),
        ],
        None,
    )
    .await;
    assert_eq!(sess_https.status, 200, "{}", sess_https.body());
    let (s_tok, s_cookie_hdr) =
        extract_cookie_pair(&sess_https.headers, "imp_ui_session").expect("imp_ui_session cookie");
    let s_tok = s_tok.to_string();
    assert!(s_cookie_hdr.contains("HttpOnly"), "{s_cookie_hdr}");
    assert!(s_cookie_hdr.contains("SameSite=Lax"), "{s_cookie_hdr}");
    assert!(s_cookie_hdr.contains("Path=/imp"), "{s_cookie_hdr}");
    assert!(s_cookie_hdr.contains("Max-Age=900"), "{s_cookie_hdr}");
    assert!(s_cookie_hdr.contains("; Secure"), "{s_cookie_hdr}");
    assert!(!sess_https.body().contains(&s_tok), "session token must not be in JSON body");

    // Loopback cleartext HTTP omits Secure.
    let sess_local = raw_http(
        addr,
        "POST",
        "/imp/api/auth/session",
        &[("Authorization", &a0_hdr)],
        None,
    )
    .await;
    assert_eq!(sess_local.status, 200);
    let (s_local_tok, s_local_hdr) =
        extract_cookie_pair(&sess_local.headers, "imp_ui_session").unwrap();
    let s_local_tok = s_local_tok.to_string();
    assert!(!s_local_hdr.contains("; Secure"), "{s_local_hdr}");

    // Session cookie cannot mint another session cookie (403), and authenticates `/` + `/api/auth/status`.
    let cookie_hdr = format!("imp_ui_session={s_tok}");
    let cookie_sess = raw_http(
        addr,
        "POST",
        "/imp/api/auth/session",
        &[("Cookie", &cookie_hdr)],
        None,
    )
    .await;
    assert_eq!(cookie_sess.status, 403);
    let status_resp = raw_http(
        addr,
        "GET",
        "/imp/api/auth/status",
        &[("Cookie", &cookie_hdr)],
        None,
    )
    .await;
    assert_eq!(status_resp.status, 200);
    let st_json: Value = serde_json::from_str(status_resp.body()).unwrap();
    assert_eq!(st_json["auth_required"], true);
    assert_eq!(st_json["authenticated"], true);
    assert_eq!(st_json["device_id"], dev_id);

    // 5. Logout revokes only that imp_ui_session cookie (and closes its SSE stream), not the device.
    let (sess_sse, _) = open_sse_stream(
        addr,
        "/imp/api/events",
        &format!("Cookie: imp_ui_session={s_local_tok}"),
    )
    .await;
    let logout = raw_http(
        addr,
        "POST",
        "/imp/api/auth/logout",
        &[("Cookie", &format!("imp_ui_session={s_local_tok}"))],
        None,
    )
    .await;
    assert_eq!(logout.status, 200);
    let (cleared_val, cleared_hdr) =
        extract_cookie_pair(&logout.headers, "imp_ui_session").expect("clear imp_ui_session");
    assert!(cleared_val.is_empty() && cleared_hdr.contains("Max-Age=0"), "{cleared_hdr}");
    assert_sse_closes_promptly(sess_sse, "logged-out session").await;
    assert_eq!(
        raw_http(
            addr,
            "GET",
            "/imp/api/version",
            &[("Cookie", &format!("imp_ui_session={s_local_tok}"))],
            None,
        )
        .await
        .status,
        401
    );
    assert_eq!(
        raw_http(addr, "GET", "/imp/api/version", &[("Authorization", &a0_hdr)], None)
            .await
            .status,
        200
    );

    // 6. Token refresh + 10s idempotent grace window + replay of older token revokes entire family.
    let rot1 = raw_http(
        addr,
        "POST",
        "/imp/api/auth/token",
        &[
            ("Content-Type", "application/json"),
            ("Origin", "https://appassets.androidplatform.net"),
            ("X-Forwarded-For", "198.51.100.10"),
        ],
        Some(&json!({ "grant_type": "refresh_token", "refresh_token": r0 }).to_string()),
    )
    .await;
    assert_eq!(rot1.status, 200, "{}", rot1.body());
    let p1: Value = serde_json::from_str(rot1.body()).unwrap();
    let a1 = p1["access_token"].as_str().unwrap().to_string();
    let r1 = p1["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(a1, a0);
    assert_ne!(r1, r0);
    // Old access token immediately invalidated on rotation.
    assert_eq!(
        raw_http(addr, "GET", "/imp/api/version", &[("Authorization", &a0_hdr)], None)
            .await
            .status,
        401
    );
    // Immediate retry of r0 within 10s grace returns the exact same (a1, r1) pair.
    let grace = raw_http(
        addr,
        "POST",
        "/imp/api/auth/token",
        &[
            ("Content-Type", "application/json"),
            ("X-Forwarded-For", "198.51.100.10"),
        ],
        Some(&json!({ "grant_type": "refresh_token", "refresh_token": r0 }).to_string()),
    )
    .await;
    assert_eq!(grace.status, 200, "{}", grace.body());
    let pg: Value = serde_json::from_str(grace.body()).unwrap();
    assert_eq!(pg["access_token"], a1);
    assert_eq!(pg["refresh_token"], r1);

    // Zero plaintext tokens/codes persisted in devices.db.
    let disk = std::fs::read_to_string(auth_dir.join(DEVICES_DB_FILENAME)).unwrap();
    for secret in [&short_code, &qr_code, &a0, &r0, &a1, &r1, &s_tok, &s_local_tok] {
        assert!(!disk.contains(secret.as_str()), "plaintext secret leaked to devices.db");
    }

    // Rotate again to (a2, r2); open live SSE with a2 and s_tok; replay r0 -> revokes entire device!
    let rot2 = raw_http(
        addr,
        "POST",
        "/imp/api/auth/token",
        &[
            ("Content-Type", "application/json"),
            ("X-Forwarded-For", "198.51.100.10"),
        ],
        Some(&json!({ "grant_type": "refresh_token", "refresh_token": r1 }).to_string()),
    )
    .await;
    assert_eq!(rot2.status, 200, "{}", rot2.body());
    let p2: Value = serde_json::from_str(rot2.body()).unwrap();
    let a2 = p2["access_token"].as_str().unwrap().to_string();
    let r2 = p2["refresh_token"].as_str().unwrap().to_string();
    let a2_hdr = format!("Bearer {a2}");

    // GET /api/auth/devices returns scrubbed metadata only.
    let list = raw_http(
        addr,
        "GET",
        "/imp/api/auth/devices",
        &[("Authorization", &a2_hdr)],
        None,
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.body());
    assert!(!list.body().contains("hash"));
    assert!(!list.body().contains(&a2));
    assert!(!list.body().contains(&r2));
    let lj: Value = serde_json::from_str(list.body()).unwrap();
    assert_eq!(lj["devices"][0]["device_id"], dev_id);
    assert_eq!(lj["devices"][0]["current"], true);

    let (bearer_sse, _) = open_sse_stream(
        addr,
        "/imp/api/events",
        &format!("Authorization: {a2_hdr}"),
    )
    .await;
    let (cookie_sse, _) = open_sse_stream(
        addr,
        "/imp/api/events",
        &format!("Cookie: {cookie_hdr}"),
    )
    .await;

    let replay = raw_http(
        addr,
        "POST",
        "/imp/api/auth/token",
        &[
            ("Content-Type", "application/json"),
            ("X-Forwarded-For", "198.51.100.10"),
        ],
        Some(&json!({ "grant_type": "refresh_token", "refresh_token": r0 }).to_string()),
    )
    .await;
    assert_eq!(replay.status, 401);
    assert!(!replay.body().contains(&r0));

    // Both live SSE streams close immediately, and API + new SSE + refresh reject with 401.
    assert_sse_closes_promptly(bearer_sse, "replay-revoked bearer").await;
    assert_sse_closes_promptly(cookie_sse, "replay-revoked cookie").await;
    assert_eq!(
        raw_http(addr, "GET", "/imp/api/version", &[("Authorization", &a2_hdr)], None)
            .await
            .status,
        401
    );
    assert_eq!(
        raw_http(addr, "GET", "/imp/api/events", &[("Authorization", &a2_hdr)], None)
            .await
            .status,
        401
    );
    assert_eq!(
        raw_http(addr, "GET", "/imp/api/version", &[("Cookie", &cookie_hdr)], None)
            .await
            .status,
        401
    );
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/imp/api/auth/token",
            &[
                ("Content-Type", "application/json"),
                ("X-Forwarded-For", "198.51.100.11"),
            ],
            Some(&json!({ "grant_type": "refresh_token", "refresh_token": r2 }).to_string()),
        )
        .await
        .status,
        401
    );

    // 7. Pairing rate-limit (429 + Retry-After) & 5-attempt burn over HTTP.
    let start2 = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/start",
        &[
            ("Authorization", &static_hdr),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"label":"Burn Target"}"#),
    )
    .await;
    assert_eq!(start2.status, 200);
    let target_code = serde_json::from_str::<Value>(start2.body()).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_string();

    // Same IP hammering triggers 429 with Retry-After (and spoofed leftmost XFF cannot evade it).
    let mut saw_429 = false;
    for attempt in 0..4 {
        let xff = format!("203.0.113.{attempt}, 198.51.100.99");
        let bad = raw_http(
            addr,
            "POST",
            "/imp/api/auth/pair/exchange",
            &[
                ("Content-Type", "application/json"),
                ("X-Forwarded-For", &xff),
            ],
            Some(r#"{"code":"0000-0000"}"#),
        )
        .await;
        if bad.status == 429 {
            assert!(header_val(&bad.headers, "retry-after").is_some());
            saw_429 = true;
            break;
        }
        assert_eq!(bad.status, 401);
    }
    assert!(saw_429, "expected per-IP exponential backoff 429");

    // Distinct IPs complete the 5 failed attempts, burning target_code.
    for i in 0..5 {
        let ip = format!("198.51.100.{}", 120 + i);
        let bad = raw_http(
            addr,
            "POST",
            "/imp/api/auth/pair/exchange",
            &[
                ("Content-Type", "application/json"),
                ("X-Forwarded-For", &ip),
            ],
            Some(r#"{"code":"ZZZZ-ZZZZ"}"#),
        )
        .await;
        assert_eq!(bad.status, 401);
    }
    let burned = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/exchange",
        &[
            ("Content-Type", "application/json"),
            ("X-Forwarded-For", "198.51.100.200"),
        ],
        Some(&json!({ "code": target_code }).to_string()),
    )
    .await;
    assert_eq!(burned.status, 401, "burned code must fail: {}", burned.body());
    assert!(burned.body().contains("burned"), "{}", burned.body());
    assert!(!burned.body().contains(&target_code));

    srv.shutdown().await;
}

#[tokio::test]
async fn device_auth_only_remote_scopes_principal_binding_and_delete_revocation() {
    let (_tmp, db, auth_dir) = setup_dirs();

    // allow_remote = true with NO static auth_token succeeds when device_auth = true.
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.allow_remote = true;
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Static login is disabled (fails closed 401, never reports auth_required: false).
    let login = raw_http(
        addr,
        "POST",
        "/api/auth/login",
        &[("Content-Type", "application/json")],
        Some(r#"{"token":"anything"}"#),
    )
    .await;
    assert_eq!(login.status, 401, "{}", login.body());
    assert_eq!(raw_http(addr, "GET", "/api/version", &[], None).await.status, 401);

    let hello: Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/hello", &[], None).await.body()).unwrap();
    let instance_id = hello["instance_id"].as_str().unwrap().to_string();

    // Simulate `imp pair` opening devices.db out-of-band (owner for human:alice + read_only for human:owner).
    let cli_store = DeviceAuthStore::open(&auth_dir).unwrap();
    let alice_offer = cli_store
        .start_pairing(PairStartInput {
            principal: "human:alice".into(),
            scope: DeviceScope::Owner,
            label: Some("Alice Phone".into()),
            ttl_secs: DEFAULT_PAIR_TTL_SECS,
            base_url: None,
            instance_id: instance_id.clone(),
        })
        .unwrap();
    let ro_offer = cli_store
        .start_pairing(PairStartInput {
            principal: "human:owner".into(),
            scope: DeviceScope::ReadOnly,
            label: Some("Viewer Tablet".into()),
            ttl_secs: DEFAULT_PAIR_TTL_SECS,
            base_url: None,
            instance_id: instance_id.clone(),
        })
        .unwrap();

    // Exchange via QR code (alice) and short code (read_only).
    let alice_ex: Value = serde_json::from_str(
        raw_http(
            addr,
            "POST",
            "/api/auth/pair/exchange",
            &[("Content-Type", "application/json")],
            Some(&json!({ "code": alice_offer.qr_code, "platform": "android" }).to_string()),
        )
        .await
        .body(),
    )
    .unwrap();
    let alice_id = alice_ex["device_id"].as_str().unwrap().to_string();
    let alice_hdr = format!("Bearer {}", alice_ex["access_token"].as_str().unwrap());

    // GET /api/config reports auth_configured = true when only device_auth is enabled (no auth_token).
    let cfg_res = raw_http(
        addr,
        "GET",
        "/api/config",
        &[("Authorization", &alice_hdr)],
        None,
    )
    .await;
    assert_eq!(cfg_res.status, 200, "{}", cfg_res.body());
    let cfg_json: Value = serde_json::from_str(cfg_res.body()).unwrap();
    assert_eq!(cfg_json["runtime_summary"]["auth_configured"], json!(true));
    assert!(cfg_json["config"]["ui"].get("auth_token").is_none());

    let ro_ex: Value = serde_json::from_str(
        raw_http(
            addr,
            "POST",
            "/api/auth/pair/exchange",
            &[("Content-Type", "application/json")],
            Some(&json!({ "code": ro_offer.code, "platform": "ios" }).to_string()),
        )
        .await
        .body(),
    )
    .unwrap();
    let ro_id = ro_ex["device_id"].as_str().unwrap().to_string();
    let ro_hdr = format!("Bearer {}", ro_ex["access_token"].as_str().unwrap());

    // Principal binding: alice cannot escalate to human:owner, human, agent:lead, or store.
    for spoof in ["human:owner", "human", "agent:lead", "store"] {
        let r = raw_http(
            addr,
            "GET",
            "/api/version",
            &[
                ("Authorization", &alice_hdr),
                ("x-impromptu-principal", spoof),
            ],
            None,
        )
        .await;
        assert_eq!(r.status, 403, "spoof '{spoof}' must be 403: {}", r.body());
    }
    // Matching principal (or omitted) succeeds, and created node is owned by human:alice.
    let created = raw_http(
        addr,
        "POST",
        "/api/node",
        &[
            ("Authorization", &alice_hdr),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"id":"alice-note","kind":"note","body":{"text":"hi"}}"#),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.body());
    let created_j: Value = serde_json::from_str(created.body()).unwrap();
    assert_eq!(created_j["node"]["owner"], "human:alice", "{created_j}");
    assert_eq!(
        raw_http(
            addr,
            "GET",
            "/api/version",
            &[
                ("Authorization", &alice_hdr),
                ("x-impromptu-principal", "human:alice"),
            ],
            None,
        )
        .await
        .status,
        200
    );

    // read_only device can GET, POST /api/read, and bridge a session cookie.
    assert_eq!(
        raw_http(addr, "GET", "/api/version", &[("Authorization", &ro_hdr)], None)
            .await
            .status,
        200
    );
    let ro_read = raw_http(
        addr,
        "POST",
        "/api/read",
        &[
            ("Authorization", &ro_hdr),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"Node":{"id":"alice-note"}}"#),
    )
    .await;
    assert_eq!(ro_read.status, 200, "{}", ro_read.body());
    let ro_sess = raw_http(
        addr,
        "POST",
        "/api/auth/session",
        &[("Authorization", &ro_hdr)],
        None,
    )
    .await;
    assert_eq!(ro_sess.status, 200, "{}", ro_sess.body());
    let ro_cookie = format!(
        "imp_ui_session={}",
        extract_cookie_pair(&ro_sess.headers, "imp_ui_session")
            .unwrap()
            .0
    );

    // read_only device CANNOT mutate (via Bearer OR session cookie), even with x-impromptu-principal.
    for (method, path, body) in [
        ("POST", "/api/node", r#"{"kind":"note","body":{"text":"nope"}}"#),
        ("POST", "/api/reply", r#"{"body":"nope"}"#),
        ("POST", "/api/auth/pair/start", r#"{}"#),
        ("POST", "/api/blobs?filename=x.txt", "nope"),
        ("DELETE", &format!("/api/auth/devices/{alice_id}"), ""),
    ] {
        for auth in [("Authorization", ro_hdr.as_str()), ("Cookie", ro_cookie.as_str())] {
            let resp = raw_http(
                addr,
                method,
                path,
                &[
                    auth,
                    ("x-impromptu-principal", "human:owner"),
                    ("Content-Type", "application/json"),
                ],
                (!body.is_empty()).then_some(body),
            )
            .await;
            assert_eq!(
                resp.status, 403,
                "read_only {method} {path} via {} must be 403: {}",
                auth.0,
                resp.body()
            );
        }
    }

    // read_only GET /api/auth/devices sees only itself.
    let ro_list: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/auth/devices", &[("Authorization", &ro_hdr)], None)
            .await
            .body(),
    )
    .unwrap();
    let ro_devs = ro_list["devices"].as_array().unwrap();
    assert_eq!(ro_devs.len(), 1);
    assert_eq!(ro_devs[0]["device_id"], ro_id);

    // Malformed / duplicate / unknown Authorization headers fail closed (never fall back to cookie).
    let (dup_status, _, dup_body) = send_raw_http_bytes(
        addr,
        format!(
            "GET /api/version HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {ro_hdr}\r\nAuthorization: {ro_hdr}\r\nCookie: {ro_cookie}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(dup_status, 401);
    assert!(!dup_body.contains(&ro_hdr));
    for bad_auth in ["Basic dXNlcjpwYXNz", "Bearer", "Bearer a b", "Bearer unknown-secret-xyz"] {
        let r = raw_http(
            addr,
            "GET",
            "/api/version",
            &[("Authorization", bad_auth), ("Cookie", &ro_cookie)],
            None,
        )
        .await;
        assert_eq!(r.status, 401, "bad auth '{bad_auth}' must not fall back to cookie");
        assert!(!r.body().contains("unknown-secret-xyz"));
    }

    // read_only device CAN self-revoke (Disconnect & Revoke), closing its live SSE while leaving alice alive.
    let (ro_sse, _) = open_sse_stream(addr, "/api/events", &format!("Authorization: {ro_hdr}")).await;
    let (mut alice_sse, _) =
        open_sse_stream(addr, "/api/events", &format!("Authorization: {alice_hdr}")).await;
    let self_del = raw_http(
        addr,
        "DELETE",
        &format!("/api/auth/devices/{ro_id}"),
        &[("Cookie", &ro_cookie)],
        None,
    )
    .await;
    assert_eq!(self_del.status, 200, "{}", self_del.body());
    assert!(
        extract_cookie_pair(&self_del.headers, "imp_ui_session")
            .is_some_and(|(v, h)| v.is_empty() && h.contains("Max-Age=0"))
    );
    assert_sse_closes_promptly(ro_sse, "self-revoked read_only").await;
    assert_eq!(
        raw_http(addr, "GET", "/api/version", &[("Authorization", &ro_hdr)], None)
            .await
            .status,
        401
    );
    // Alice's API and SSE remain open.
    assert_eq!(
        raw_http(addr, "GET", "/api/version", &[("Authorization", &alice_hdr)], None)
            .await
            .status,
        200
    );
    let mut probe = [0u8; 64];
    let alice_probe =
        tokio::time::timeout(Duration::from_millis(200), alice_sse.read(&mut probe)).await;
    assert!(
        !matches!(alice_probe, Ok(Ok(0))),
        "revoking ro device must not close alice's SSE stream"
    );

    // Cross-process revocation via cli_store revokes alice's API immediately and closes SSE within poll window.
    cli_store.revoke_device(&alice_id).unwrap();
    assert_eq!(
        raw_http(addr, "GET", "/api/version", &[("Authorization", &alice_hdr)], None)
            .await
            .status,
        401
    );
    assert_sse_closes_promptly(alice_sse, "externally revoked alice").await;

    srv.shutdown().await;
}

#[tokio::test]
async fn bearer_vs_cookie_csrf_cors_preflight_and_private_blob_caching() {
    let (_tmp, db, auth_dir) = setup_dirs();
    let tok = "csrf-cors-secret-tok";
    let bearer = format!("Bearer {tok}");
    let cookie = format!("imp_ui_auth={tok}");

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.allow_remote = true;
    cfg.auth_token = Some(tok.into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir);
    cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    cfg.cors_origins = vec!["https://Shell.Example.COM:443".into()];
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // 1. CORS preflight: allowlisted built-in + configured origins -> 204, no Allow-Credentials.
    for origin in [
        "capacitor://localhost",
        "https://appassets.androidplatform.net",
        "https://shell.example.com",
    ] {
        let pf = raw_http(
            addr,
            "OPTIONS",
            "/api/read",
            &[
                ("Origin", origin),
                ("Access-Control-Request-Method", "POST"),
                (
                    "Access-Control-Request-Headers",
                    "Authorization, Content-Type, Last-Event-ID, Idempotency-Key",
                ),
            ],
            None,
        )
        .await;
        assert_eq!(pf.status, 204, "preflight for {origin} failed: {}", pf.body());
        assert_eq!(header_val(&pf.headers, "access-control-allow-origin"), Some(origin));
        assert!(header_val(&pf.headers, "access-control-allow-credentials").is_none());
        assert!(header_vals(&pf.headers, "vary")
            .iter()
            .any(|v| v.to_ascii_lowercase().contains("origin")));
    }

    // Disallowed origin, null origin, or disallowed header -> 403 without ACAO.
    for (origin, req_hdr) in [
        ("https://evil.example", "Authorization"),
        ("null", "Authorization"),
        ("capacitor://localhost", "X-Evil-Header"),
    ] {
        let pf = raw_http(
            addr,
            "OPTIONS",
            "/api/read",
            &[
                ("Origin", origin),
                ("Access-Control-Request-Method", "POST"),
                ("Access-Control-Request-Headers", req_hdr),
            ],
            None,
        )
        .await;
        assert_eq!(pf.status, 403, "expected 403 for ({origin}, {req_hdr})");
        assert!(header_val(&pf.headers, "access-control-allow-origin").is_none());
    }

    // Discovery /.well-known/impromptu returns ACAO + Expose-Headers for allowlisted origin,
    // never for disallowed origin, and never on cookie-bearing requests or /plugin-assets/*.
    let wk = raw_http(
        addr,
        "GET",
        "/.well-known/impromptu",
        &[("Origin", "https://shell.example.com")],
        None,
    )
    .await;
    assert_eq!(wk.status, 200);
    assert_eq!(
        header_val(&wk.headers, "access-control-allow-origin"),
        Some("https://shell.example.com")
    );
    let exposed = header_val(&wk.headers, "access-control-expose-headers").unwrap_or("");
    for h in [
        "x-imp-store-uid",
        "x-imp-store-schema-version",
        "x-imp-store-floor-seq",
        "x-imp-store-seq",
    ] {
        assert!(exposed.contains(h), "missing exposed header {h} in '{exposed}'");
    }
    let wk_cookie = raw_http(
        addr,
        "GET",
        "/.well-known/impromptu",
        &[("Origin", "capacitor://localhost"), ("Cookie", &cookie)],
        None,
    )
    .await;
    assert!(header_val(&wk_cookie.headers, "access-control-allow-origin").is_none());

    // 2. Cookie-less Bearer mutation succeeds from capacitor://localhost; expired/invalid Bearer gets 401 (with ACAO).
    let ok_bearer = raw_http(
        addr,
        "POST",
        "/api/node",
        &[
            ("Host", "remote.example"),
            ("Origin", "capacitor://localhost"),
            ("Authorization", &bearer),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"id":"cap-n1","kind":"note","body":{"text":"from-cap"}}"#),
    )
    .await;
    assert_eq!(ok_bearer.status, 201, "{}", ok_bearer.body());
    assert_eq!(
        header_val(&ok_bearer.headers, "access-control-allow-origin"),
        Some("capacitor://localhost")
    );

    let bad_bearer = raw_http(
        addr,
        "POST",
        "/api/node",
        &[
            ("Host", "remote.example"),
            ("Origin", "capacitor://localhost"),
            ("Authorization", "Bearer expired-token"),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"kind":"note","body":{"text":"no"}}"#),
    )
    .await;
    assert_eq!(bad_bearer.status, 401);
    assert_eq!(
        header_val(&bad_bearer.headers, "access-control-allow-origin"),
        Some("capacitor://localhost")
    );

    // 3. Cookie mutations stay strictly same-origin (reject capacitor://, https://localhost on remote,
    //    internal upstream Host when trusted X-Forwarded-Host is set, null, and Bearer+Cookie).
    for hdrs in [
        vec![
            ("Host", "remote.example"),
            ("Origin", "capacitor://localhost"),
            ("Cookie", cookie.as_str()),
        ],
        vec![
            ("Host", "remote.example"),
            ("Origin", "https://localhost"),
            ("Cookie", cookie.as_str()),
        ],
        vec![
            ("Host", "127.0.0.1:7700"),
            ("X-Forwarded-Host", "lab.example.com"),
            ("Origin", "http://127.0.0.1:7700"),
            ("Cookie", cookie.as_str()),
        ],
        vec![
            ("Host", "remote.example"),
            ("Origin", "null"),
            ("Cookie", cookie.as_str()),
        ],
        vec![
            ("Host", "remote.example"),
            ("Origin", "capacitor://localhost"),
            ("Authorization", bearer.as_str()),
            ("Cookie", cookie.as_str()),
        ],
    ] {
        let r = raw_http(
            addr,
            "POST",
            "/api/node",
            &hdrs,
            Some(r#"{"kind":"note","body":{"text":"csrf"}}"#),
        )
        .await;
        assert_eq!(r.status, 403, "expected 403 for {hdrs:?}, got {}", r.status);
    }

    // pair/exchange & token reject evil Origin and cookie-bearing cross-origin Origin.
    for path in ["/api/auth/pair/exchange", "/api/auth/token"] {
        assert_eq!(
            raw_http(
                addr,
                "POST",
                path,
                &[("Origin", "https://evil.example"), ("Content-Type", "application/json")],
                Some("{}"),
            )
            .await
            .status,
            403
        );
        assert_eq!(
            raw_http(
                addr,
                "POST",
                path,
                &[
                    ("Origin", "capacitor://localhost"),
                    ("Cookie", "other=1"),
                    ("Content-Type", "application/json"),
                ],
                Some("{}"),
            )
            .await
            .status,
            403
        );
    }

    // 4. GET /api/blobs/{id} emits Cache-Control: private, max-age=31536000, immutable.
    let up = raw_http(
        addr,
        "POST",
        "/api/blobs?filename=secret.txt",
        &[("Authorization", &bearer), ("Content-Type", "text/plain")],
        Some("private attachment body"),
    )
    .await;
    assert_eq!(up.status, 201, "{}", up.body());
    let blob_url = serde_json::from_str::<Value>(up.body()).unwrap()["url"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(raw_http(addr, "GET", &blob_url, &[], None).await.status, 401);
    let got = raw_http(addr, "GET", &blob_url, &[("Authorization", &bearer)], None).await;
    assert_eq!(got.status, 200);
    assert_eq!(
        header_val(&got.headers, "cache-control"),
        Some("private, max-age=31536000, immutable")
    );
    assert_eq!(got.body(), "private attachment body");

    srv.shutdown().await;
}

#[tokio::test]
async fn auth_dir_fail_closed_config_conflicts_and_store_isolation() {
    let (tmp, db, auth_dir) = setup_dirs();
    let store_dir = db.parent().unwrap().to_path_buf();

    // 1. Explicit auth_dir equal to or nested inside store.db parent fails closed.
    for bad_dir in [store_dir.clone(), store_dir.join("auth")] {
        let mut cfg = ServerConfig::new(&db);
        cfg.port = 0;
        cfg.device_auth = true;
        cfg.auth_dir = Some(bad_dir);
        let err = start_server(cfg).await.err().expect("must reject auth_dir inside store tree");
        assert!(err.contains("outside mounted store parent directory"), "{err}");
    }

    // 2. Implicit default auth_dir inside store.db parent fails closed when device_auth = true
    //    even on a loopback server with no auth_token and no trusted_proxies (no ephemeral fallback).
    if let Some(def_parent) = default_auth_dir().parent() {
        let mut cfg = ServerConfig::new(def_parent.join("never-created-m1-2-store.db"));
        cfg.bind = "127.0.0.1".into();
        cfg.port = 0;
        cfg.allow_remote = false;
        cfg.auth_token = None;
        cfg.device_auth = true;
        cfg.auth_dir = None;
        let err = start_server(cfg)
            .await
            .err()
            .expect("device_auth must refuse implicit auth_dir inside store parent");
        assert!(err.contains("outside mounted store parent directory"), "{err}");
    }

    // 3. device_auth conflicts with allow_unauthenticated; wildcard cors_origins rejected.
    let mut conflict = ServerConfig::new(&db);
    conflict.port = 0;
    conflict.device_auth = true;
    conflict.allow_unauthenticated = true;
    conflict.auth_dir = Some(auth_dir.clone());
    assert!(start_server(conflict)
        .await
        .err()
        .is_some_and(|e| e.contains("conflicting [ui].device_auth")));

    let mut bad_cors = ServerConfig::new(&db);
    bad_cors.port = 0;
    bad_cors.auth_dir = Some(auth_dir.clone());
    bad_cors.cors_origins = vec!["*".into()];
    assert!(start_server(bad_cors).await.is_err());

    // 4. Disabled device_auth returns 404 on /api/auth/pair/* and omits device_pair capability,
    //    and unauthenticated server still enforces CSRF even when a fake Bearer header is sent.
    let mut off_cfg = ServerConfig::new(&db);
    off_cfg.port = 0;
    off_cfg.auth_dir = Some(auth_dir.clone());
    off_cfg.poll_ms = 25;
    let off_srv = start_server(off_cfg).await.unwrap();
    let off_addr = off_srv.addr();
    assert_eq!(
        raw_http(off_addr, "POST", "/api/auth/pair/exchange", &[], Some("{}")).await.status,
        404
    );
    let off_cfg_res = raw_http(off_addr, "GET", "/api/config", &[], None).await;
    assert_eq!(off_cfg_res.status, 200, "{}", off_cfg_res.body());
    let off_cfg_json: Value = serde_json::from_str(off_cfg_res.body()).unwrap();
    assert_eq!(off_cfg_json["runtime_summary"]["auth_configured"], json!(false));
    assert_eq!(
        raw_http(
            off_addr,
            "POST",
            "/api/node",
            &[
                ("Origin", "https://evil.example"),
                ("Authorization", "Bearer unverified-fake"),
            ],
            Some(r#"{"kind":"note","body":{"text":"no"}}"#),
        )
        .await
        .status,
        403
    );
    off_srv.shutdown().await;

    // 5. store/read, store/open_sibling, and store/file_action cannot see devices.db.
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.device_auth = true;
    cfg.auth_token = Some("iso-tok".into());
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    let offer: Value = serde_json::from_str(
        raw_http(
            addr,
            "POST",
            "/api/auth/pair/start",
            &[
                ("Authorization", "Bearer iso-tok"),
                ("Content-Type", "application/json"),
            ],
            Some(r#"{"label":"Isolated"}"#),
        )
        .await
        .body(),
    )
    .unwrap();
    let pairing_id = offer["pairing_id"].as_str().unwrap().to_string();

    let store = impromptu_store::open_store_path(&db).unwrap();
    let real_devices_db = auth_dir.join(DEVICES_DB_FILENAME);
    let real_before = std::fs::read(&real_devices_db).unwrap();
    assert!(!store_dir.join(DEVICES_DB_FILENAME).exists());

    // store/file_action cannot read or check existence of devices.db inside or outside store_dir.
    for rel in [
        "devices.db",
        "auth/devices.db",
        "../auth/devices.db",
        &real_devices_db.to_string_lossy(),
    ] {
        match store.file_action(rel, StoreFileAction::Read) {
            Err(_) | Ok(StoreFileResult::Bytes { data: None }) => {}
            other => panic!("store/file_action Read({rel}) leaked data: {other:?}"),
        }
        match store.file_action(rel, StoreFileAction::Exists) {
            Err(_) | Ok(StoreFileResult::Exists { exists: false }) => {}
            other => panic!("store/file_action Exists({rel}) saw devices.db: {other:?}"),
        }
    }

    // store/open_sibling cannot traverse to ../auth/devices.db or an absolute path; opening a
    // bare "devices.db" sibling only yields an unrelated empty Store inside store_dir and never
    // reads or modifies <auth_dir>/devices.db.
    assert!(store.open_sibling("../auth/devices.db").is_err());
    assert!(store
        .open_sibling(&real_devices_db.to_string_lossy())
        .is_err());
    if let Some(sib) = store.open_sibling("devices.db").unwrap() {
        for table in ["devices", "pairings", "device_auth", "sessions", "access_tokens"] {
            assert!(sib
                .read(StoreRead::TableQuery {
                    table: table.into(),
                    query: TableQuery {
                        limit: Some(10),
                        ..Default::default()
                    },
                })
                .is_err());
        }
        let sib_nodes = sib
            .read(StoreRead::Nodes {
                owner: None,
                tags: Vec::new(),
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                order_by: None,
                limit: Some(100),
            })
            .unwrap();
        assert!(!format!("{sib_nodes:?}").contains(&pairing_id));
    }
    assert_eq!(std::fs::read(&real_devices_db).unwrap(), real_before);

    // store/read (and POST /api/read) cannot see any devices/pairings table or pairing record.
    for table in ["devices", "pairings", "device_auth", "sessions", "access_tokens"] {
        let res = store.read(StoreRead::TableQuery {
            table: table.into(),
            query: TableQuery {
                limit: Some(10),
                ..Default::default()
            },
        });
        assert!(res.is_err(), "unexpected table '{table}' visible in store/read: {res:?}");
    }
    let nodes_read = raw_http(
        addr,
        "POST",
        "/api/read",
        &[
            ("Authorization", "Bearer iso-tok"),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"Nodes":{"limit":100}}"#),
    )
    .await;
    assert_eq!(nodes_read.status, 200, "{}", nodes_read.body());
    assert!(!nodes_read.body().contains(&pairing_id));

    // Also verify POST /api/store refuses switching to a store whose parent contains auth_dir.
    let parent_db = tmp.path().join("enclosing.db");
    let _ = impromptu_store::open_store_path(&parent_db).unwrap();
    let sw = raw_http(
        addr,
        "POST",
        "/api/store",
        &[
            ("Authorization", "Bearer iso-tok"),
            ("Content-Type", "application/json"),
        ],
        Some(&json!({ "path": parent_db.to_string_lossy() }).to_string()),
    )
    .await;
    assert_eq!(sw.status, 400, "{}", sw.body());

    // Also verify settings catalog marks auth_dir, trusted_proxies, device_auth, cors_origins one-way.
    let settings_resp = raw_http(
        addr,
        "GET",
        "/api/settings",
        &[("Authorization", "Bearer iso-tok")],
        None,
    )
    .await;
    assert_eq!(settings_resp.status, 200, "{}", settings_resp.body());
    let sj: Value = serde_json::from_str(settings_resp.body()).unwrap();
    let mut doors = std::collections::BTreeMap::new();
    if let Some(sections) = sj["sections"].as_array() {
        for sec in sections {
            if let Some(fields) = sec["fields"].as_array() {
                for f in fields {
                    if let (Some(p), Some(d)) = (f["path"].as_str(), f["door"].as_str()) {
                        doors.insert(p.to_string(), d.to_string());
                    }
                }
            }
        }
    }
    for key in [
        "ui.auth_dir",
        "ui.trusted_proxies",
        "ui.device_auth",
        "ui.cors_origins",
    ] {
        assert_eq!(
            doors.get(key).map(String::as_str),
            Some("one-way"),
            "expected {key} door=one-way, got {:?}",
            doors.get(key)
        );
    }

    srv.shutdown().await;
}

async fn read_sse_until(stream: &mut TcpStream, buf: &mut String, needles: &[&str], label: &str) {
    let mut chunk = vec![0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while !needles.iter().all(|n| buf.contains(n)) {
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .unwrap_or_else(|_| {
                panic!("timed out waiting for SSE '{label}' needles {needles:?}; got:\n{buf}")
            })
            .unwrap();
        assert!(
            n > 0,
            "SSE stream '{label}' closed before needles {needles:?}; got:\n{buf}"
        );
        buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
    }
}

fn cookie_has_attr(set_cookie: &str, attr: &str) -> bool {
    set_cookie
        .split(';')
        .skip(1)
        .any(|part| part.trim().eq_ignore_ascii_case(attr))
}

#[tokio::test]
async fn ios_local_oss_host_pairing_sse_reconnect_approvals_and_ota_headers_e2e() {
    let (_tmp, db, auth_dir) = setup_dirs();
    let static_tok = "ios-e2e-operator-secret-6869";
    let static_hdr = format!("Bearer {static_tok}");

    // 1. Non-loopback LAN/Tailscale bind guards fail closed with zero unauthenticated exposure.
    {
        let mut cfg = ServerConfig::new(&db);
        cfg.bind = "0.0.0.0".into();
        cfg.port = 0;
        cfg.allow_remote = false;
        cfg.auth_token = Some(static_tok.into());
        cfg.auth_dir = Some(auth_dir.clone());
        let err = start_server(cfg).await.err().expect("must reject without --allow-remote");
        assert!(err.contains("--allow-remote"), "unexpected error: {err}");

        let mut cfg = ServerConfig::new(&db);
        cfg.bind = "0.0.0.0".into();
        cfg.port = 0;
        cfg.allow_remote = true;
        cfg.auth_token = None;
        cfg.device_auth = false;
        cfg.auth_dir = Some(auth_dir.clone());
        assert!(
            start_server(cfg).await.is_err(),
            "must reject non-loopback bind without auth_token or device_auth"
        );

        let mut cfg = ServerConfig::new(&db);
        cfg.bind = "0.0.0.0".into();
        cfg.port = 0;
        cfg.allow_remote = true;
        cfg.device_auth = true;
        cfg.allow_unauthenticated = true;
        cfg.auth_dir = Some(auth_dir.clone());
        assert!(
            start_server(cfg).await.is_err(),
            "must reject conflicting device_auth and allow_unauthenticated"
        );
    }

    // 2. When device_auth is disabled, /api/hello omits `device_pair` (so Zone A blocks
    //    confirmation before POST /api/auth/pair/exchange returns 404).
    {
        let mut cfg = ServerConfig::new(&db);
        cfg.port = 0;
        cfg.auth_token = Some(static_tok.into());
        cfg.device_auth = false;
        cfg.auth_dir = Some(auth_dir.clone());
        let srv = start_server(cfg).await.unwrap();
        let addr = srv.addr();
        let hello = raw_http(
            addr,
            "GET",
            "/api/hello",
            &[("Origin", "capacitor://localhost")],
            None,
        )
        .await;
        assert_eq!(hello.status, 200, "{}", hello.body());
        let hj: Value = serde_json::from_str(hello.body()).unwrap();
        let modes = hj["auth_modes"].as_array().unwrap();
        assert!(!modes.iter().any(|m| m == "device_pair"), "{modes:?}");
        let ex = raw_http(
            addr,
            "POST",
            "/api/auth/pair/exchange",
            &[
                ("Content-Type", "application/json"),
                ("Origin", "capacitor://localhost"),
            ],
            Some(r#"{"code":"k7m4p9q2","device_label":"iPhone","platform":"ios","app_version":"0.0.1420"}"#),
        )
        .await;
        assert_eq!(ex.status, 404, "{}", ex.body());
        srv.shutdown().await;
    }

    // 3. Boot a live OSS server bound to 0.0.0.0 with --allow-remote + auth_token + device_auth
    //    and loopback trusted_proxies (simulating both LAN HTTP and Tailscale Serve HTTPS).
    let mut cfg = ServerConfig::new(&db);
    cfg.bind = "0.0.0.0".into();
    cfg.port = 0;
    cfg.allow_remote = true;
    cfg.auth_token = Some(static_tok.into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], srv.addr().port()));

    // Unauthenticated LAN access fails closed; /plugin-assets/* stays authenticated and
    // /ui-bundle/ is not exposed unauthenticated.
    for path in [
        "/api/events",
        "/api/agents/events",
        "/api/inbox",
        "/api/version",
        "/api/tasks",
        "/plugin-assets/workbench/nonexistent.js",
    ] {
        let r = raw_http(addr, "GET", path, &[], None).await;
        assert_eq!(r.status, 401, "expected 401 for unauthenticated {path}, got {}", r.status);
    }
    let unauth_bundle = raw_http(addr, "GET", "/ui-bundle/ui-bundle-manifest.json", &[], None).await;
    assert_ne!(unauth_bundle.status, 200);

    // 4. Zone A discovery CORS (`capacitor://localhost`) covers /.well-known/impromptu,
    //    /api/hello, and /readyz without ever setting Access-Control-Allow-Credentials,
    //    and withholds ACAO on cookie-bearing requests.
    for path in ["/.well-known/impromptu", "/api/hello", "/readyz"] {
        let pre = raw_http(
            addr,
            "OPTIONS",
            path,
            &[
                ("Origin", "capacitor://localhost"),
                ("Access-Control-Request-Method", "GET"),
            ],
            None,
        )
        .await;
        assert_eq!(pre.status, 204, "preflight {path}: {}", pre.headers);
        assert_eq!(
            header_val(&pre.headers, "access-control-allow-origin"),
            Some("capacitor://localhost"),
            "preflight {path}"
        );
        assert!(header_val(&pre.headers, "access-control-allow-credentials").is_none());

        let get = raw_http(
            addr,
            "GET",
            path,
            &[("Origin", "capacitor://localhost")],
            None,
        )
        .await;
        assert_eq!(get.status, 200, "GET {path}: {}", get.body());
        assert_eq!(
            header_val(&get.headers, "access-control-allow-origin"),
            Some("capacitor://localhost"),
            "GET {path}"
        );
        assert!(header_val(&get.headers, "access-control-allow-credentials").is_none());
    }
    let readyz_cookie = raw_http(
        addr,
        "GET",
        "/readyz",
        &[
            ("Origin", "capacitor://localhost"),
            ("Cookie", "imp_ui_session=probe"),
        ],
        None,
    )
    .await;
    assert_eq!(readyz_cookie.status, 200);
    assert!(header_val(&readyz_cookie.headers, "access-control-allow-origin").is_none());

    let hello: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/hello", &[], None).await.body(),
    )
    .unwrap();
    let instance_id = hello["instance_id"].as_str().unwrap().to_string();

    // 5. Pair owner iPhone via QR URI code and read_only iPad via 8-char Crockford short code.
    let pair_owner = raw_http(
        addr,
        "POST",
        "/api/auth/pair/start",
        &[
            ("Authorization", &static_hdr),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"label":"iPhone Owner","ttl_secs":300,"scope":"owner"}"#),
    )
    .await;
    assert_eq!(pair_owner.status, 200, "{}", pair_owner.body());
    let owner_offer: Value = serde_json::from_str(pair_owner.body()).unwrap();
    let qr_uri = owner_offer["qr_uri"].as_str().unwrap();
    let qr_code = owner_offer["qr_code"].as_str().unwrap();
    assert!(qr_uri.starts_with("impromptu://pair?v=1&url="), "{qr_uri}");
    assert!(qr_uri.contains(&format!("&code={qr_code}&iid={instance_id}")), "{qr_uri}");

    let ex_owner = raw_http(
        addr,
        "POST",
        "/api/auth/pair/exchange",
        &[
            ("Content-Type", "application/json"),
            ("Origin", "capacitor://localhost"),
            ("X-Forwarded-For", "192.168.1.50"),
        ],
        Some(
            &json!({
                "code": qr_code,
                "device_label": "iPhone Owner",
                "platform": "ios",
                "app_version": "0.0.1420"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(ex_owner.status, 200, "{}", ex_owner.body());
    let owner_pair: Value = serde_json::from_str(ex_owner.body()).unwrap();
    let owner_dev_id = owner_pair["device_id"].as_str().unwrap().to_string();
    let owner_a0 = owner_pair["access_token"].as_str().unwrap().to_string();
    let owner_r0 = owner_pair["refresh_token"].as_str().unwrap().to_string();

    let pair_ro = raw_http(
        addr,
        "POST",
        "/api/auth/pair/start",
        &[
            ("Authorization", &static_hdr),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"label":"iPad Viewer","ttl_secs":300,"scope":"read_only"}"#),
    )
    .await;
    assert_eq!(pair_ro.status, 200, "{}", pair_ro.body());
    let ro_short = serde_json::from_str::<Value>(pair_ro.body()).unwrap()["code"]
        .as_str()
        .unwrap()
        .replace('-', "")
        .to_ascii_lowercase();
    let ex_ro = raw_http(
        addr,
        "POST",
        "/api/auth/pair/exchange",
        &[
            ("Content-Type", "application/json"),
            ("Origin", "capacitor://localhost"),
            ("X-Forwarded-For", "192.168.1.51"),
        ],
        Some(
            &json!({
                "code": ro_short,
                "device_label": "iPad Viewer",
                "platform": "ios",
                "app_version": "0.0.1420"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(ex_ro.status, 200, "{}", ex_ro.body());
    let ro_a0 = serde_json::from_str::<Value>(ex_ro.body()).unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    // 6. Verify imp_ui_session `Secure` attribute matrix across LAN HTTP vs Tailscale HTTPS.
    let mint_session = |token: String, host: String, extra: String| async move {
        let req = format!(
            "POST /api/auth/session HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let (status, hdrs, body) = send_raw_http_bytes(addr, req.as_bytes()).await;
        assert_eq!(status, 200, "session for Host={host}: {body}");
        let (val, sc) = extract_cookie_pair(&hdrs, "imp_ui_session")
            .unwrap_or_else(|| panic!("missing imp_ui_session for Host={host}: {hdrs}"));
        assert!(cookie_has_attr(sc, "HttpOnly"), "{sc}");
        assert!(cookie_has_attr(sc, "SameSite=Lax"), "{sc}");
        assert!(cookie_has_attr(sc, "Path=/"), "{sc}");
        (val.to_string(), sc.to_string())
    };
    for (host, extra, expect_secure) in [
        ("192.168.1.10:7700", "", false),
        ("box.local:7700", "", false),
        ("macbook:7700", "", false),
        ("app.localhost:7700", "", false),
        ("[fc00::1]:7700", "", false),
        ("[fc::1]:7700", "", true),
        ("100.64.0.1:7700", "", true),
        ("box.tail1234.ts.net", "", true),
        (
            "127.0.0.1:7700",
            "X-Forwarded-Host: box.tail1234.ts.net\r\nX-Forwarded-Proto: https\r\n",
            true,
        ),
        ("macbook:7700", "X-Forwarded-Proto: https\r\n", true),
    ] {
        let (_, sc) = mint_session(owner_a0.clone(), host.into(), extra.into()).await;
        assert_eq!(
            cookie_has_attr(&sc, "Secure"),
            expect_secure,
            "Host={host} extra={extra:?} -> {sc}"
        );
    }

    let (owner_sess0, _) = mint_session(owner_a0.clone(), "macbook:7700".into(), String::new()).await;
    let (ro_sess0, _) = mint_session(ro_a0.clone(), "macbook:7700".into(), String::new()).await;
    let owner_cookie0 = format!("imp_ui_session={owner_sess0}");
    let ro_cookie0 = format!("imp_ui_session={ro_sess0}");

    // 7. Connected-Mode UI hot-reload endpoints work with cookie-only auth.
    let ver_resp = raw_http(addr, "GET", "/api/version", &[("Cookie", &owner_cookie0)], None).await;
    assert_eq!(ver_resp.status, 200, "{}", ver_resp.body());
    let ver_j: Value = serde_json::from_str(ver_resp.body()).unwrap();
    let asset_hash = ver_j["asset_manifest_hash"]
        .as_str()
        .or_else(|| ver_j["ui_version"].as_str())
        .expect("asset_manifest_hash or ui_version in /api/version");
    assert_eq!(asset_hash.len(), 16, "unexpected /api/version: {ver_j}");

    let shell_resp = raw_http(addr, "GET", "/shell.html", &[("Cookie", &owner_cookie0)], None).await;
    assert_eq!(shell_resp.status, 200);
    let shell_cc = header_val(&shell_resp.headers, "cache-control").unwrap_or("");
    assert!(!shell_cc.contains("no-store"), "/shell.html must stay cacheable for iOS warm: {shell_cc}");
    assert!(header_val(&shell_resp.headers, "etag").is_some(), "{}", shell_resp.headers);

    let theme_resp = raw_http(
        addr,
        "GET",
        &format!("/assets/{asset_hash}/ui/theme.css"),
        &[("Cookie", &owner_cookie0)],
        None,
    )
    .await;
    assert_eq!(theme_resp.status, 200);
    let theme_cc = header_val(&theme_resp.headers, "cache-control").unwrap_or("");
    assert!(theme_cc.contains("immutable"), "expected immutable asset header, got: {theme_cc}");

    let sessions_resp = raw_http(
        addr,
        "GET",
        "/api/agents/sessions",
        &[("Cookie", &owner_cookie0)],
        None,
    )
    .await;
    assert_eq!(sessions_resp.status, 200, "{}", sessions_resp.body());

    // 8. Cookie-only SSE /api/events (no Authorization header, simulating WKWebView EventSource)
    //    streams mixed AGY + Claude agent updates and a pending tool_access_request Inbox item,
    //    and is never gzip-compressed even when Accept-Encoding: gzip is sent.
    let (mut sse1, mut sse1_buf) = open_sse_stream(
        addr,
        "/api/events",
        &format!("Accept-Encoding: gzip\r\nCookie: {owner_cookie0}"),
    )
    .await;
    let sse1_hdrs = sse1_buf.split("\r\n\r\n").next().unwrap().to_ascii_lowercase();
    assert!(sse1_hdrs.contains("text/event-stream"), "{sse1_hdrs}");
    assert!(!sse1_hdrs.contains("content-encoding: gzip"), "{sse1_hdrs}");

    let store = impromptu_store::open_store_path(&db).unwrap();
    let agy_caller = Caller::new("agent:agy-1");
    let claude_caller = Caller::new("agent:claude-1");
    let owner_caller = Caller::new("human:owner");
    store
        .commit_as(
            &agy_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg_agy_live_1".into()),
                tags: vec!["message".into()],
                owner: "agent:agy-1".into(),
                body: json!({
                    "runtime": "agy",
                    "session_id": "sess-agy-1",
                    "text": "AGY live planning update"
                }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &claude_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg_claude_live_1".into()),
                tags: vec!["message".into()],
                owner: "agent:claude-1".into(),
                body: json!({
                    "runtime": "claude",
                    "session_id": "sess-claude-1",
                    "text": "Claude live diff update"
                }),
            }],
        )
        .unwrap();
    let online_commit = store
        .commit_as(
            &owner_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox_aod_agy_1".into()),
                tags: vec!["inbox".into()],
                owner: "human:owner".into(),
                body: json!({
                    "kind": "tool_access_request",
                    "inbox_kind": "tool_access_request",
                    "blocked_kind": "tool_access_request",
                    "status": "pending",
                    "principal": "agy-1",
                    "tool": "run_shell",
                    "scope": "exec:cargo test",
                    "reason": "Run crate tests from AGY session",
                    "choices": ["allow_once", "allow_session", "amend", "deny"]
                }),
            }],
        )
        .unwrap();
    read_sse_until(
        &mut sse1,
        &mut sse1_buf,
        &["msg_agy_live_1", "msg_claude_live_1", "inbox_aod_agy_1"],
        "live mixed AGY/Claude + inbox",
    )
    .await;
    let suspend_cursor = online_commit.head_seq;
    assert!(suspend_cursor > 0);

    // 9. Simulate iOS background suspend (drop stale SSE), commit mixed AGY/Claude output +
    //    a second Inbox approval while offline, then rotate tokens + refresh imp_ui_session
    //    and resume via Last-Event-ID and ?since_seq= with zero missed events.
    drop(sse1);
    store
        .commit_as(
            &claude_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg_claude_offline_2".into()),
                tags: vec!["message".into()],
                owner: "agent:claude-1".into(),
                body: json!({
                    "runtime": "claude",
                    "session_id": "sess-claude-1",
                    "text": "Claude output while iOS suspended"
                }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &agy_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("msg_agy_offline_2".into()),
                tags: vec!["message".into()],
                owner: "agent:agy-1".into(),
                body: json!({
                    "runtime": "agy",
                    "session_id": "sess-agy-1",
                    "text": "AGY output while iOS suspended"
                }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &owner_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox_aod_claude_2".into()),
                tags: vec!["inbox".into()],
                owner: "human:owner".into(),
                body: json!({
                    "kind": "tool_access_request",
                    "inbox_kind": "tool_access_request",
                    "blocked_kind": "tool_access_request",
                    "status": "pending",
                    "principal": "claude-1",
                    "tool": "run_shell",
                    "scope": "exec:rm -rf /tmp/scratch",
                    "reason": "Clean scratch dir from Claude session",
                    "choices": ["allow_once", "allow_session", "amend", "deny"]
                }),
            }],
        )
        .unwrap();

    let rot = raw_http(
        addr,
        "POST",
        "/api/auth/token",
        &[
            ("Content-Type", "application/json"),
            ("Origin", "capacitor://localhost"),
            ("X-Forwarded-For", "192.168.1.50"),
        ],
        Some(&json!({ "grant_type": "refresh_token", "refresh_token": owner_r0 }).to_string()),
    )
    .await;
    assert_eq!(rot.status, 200, "{}", rot.body());
    let rot_j: Value = serde_json::from_str(rot.body()).unwrap();
    let owner_a1 = rot_j["access_token"].as_str().unwrap().to_string();
    let owner_r1 = rot_j["refresh_token"].as_str().unwrap().to_string();
    let (owner_sess1, _) = mint_session(owner_a1, "macbook:7700".into(), String::new()).await;
    let owner_cookie1 = format!("imp_ui_session={owner_sess1}");

    let (mut sse_last_id, mut sse_last_id_buf) = open_sse_stream(
        addr,
        "/api/events",
        &format!("Cookie: {owner_cookie1}\r\nLast-Event-ID: {suspend_cursor}"),
    )
    .await;
    read_sse_until(
        &mut sse_last_id,
        &mut sse_last_id_buf,
        &["msg_claude_offline_2", "msg_agy_offline_2", "inbox_aod_claude_2"],
        "resume via Last-Event-ID",
    )
    .await;
    assert!(
        !sse_last_id_buf.contains("msg_agy_live_1"),
        "Last-Event-ID resume should not replay already-seen events"
    );
    drop(sse_last_id);

    let (mut sse_since, mut sse_since_buf) = open_sse_stream(
        addr,
        &format!("/api/events?since_seq={suspend_cursor}"),
        &format!("Cookie: {owner_cookie1}"),
    )
    .await;
    read_sse_until(
        &mut sse_since,
        &mut sse_since_buf,
        &["msg_claude_offline_2", "msg_agy_offline_2", "inbox_aod_claude_2"],
        "resume via since_seq",
    )
    .await;

    // Also open cookie-only /api/agents/events SSE (no initial event required before headers).
    let mut agents_sse = TcpStream::connect(addr).await.unwrap();
    agents_sse
        .write_all(
            format!(
                "GET /api/agents/events HTTP/1.1\r\nHost: macbook:7700\r\nAccept: text/event-stream\r\nAccept-Encoding: gzip\r\nCookie: {owner_cookie1}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut agents_hdr_buf = String::new();
    read_sse_until(&mut agents_sse, &mut agents_hdr_buf, &["\r\n\r\n"], "agents SSE headers").await;
    let agents_hdrs_lc = agents_hdr_buf.split("\r\n\r\n").next().unwrap().to_ascii_lowercase();
    assert!(agents_hdrs_lc.starts_with("http/1.1 200"), "{agents_hdrs_lc}");
    assert!(agents_hdrs_lc.contains("text/event-stream"), "{agents_hdrs_lc}");
    assert!(!agents_hdrs_lc.contains("content-encoding: gzip"), "{agents_hdrs_lc}");

    // 10. Inbox tool-approval actions: CSRF (403), read_only (403), owner LAN allow_once (200),
    //     owner Tailscale-proxy deny (200), and double-respond CAS (409).
    let post_respond = |id: &str, host: &str, extra: &str, cookie: &str, body: &str| {
        let req = format!(
            "POST /api/inbox/{id}/respond HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nCookie: {cookie}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        async move { send_raw_http_bytes(addr, req.as_bytes()).await }
    };

    let (csrf_st, _, csrf_body) = post_respond(
        "inbox_aod_agy_1",
        "macbook:7700",
        "Origin: capacitor://localhost\r\n",
        &owner_cookie1,
        r#"{"decision":"allow_once"}"#,
    )
    .await;
    assert_eq!(csrf_st, 403, "{csrf_body}");

    let (ro_st, _, ro_body) = post_respond(
        "inbox_aod_agy_1",
        "macbook:7700",
        "Origin: http://macbook:7700\r\n",
        &ro_cookie0,
        r#"{"decision":"allow_once"}"#,
    )
    .await;
    assert_eq!(ro_st, 403, "{ro_body}");

    let (allow_st, _, allow_body) = post_respond(
        "inbox_aod_agy_1",
        "macbook:7700",
        "Origin: http://macbook:7700\r\n",
        &owner_cookie1,
        r#"{"decision":"allow_once"}"#,
    )
    .await;
    assert_eq!(allow_st, 200, "{allow_body}");
    let allow_j: Value = serde_json::from_str(&allow_body).unwrap();
    assert_eq!(allow_j["item"]["kind"], "tool_access_request");
    assert_eq!(allow_j["item"]["status"], "approved");

    let (dup_st, _, dup_body) = post_respond(
        "inbox_aod_agy_1",
        "macbook:7700",
        "Origin: http://macbook:7700\r\n",
        &owner_cookie1,
        r#"{"decision":"allow_once"}"#,
    )
    .await;
    assert_eq!(dup_st, 409, "{dup_body}");

    let (deny_st, _, deny_body) = post_respond(
        "inbox_aod_claude_2",
        "127.0.0.1:7700",
        "X-Forwarded-Host: box.tail1234.ts.net\r\nX-Forwarded-Proto: https\r\nOrigin: https://box.tail1234.ts.net\r\n",
        &owner_cookie1,
        r#"{"decision":"deny"}"#,
    )
    .await;
    assert_eq!(deny_st, 200, "{deny_body}");
    let deny_j: Value = serde_json::from_str(&deny_body).unwrap();
    assert_eq!(deny_j["item"]["kind"], "tool_access_request");
    assert_eq!(deny_j["item"]["status"], "denied");

    // 11. Revoking the paired iPhone immediately closes both /api/events and /api/agents/events
    //     SSE streams and returns the exact `invalid refresh token` payload expected by iOS.
    let rev = raw_http(
        addr,
        "DELETE",
        &format!("/api/auth/devices/{owner_dev_id}"),
        &[("Authorization", &static_hdr)],
        None,
    )
    .await;
    assert_eq!(rev.status, 200, "{}", rev.body());
    assert_sse_closes_promptly(sse_since, "ios /api/events").await;
    assert_sse_closes_promptly(agents_sse, "ios /api/agents/events").await;
    assert_eq!(
        raw_http(addr, "GET", "/api/inbox", &[("Cookie", &owner_cookie1)], None)
            .await
            .status,
        401
    );
    let rev_rot = raw_http(
        addr,
        "POST",
        "/api/auth/token",
        &[
            ("Content-Type", "application/json"),
            ("Origin", "capacitor://localhost"),
            ("X-Forwarded-For", "192.168.1.50"),
        ],
        Some(&json!({ "grant_type": "refresh_token", "refresh_token": owner_r1 }).to_string()),
    )
    .await;
    assert_eq!(rev_rot.status, 401, "{}", rev_rot.body());
    let rev_j: Value = serde_json::from_str(rev_rot.body()).unwrap();
    assert_eq!(rev_j["ok"], false);
    assert_eq!(rev_j["error"], "invalid refresh token");

    srv.shutdown().await;
}
