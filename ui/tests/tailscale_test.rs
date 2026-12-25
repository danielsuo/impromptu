//! Hermetic integration tests for Tailscale M1 (`specs/tailscale.md` sec. 3-7):
//! Funnel `403` guard & `funnel_allow_paths`, `Tailscale-User-*` stripping & advisory-only
//! metadata, `web_pair_url` + `GET /pair` (strict nonce CSP, `no-store`, `no-referrer`, hash
//! scrub, `?code=` rejection, non-consuming app handoff), `POST /api/auth/pair/web` +
//! `imp_ui_device` cookie lifecycle, `LOGIN_HTML` 8-char code sign-in, `GET /api/auth/remote-access`
//! (all 8 states, `<= 2 s` cap, RBAC/taint), ISO/IEC 18004 QR vectors, and offline store helpers.

use agent_test_common::http::raw_http;
use impromptu_ui::device_auth::{DeviceScope, DEVICES_DB_FILENAME};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const THEME_CSS: &str = include_str!("../dist/theme.css");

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

fn cookie_has_attr(set_cookie: &str, attr: &str) -> bool {
    set_cookie
        .split(';')
        .skip(1)
        .any(|p| p.trim().eq_ignore_ascii_case(attr))
}

fn assert_all_imp_tokens_defined(css_block: &str, label: &str) {
    let mut rest = css_block;
    let mut count = 0usize;
    while let Some(idx) = rest.find("var(--imp-") {
        let after = &rest[idx + 4..];
        let end = after
            .find([',', ')'])
            .unwrap_or_else(|| panic!("{label}: unterminated var(--imp-...)"));
        let token = &after[..end];
        assert!(
            THEME_CSS.contains(&format!("{token}:")),
            "{label} references undefined theme token {token}"
        );
        count += 1;
        rest = &after[end..];
    }
    assert!(count > 0, "{label} should reference --imp-* tokens");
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

async fn open_sse_stream(addr: SocketAddr, path: &str, auth_header: &str) -> TcpStream {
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
        assert!(n > 0, "SSE closed before hello");
        collected.extend_from_slice(&chunk[..n]);
        let s = String::from_utf8_lossy(&collected);
        if s.contains("\r\n\r\n") && s.contains("event:") {
            assert!(s.starts_with("HTTP/1.1 200"), "expected 200 SSE, got: {s}");
            return stream;
        }
    }
}

async fn assert_sse_closes_within(mut stream: TcpStream, limit: Duration, label: &str) {
    let mut chunk = [0u8; 1024];
    let mut tail = Vec::new();
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .unwrap_or_else(|_| panic!("SSE '{label}' did not close within {limit:?}"))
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

fn setup_dirs() -> (TempDir, PathBuf, PathBuf) {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&store_dir).unwrap();
    let db = store_dir.join("store.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();
    (tmp, db, auth_dir)
}

async fn start_offer(addr: SocketAddr, base: &str, token: &str, scope: &str, label: &str) -> Value {
    let auth = format!("Bearer {token}");
    let resp = raw_http(
        addr,
        "POST",
        &format!("{base}/api/auth/pair/start"),
        &[("Authorization", &auth), ("Content-Type", "application/json")],
        Some(&json!({ "scope": scope, "label": label, "ttl_secs": 300 }).to_string()),
    )
    .await;
    assert_eq!(resp.status, 200, "pair/start failed: {}", resp.body());
    serde_json::from_str(resp.body()).unwrap()
}

fn write_stub_script(dir: &Path, name: &str, script: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    p
}

#[tokio::test]
async fn tailscale_m1_funnel_guard_and_allow_paths_and_settings() {
    let (tmp, db, auth_dir) = setup_dirs();
    let tok = "ts-funnel-secret-432";
    let user_cfg = tmp.path().join("config.toml");
    std::fs::write(&user_cfg, "").unwrap();

    // 1. Default allow_funnel = false rejects any value/case from both untrusted and trusted peers.
    for trusted in [false, true] {
        let mut cfg = ServerConfig::new(&db);
        cfg.port = 0;
        cfg.auth_token = Some(tok.into());
        cfg.device_auth = true;
        cfg.auth_dir = Some(auth_dir.clone());
        cfg.poll_ms = 25;
        if trusted {
            cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
        }
        let srv = start_server(cfg).await.unwrap();
        let addr = srv.addr();

        for (method, path) in [
            ("GET", "/"),
            ("GET", "/.well-known/impromptu"),
            ("GET", "/api/hello"),
            ("GET", "/healthz"),
            ("GET", "/readyz"),
            ("GET", "/pair"),
            ("POST", "/api/auth/pair/exchange"),
            ("POST", "/api/auth/pair/web"),
            ("GET", "/api/auth/status"),
            ("GET", "/api/auth/remote-access"),
            ("OPTIONS", "/api/hello"),
        ] {
            for (hdr_name, hdr_val) in [
                ("Tailscale-Funnel-Request", "?1"),
                ("tailscale-funnel-request", ""),
                ("TAILSCALE-FUNNEL-REQUEST", "false"),
            ] {
                let r = raw_http(
                    addr,
                    method,
                    path,
                    &[
                        (hdr_name, hdr_val),
                        ("Origin", "capacitor://localhost"),
                        ("Access-Control-Request-Method", "GET"),
                    ],
                    if method == "POST" { Some("{}") } else { None },
                )
                .await;
                assert_eq!(
                    r.status, 403,
                    "trusted={trusted} {method} {path} {hdr_name}={hdr_val:?} -> {}",
                    r.status
                );
                assert_eq!(header_val(&r.headers, "cache-control"), Some("no-store"));
                assert_eq!(header_val(&r.headers, "x-content-type-options"), Some("nosniff"));
            }
        }
        // Without the Funnel header, public healthz still passes.
        assert_eq!(raw_http(addr, "GET", "/healthz", &[], None).await.status, 200);
        srv.shutdown().await;
    }

    // 2. allow_funnel = true with empty funnel_allow_paths still fails closed on all routes.
    let mut empty_cfg = ServerConfig::new(&db);
    empty_cfg.port = 0;
    empty_cfg.auth_token = Some(tok.into());
    empty_cfg.auth_dir = Some(auth_dir.clone());
    empty_cfg.allow_funnel = true;
    empty_cfg.poll_ms = 25;
    let empty_srv = start_server(empty_cfg).await.unwrap();
    assert_eq!(
        raw_http(
            empty_srv.addr(),
            "GET",
            "/.well-known/impromptu",
            &[("Tailscale-Funnel-Request", "?1")],
            None,
        )
        .await
        .status,
        403
    );
    empty_srv.shutdown().await;

    // 3. Invalid funnel_allow_paths fail closed at startup.
    for bad in [
        "",
        "/",
        "mcp",
        "/mcp/../api",
        "/mcp/./x",
        "/mcp/%2e%2e",
        "/mcp//sub",
        "/mcp?a=1",
        "/mcp#frag",
        "/mcp/*",
        "/mcp\\sub",
        "/api/auth",
        "/api/auth/",
        "/api/auth/pair/exchange",
        "/API/AUTH/status",
    ] {
        let mut bad_cfg = ServerConfig::new(&db);
        bad_cfg.port = 0;
        bad_cfg.auth_dir = Some(auth_dir.clone());
        bad_cfg.allow_funnel = true;
        bad_cfg.funnel_allow_paths = vec![bad.into()];
        assert!(
            start_server(bad_cfg).await.is_err(),
            "expected startup rejection for funnel_allow_paths=[{bad:?}]"
        );
    }

    // 4. allow_funnel = true with scoped prefixes: segment boundaries, traversal, and /api/auth/* ban.
    let mut allow_cfg = ServerConfig::new(&db)
        .with_config_path(&user_cfg)
        .with_user_config_path(&user_cfg);
    allow_cfg.port = 0;
    allow_cfg.auth_token = Some(tok.into());
    allow_cfg.device_auth = true;
    allow_cfg.auth_dir = Some(auth_dir.clone());
    allow_cfg.base_path = "/imp".into();
    allow_cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    allow_cfg.allow_funnel = true;
    allow_cfg.funnel_allow_paths = vec!["/.well-known/".into(), "/mcp".into(), "/api".into()];
    allow_cfg.poll_ms = 25;
    let srv = start_server(allow_cfg).await.unwrap();
    let addr = srv.addr();
    let fh = [("Tailscale-Funnel-Request", "?1")];

    assert_eq!(raw_http(addr, "GET", "/.well-known/impromptu", &fh, None).await.status, 200);
    assert_eq!(raw_http(addr, "GET", "/imp/.well-known/impromptu", &fh, None).await.status, 200);
    assert_eq!(raw_http(addr, "GET", "/imp/api/hello", &fh, None).await.status, 200);
    // /mcp and /mcp/sse pass the Funnel guard (reaching auth/router -> 401/404, not 403).
    assert_eq!(raw_http(addr, "GET", "/imp/mcp", &fh, None).await.status, 401);
    assert_eq!(raw_http(addr, "GET", "/imp/mcp/sse", &fh, None).await.status, 401);

    // Non-matching, root, prefix-collision, traversal, and /api/auth/* (even under "/api") -> 403.
    for blocked in [
        "/",
        "/imp",
        "/imp/",
        "/imp/healthz",
        "/imp/pair",
        "/imp/mcp-admin",
        "/mcp-admin",
        "/.well-known-evil",
        "/imp/mcp/../api/hello",
        "/imp/mcp/%2e%2e/api/hello",
        "/imp/mcp/%2E%2e/healthz",
        "/imp/mcp/%252e%252e/healthz",
        "/imp/mcp/.%2e/healthz",
        "/imp/mcp/%2f..%2fhealthz",
        "/imp/mcp//sse",
        "/imp/mcp/./sse",
        "/imp/api/auth",
        "/imp/api/auth/status",
        "/imp/api/auth/pair/exchange",
        "/imp/api/auth/pair/web",
        "/imp/api/auth/remote-access",
        "/imp/api/%61uth/status",
        "/api/auth/status",
    ] {
        let req = format!(
            "GET {blocked} HTTP/1.1\r\nHost: {addr}\r\nTailscale-Funnel-Request: ?1\r\nConnection: close\r\n\r\n"
        );
        let (st, _, _) = send_raw_http_bytes(addr, req.as_bytes()).await;
        assert_eq!(st, 403, "expected 403 for Funnel path {blocked}, got {st}");
    }

    // 5. SettingsCatalog exposes ui.allow_funnel & ui.funnel_allow_paths as one-way + restart,
    //    and PATCH /api/settings validates funnel_allow_paths fail-closed.
    let auth = format!("Bearer {tok}");
    let sresp = raw_http(addr, "GET", "/imp/api/settings", &[("Authorization", &auth)], None).await;
    assert_eq!(sresp.status, 200, "{}", sresp.body());
    let sj: Value = serde_json::from_str(sresp.body()).unwrap();
    let base_hash = sj["file"]["baseHash"].as_str().unwrap().to_string();
    let mut fields = std::collections::BTreeMap::new();
    for sec in sj["sections"].as_array().unwrap() {
        for f in sec["fields"].as_array().unwrap() {
            if let Some(p) = f["path"].as_str() {
                fields.insert(p.to_string(), f.clone());
            }
        }
    }
    for key in ["ui.allow_funnel", "ui.funnel_allow_paths"] {
        let f = fields.get(key).unwrap_or_else(|| panic!("missing SettingsCatalog field {key}"));
        assert_eq!(f["door"], "one-way", "{key}");
        assert_eq!(f["reload"], "restart", "{key}");
    }
    assert_eq!(fields["ui.allow_funnel"]["defaultValue"], json!(false));
    assert_eq!(fields["ui.funnel_allow_paths"]["defaultValue"], json!([]));

    let bad_patch = raw_http(
        addr,
        "PATCH",
        "/imp/api/settings",
        &[("Authorization", &auth)],
        Some(
            &json!({
                "baseHash": base_hash,
                "validateOnly": true,
                "ops": [{ "op": "set", "path": "ui.funnel_allow_paths", "value": ["/api/auth/status"] }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(bad_patch.status, 400, "{}", bad_patch.body());
    let ok_patch = raw_http(
        addr,
        "PATCH",
        "/imp/api/settings",
        &[("Authorization", &auth)],
        Some(
            &json!({
                "baseHash": base_hash,
                "validateOnly": true,
                "ops": [
                    { "op": "set", "path": "ui.allow_funnel", "value": true },
                    { "op": "set", "path": "ui.funnel_allow_paths", "value": ["/.well-known/", "/mcp"] }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(ok_patch.status, 200, "{}", ok_patch.body());
    srv.shutdown().await;
}

#[tokio::test]
async fn tailscale_m1_user_headers_advisory_only_and_never_auth() {
    let (_tmp, db, auth_dir) = setup_dirs();
    let tok = "ts-hdr-secret-432";
    let auth = format!("Bearer {tok}");

    // 1. Untrusted peer: Tailscale-User-Login is stripped and never recorded or accepted as auth.
    let mut ucfg = ServerConfig::new(&db);
    ucfg.port = 0;
    ucfg.auth_token = Some(tok.into());
    ucfg.device_auth = true;
    ucfg.auth_dir = Some(auth_dir.clone());
    ucfg.poll_ms = 25;
    let usrv = start_server(ucfg).await.unwrap();
    let uaddr = usrv.addr();

    assert_eq!(
        raw_http(
            uaddr,
            "GET",
            "/api/version",
            &[
                ("Tailscale-User-Login", "alice@example.com"),
                ("Tailscale-User-Name", "Alice"),
                ("Tailscale-User-Profile-Pic", "https://example.com/a.png"),
                ("Tailscale-Headers-Info", "https://tailscale.com/s/serve-headers"),
            ],
            None,
        )
        .await
        .status,
        401
    );
    let offer_u = start_offer(uaddr, "", tok, "owner", "Untrusted Phone").await;
    let ex_u = raw_http(
        uaddr,
        "POST",
        "/api/auth/pair/exchange",
        &[
            ("Content-Type", "application/json"),
            ("Tailscale-User-Login", "spoofed@example.com"),
        ],
        Some(&json!({ "code": offer_u["code"], "platform": "ios" }).to_string()),
    )
    .await;
    assert_eq!(ex_u.status, 200, "{}", ex_u.body());
    let dev_u_id = serde_json::from_str::<Value>(ex_u.body()).unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_string();
    let list_u: Value = serde_json::from_str(
        raw_http(uaddr, "GET", "/api/auth/devices", &[("Authorization", &auth)], None)
            .await
            .body(),
    )
    .unwrap();
    let rec_u = list_u["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device_id"] == dev_u_id)
        .unwrap();
    assert!(rec_u.get("tailscale_login").is_none(), "spoofed login leaked: {rec_u}");
    usrv.shutdown().await;

    // 2. Trusted 127.0.0.1 peer: STILL never bypasses auth; valid login recorded as advisory
    //    metadata only (never overriding principal); control-char (\t) login dropped.
    let mut tcfg = ServerConfig::new(&db);
    tcfg.port = 0;
    tcfg.auth_token = Some(tok.into());
    tcfg.device_auth = true;
    tcfg.auth_dir = Some(auth_dir.clone());
    tcfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    tcfg.poll_ms = 25;
    let tsrv = start_server(tcfg).await.unwrap();
    let taddr = tsrv.addr();

    assert_eq!(
        raw_http(
            taddr,
            "GET",
            "/api/version",
            &[
                ("Tailscale-User-Login", "alice@example.com"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "box.tail1234.ts.net"),
                ("X-Forwarded-For", "100.64.0.5"),
            ],
            None,
        )
        .await
        .status,
        401
    );

    let offer_ok = start_offer(taddr, "", tok, "owner", "Trusted Phone").await;
    let ex_ok = raw_http(
        taddr,
        "POST",
        "/api/auth/pair/exchange",
        &[
            ("Content-Type", "application/json"),
            ("Tailscale-User-Login", "alice@example.com"),
            ("X-Forwarded-For", "100.64.0.5"),
        ],
        Some(&json!({ "code": offer_ok["code"], "platform": "ios" }).to_string()),
    )
    .await;
    assert_eq!(ex_ok.status, 200, "{}", ex_ok.body());
    let ex_ok_j: Value = serde_json::from_str(ex_ok.body()).unwrap();
    let dev_ok_id = ex_ok_j["device_id"].as_str().unwrap().to_string();
    let dev_ok_tok = ex_ok_j["access_token"].as_str().unwrap().to_string();

    let offer_ctrl = start_offer(taddr, "", tok, "owner", "Ctrl Phone").await;
    let ctrl_body = json!({ "code": offer_ctrl["code"], "platform": "ios" }).to_string();
    let ctrl_req = format!(
        "POST /api/auth/pair/exchange HTTP/1.1\r\nHost: {taddr}\r\nContent-Type: application/json\r\nTailscale-User-Login: alice\tbob@example.com\r\nX-Forwarded-For: 100.64.0.6\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ctrl_body}",
        ctrl_body.len()
    );
    let (cst, _, cbody) = send_raw_http_bytes(taddr, ctrl_req.as_bytes()).await;
    assert_eq!(cst, 200, "{cbody}");
    let dev_ctrl_id = serde_json::from_str::<Value>(&cbody).unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Device activity updates advisory tailscale_login without changing authenticated principal.
    let status_resp = raw_http(
        taddr,
        "GET",
        "/api/auth/status",
        &[
            ("Authorization", &format!("Bearer {dev_ok_tok}")),
            ("Tailscale-User-Login", "bob@example.com"),
        ],
        None,
    )
    .await;
    assert_eq!(status_resp.status, 200);
    let status_j: Value = serde_json::from_str(status_resp.body()).unwrap();
    assert_eq!(status_j["principal"], "human:owner");

    let list_t: Value = serde_json::from_str(
        raw_http(taddr, "GET", "/api/auth/devices", &[("Authorization", &auth)], None)
            .await
            .body(),
    )
    .unwrap();
    let find_dev = |id: &str| {
        list_t["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["device_id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(find_dev(&dev_ok_id)["tailscale_login"], "alice@example.com");
    assert_eq!(find_dev(&dev_ok_id)["principal"], "human:owner");
    assert!(find_dev(&dev_ctrl_id).get("tailscale_login").is_none());

    // Authenticated route through auth_middleware updates advisory login on activity.
    assert_eq!(
        raw_http(
            taddr,
            "GET",
            "/api/version",
            &[
                ("Authorization", &format!("Bearer {dev_ok_tok}")),
                ("Tailscale-User-Login", "bob@example.com"),
            ],
            None,
        )
        .await
        .status,
        200
    );
    let list_after: Value = serde_json::from_str(
        raw_http(taddr, "GET", "/api/auth/devices", &[("Authorization", &auth)], None)
            .await
            .body(),
    )
    .unwrap();
    let rec_after = list_after["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device_id"] == dev_ok_id)
        .unwrap();
    assert_eq!(rec_after["tailscale_login"], "bob@example.com");
    assert_eq!(rec_after["principal"], "human:owner");
    tsrv.shutdown().await;
}

#[tokio::test]
async fn tailscale_m1_pair_page_web_pairing_lifecycle_and_login_html() {
    let (_tmp, db, auth_dir) = setup_dirs();
    let tok = "ts-pair-secret-432";
    let auth = format!("Bearer {tok}");

    let make_cfg = |db: &Path, auth_dir: &Path| {
        let mut cfg = ServerConfig::new(db);
        cfg.port = 0;
        cfg.auth_token = Some(tok.into());
        cfg.device_auth = true;
        cfg.auth_dir = Some(auth_dir.to_path_buf());
        cfg.base_path = "/imp".into();
        cfg.public_url = Some("https://studio.tail1234.ts.net/imp".into());
        cfg.instance_name = Some("Studio <script>x</script>".into());
        cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap(), "::1/128".parse().unwrap()];
        cfg.poll_ms = 25;
        cfg
    };

    let srv = start_server(make_cfg(&db, &auth_dir)).await.unwrap();
    let addr = srv.addr();

    // 1. PairStartOutput returns web_pair_url alongside qr_uri (secret strictly in #code=).
    let offer = start_offer(addr, "/imp", tok, "owner", "iPhone").await;
    let qr_code = offer["qr_code"].as_str().unwrap().to_string();
    let short_code = offer["code"].as_str().unwrap().to_string();
    let web_url = offer["web_pair_url"].as_str().expect("web_pair_url present");
    assert_eq!(web_url, format!("https://studio.tail1234.ts.net/imp/pair#code={qr_code}"));
    assert!(!web_url.contains("?code="));
    assert!(offer["qr_uri"].as_str().unwrap().starts_with("impromptu://pair?v=1&"));

    // 2. GET /imp/pair: strict per-request nonce CSP, no-store, no-referrer, hash scrub,
    //    escaped display_name, origin, non-consuming app handoff, iOS PWA hint, valid --imp-* tokens.
    let p1 = raw_http(
        addr,
        "GET",
        "/imp/pair",
        &[
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "studio.tail1234.ts.net"),
        ],
        None,
    )
    .await;
    let p2 = raw_http(addr, "GET", "/imp/pair", &[], None).await;
    assert_eq!(p1.status, 200, "{}", p1.body());
    assert_eq!(header_val(&p1.headers, "cache-control"), Some("no-store"));
    assert_eq!(header_val(&p1.headers, "referrer-policy"), Some("no-referrer"));
    let csp1 = header_val(&p1.headers, "content-security-policy").expect("CSP on /pair");
    let csp2 = header_val(&p2.headers, "content-security-policy").expect("CSP on /pair");
    assert_ne!(csp1, csp2, "CSP nonce must be fresh per request");
    assert!(csp1.contains("script-src 'nonce-"), "{csp1}");
    assert!(csp1.contains("style-src 'nonce-"), "{csp1}");
    assert!(!csp1.contains("unsafe-inline") && !csp1.contains("unsafe-eval"), "{csp1}");
    assert!(csp1.contains("frame-ancestors 'none'") && csp1.contains("base-uri 'none'"), "{csp1}");
    let pb = p1.body();
    assert!(pb.contains("history.replaceState"));
    assert!(pb.contains("Studio &lt;script&gt;x&lt;/script&gt;"));
    assert!(!pb.contains("Studio <script>x</script>"));
    assert!(pb.contains("https://studio.tail1234.ts.net/imp"));
    assert!(pb.contains("Connect This Browser"));
    assert!(pb.contains("Open in Impromptu App"));
    assert!(pb.contains("impromptu://pair?v=1&url="));
    assert!(!pb.contains("appLink.addEventListener"), "app handoff link must be a plain non-consuming anchor");
    assert!(pb.contains("Add to Home Screen"));
    assert!(pb.contains("/imp/manifest.webmanifest"));
    assert!(pb.contains("/imp/api/auth/pair/web"));
    let pair_css = pb
        .split("id=\"imp-pair-css\"")
        .nth(1)
        .and_then(|s| s.split('>').nth(1))
        .and_then(|s| s.split("</style>").next())
        .expect("PAIR_HTML style block");
    assert_all_imp_tokens_defined(pair_css, "PAIR_HTML");

    // 3. GET /imp/pair?code=<secret> rejects with 400, scrubs URL, never echoes or consumes code.
    for q in [
        format!("/imp/pair?code={qr_code}"),
        format!("/imp/pair?foo=1&CODE={qr_code}"),
        format!("/imp/pair?%63ode={qr_code}"),
    ] {
        let bad_q = raw_http(addr, "GET", &q, &[], None).await;
        assert_eq!(bad_q.status, 400, "{q}");
        assert_eq!(header_val(&bad_q.headers, "cache-control"), Some("no-store"));
        assert_eq!(header_val(&bad_q.headers, "referrer-policy"), Some("no-referrer"));
        assert!(header_val(&bad_q.headers, "content-security-policy").is_some());
        assert!(!bad_q.body().contains(&qr_code), "must not echo query code");
        assert!(!bad_q.headers.contains(&qr_code), "must not echo query code in headers");
        assert!(bad_q.body().contains("history.replaceState"));
        assert!(bad_q.body().contains("query string"));
    }

    // 4. CSRF & Content-Type gates on POST /imp/api/auth/pair/web (none consume the code).
    //    Note: `raw_http` automatically emits `Content-Type: application/json` when body is Some.
    let web_payload = json!({
        "code": qr_code,
        "device_label": "iPhone Safari",
        "platform": "ios_web"
    })
    .to_string();
    type CsrfCase<'a> = (&'a str, Vec<(&'a str, &'a str)>, u16);
    let csrf_cases: Vec<CsrfCase<'_>> = vec![
        (
            "missing Origin",
            vec![
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ],
            403,
        ),
        (
            "cross-origin",
            vec![
                ("Origin", "https://evil.example"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ],
            403,
        ),
        (
            "null Origin",
            vec![
                ("Origin", "null"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ],
            403,
        ),
        (
            "scheme downgrade",
            vec![
                ("Origin", "http://studio.tail1234.ts.net"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ],
            403,
        ),
        (
            "capacitor origin",
            vec![
                ("Origin", "capacitor://localhost"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ],
            403,
        ),
        (
            "cross-site Sec-Fetch-Site",
            vec![
                ("Origin", "https://studio.tail1234.ts.net"),
                ("Sec-Fetch-Site", "cross-site"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ],
            403,
        ),
        (
            "duplicate Content-Type",
            vec![
                ("Content-Type", "application/json"),
                ("Origin", "https://studio.tail1234.ts.net"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ],
            415,
        ),
    ];
    for (label, hdrs, want) in csrf_cases {
        let r = raw_http(addr, "POST", "/imp/api/auth/pair/web", &hdrs, Some(&web_payload)).await;
        assert_eq!(r.status, want, "CSRF case '{label}': {}", r.body());
    }
    for (label, ct_line) in [
        ("text/plain Content-Type", "Content-Type: text/plain\r\n"),
        ("missing Content-Type", ""),
    ] {
        let req = format!(
            "POST /imp/api/auth/pair/web HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://studio.tail1234.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-Host: studio.tail1234.ts.net\r\n{ct_line}Content-Length: {}\r\nConnection: close\r\n\r\n{web_payload}",
            web_payload.len()
        );
        let (st, _, body) = send_raw_http_bytes(addr, req.as_bytes()).await;
        assert_eq!(st, 415, "CSRF case '{label}': {body}");
    }

    // 5. Valid HTTPS POST /imp/api/auth/pair/web sets Secure imp_ui_device cookie & consumes once.
    let ok = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/web",
        &[
            ("Origin", "https://studio.tail1234.ts.net"),
            ("Sec-Fetch-Site", "same-origin"),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ("X-Forwarded-For", "100.64.0.10"),
            ("Tailscale-User-Login", "alice@example.com"),
        ],
        Some(&web_payload),
    )
    .await;
    assert_eq!(ok.status, 200, "{}", ok.body());
    assert_eq!(header_val(&ok.headers, "cache-control"), Some("no-store"));
    let (dev_cookie_tok, dev_sc) =
        extract_cookie_pair(&ok.headers, "imp_ui_device").expect("imp_ui_device cookie");
    assert!(cookie_has_attr(dev_sc, "HttpOnly"), "{dev_sc}");
    assert!(cookie_has_attr(dev_sc, "SameSite=Lax"), "{dev_sc}");
    assert!(cookie_has_attr(dev_sc, "Path=/imp"), "{dev_sc}");
    assert!(cookie_has_attr(dev_sc, "Max-Age=2592000"), "{dev_sc}");
    assert!(cookie_has_attr(dev_sc, "Secure"), "{dev_sc}");
    assert!(!ok.body().contains(dev_cookie_tok), "raw token must not appear in JSON");
    let ok_j: Value = serde_json::from_str(ok.body()).unwrap();
    let owner_dev_id = ok_j["device_id"].as_str().unwrap().to_string();
    assert_eq!(ok_j["scopes"], json!(["owner"]));

    // 0600 devices.db stores zero plaintext secrets.
    let db_path = auth_dir.join(DEVICES_DB_FILENAME);
    let disk = std::fs::read_to_string(&db_path).unwrap();
    assert!(!disk.contains(dev_cookie_tok));
    assert!(!disk.contains(&qr_code));
    assert!(!disk.contains(&short_code));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // Single-use: second redemption via pair/web or pair/exchange fails 401.
    let replay = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/web",
        &[
            ("Origin", "https://studio.tail1234.ts.net"),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ("X-Forwarded-For", "100.64.0.11"),
        ],
        Some(&json!({ "code": short_code }).to_string()),
    )
    .await;
    assert_eq!(replay.status, 401, "{}", replay.body());

    // Domain separation & authoritative cookie (no fallback to static imp_ui_auth).
    assert_eq!(
        raw_http(
            addr,
            "GET",
            "/imp/api/version",
            &[("Cookie", &format!("imp_ui_session={dev_cookie_tok}"))],
            None,
        )
        .await
        .status,
        401
    );
    assert_eq!(
        raw_http(
            addr,
            "GET",
            "/imp/api/version",
            &[("Cookie", &format!("imp_ui_device=bogus; imp_ui_auth={tok}"))],
            None,
        )
        .await
        .status,
        401
    );

    // 5b. Non-consuming native handoff: loading /imp/pair leaves a fresh offer redeemable via
    //     POST /imp/api/auth/pair/exchange (matching the `impromptu://pair` handoff link).
    let handoff_offer = start_offer(addr, "/imp", tok, "owner", "Native Handoff").await;
    assert_eq!(raw_http(addr, "GET", "/imp/pair", &[], None).await.status, 200);
    let handoff_ex = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/exchange",
        &[("Origin", "capacitor://localhost"), ("X-Forwarded-For", "100.64.0.12")],
        Some(&json!({ "code": handoff_offer["qr_code"], "platform": "ios" }).to_string()),
    )
    .await;
    assert_eq!(handoff_ex.status, 200, "{}", handoff_ex.body());

    // 6. Direct unproxied loopback 8-char code (read_only) omits Secure even with trusted_proxies set.
    let ro_offer = start_offer(addr, "/imp", tok, "read_only", "iPad").await;
    let ro_code_raw = ro_offer["code"].as_str().unwrap().replace('-', "").to_ascii_lowercase();
    let local_origin = format!("http://{addr}");
    let ro_ok = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/web",
        &[("Origin", &local_origin)],
        Some(&json!({ "code": ro_code_raw, "device_label": "Local Viewer" }).to_string()),
    )
    .await;
    assert_eq!(ro_ok.status, 200, "{}", ro_ok.body());
    let (ro_tok, ro_sc) = extract_cookie_pair(&ro_ok.headers, "imp_ui_device").unwrap();
    assert!(!cookie_has_attr(ro_sc, "Secure"), "direct loopback must omit Secure: {ro_sc}");
    let ro_cookie = format!("imp_ui_device={ro_tok}");
    let owner_cookie = format!("imp_ui_device={dev_cookie_tok}");
    let ro_dev_id = serde_json::from_str::<Value>(ro_ok.body()).unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_string();

    // read_only can GET, cannot mutate; owner can mutate.
    assert_eq!(
        raw_http(addr, "GET", "/imp/api/version", &[("Cookie", &ro_cookie)], None).await.status,
        200
    );
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/imp/api/node",
            &[
                ("Cookie", &ro_cookie),
                ("Origin", &local_origin),
                ("Content-Type", "application/json"),
            ],
            Some(r#"{"id":"ro-no","kind":"note","body":{"text":"x"}}"#),
        )
        .await
        .status,
        403
    );
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/imp/api/node",
            &[
                ("Cookie", &owner_cookie),
                ("Origin", &local_origin),
                ("Content-Type", "application/json"),
            ],
            Some(r#"{"id":"own-ok","kind":"note","body":{"text":"x"}}"#),
        )
        .await
        .status,
        201
    );

    // 7. Per-trusted-X-Forwarded-For rate limit & 5-attempt burn.
    let burn_offer = start_offer(addr, "/imp", tok, "owner", "Burn").await;
    let burn_code = burn_offer["code"].as_str().unwrap().to_string();
    let wrong = if burn_code == "0000-0000" { "1111-1111" } else { "0000-0000" };
    for i in 0..5u8 {
        let ip = format!("100.64.1.{}", 20 + i);
        let r = raw_http(
            addr,
            "POST",
            "/imp/api/auth/pair/web",
            &[
                ("Origin", "https://studio.tail1234.ts.net"),
                ("X-Forwarded-Proto", "https"),
                ("X-Forwarded-Host", "studio.tail1234.ts.net"),
                ("X-Forwarded-For", &ip),
            ],
            Some(&json!({ "code": wrong }).to_string()),
        )
        .await;
        assert_eq!(r.status, 401, "attempt {i}: {}", r.body());
        if i == 0 {
            // Immediate retry from the same XFF IP is rate-limited (429 + Retry-After).
            let rl = raw_http(
                addr,
                "POST",
                "/imp/api/auth/pair/web",
                &[
                    ("Origin", "https://studio.tail1234.ts.net"),
                    ("X-Forwarded-Proto", "https"),
                    ("X-Forwarded-Host", "studio.tail1234.ts.net"),
                    ("X-Forwarded-For", &ip),
                ],
                Some(&json!({ "code": wrong }).to_string()),
            )
            .await;
            assert_eq!(rl.status, 429, "{}", rl.body());
            assert!(header_val(&rl.headers, "retry-after").is_some());
        }
    }
    let burned = raw_http(
        addr,
        "POST",
        "/imp/api/auth/pair/web",
        &[
            ("Origin", "https://studio.tail1234.ts.net"),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "studio.tail1234.ts.net"),
            ("X-Forwarded-For", "100.64.1.99"),
        ],
        Some(&json!({ "code": burn_code }).to_string()),
    )
    .await;
    assert_eq!(burned.status, 401);
    assert!(burned.body().contains("burned"), "{}", burned.body());

    // 8. LOGIN_HTML with both device_auth + auth_token shows pairing code AND token tabs.
    let login_both = raw_http(addr, "GET", "/imp/", &[], None).await;
    assert_eq!(login_both.status, 401);
    let lb = login_both.body();
    assert!(lb.contains("id=\"pair-code\"") && lb.contains("K7M4-P9Q2"));
    assert!(lb.contains("fetch('/imp/api/auth/pair/web'"));
    assert!(lb.contains("fetch('/imp/api/auth/login'"));
    assert!(lb.contains("id=\"tok\""));
    let login_css = lb
        .split("<style>")
        .nth(1)
        .and_then(|s| s.split("</style>").next())
        .expect("LOGIN_HTML inline <style>");
    assert_all_imp_tokens_defined(login_css, "LOGIN_HTML(both)");

    // 9. Restart server: imp_ui_device survives reload/sleep; logout & revoke close SSE <= 2 s.
    srv.shutdown().await;
    let srv2 = start_server(make_cfg(&db, &auth_dir)).await.unwrap();
    let addr2 = srv2.addr();
    assert_eq!(
        raw_http(addr2, "GET", "/imp/api/version", &[("Cookie", &owner_cookie)], None)
            .await
            .status,
        200
    );

    let ro_sse = open_sse_stream(addr2, "/imp/api/events", &format!("Cookie: {ro_cookie}")).await;
    let owner_sse =
        open_sse_stream(addr2, "/imp/api/events", &format!("Cookie: {owner_cookie}")).await;

    let logout = raw_http(
        addr2,
        "POST",
        "/imp/api/auth/logout",
        &[("Cookie", &ro_cookie)],
        None,
    )
    .await;
    assert_eq!(logout.status, 200, "{}", logout.body());
    let (cleared_val, cleared_sc) =
        extract_cookie_pair(&logout.headers, "imp_ui_device").expect("clear imp_ui_device");
    assert!(cleared_val.is_empty() && cookie_has_attr(cleared_sc, "Max-Age=0"), "{cleared_sc}");
    assert_sse_closes_within(ro_sse, Duration::from_secs(2), "logout imp_ui_device").await;
    assert_eq!(
        raw_http(addr2, "GET", "/imp/api/version", &[("Cookie", &ro_cookie)], None).await.status,
        401
    );

    let del = raw_http(
        addr2,
        "DELETE",
        &format!("/imp/api/auth/devices/{owner_dev_id}"),
        &[("Cookie", &owner_cookie)],
        None,
    )
    .await;
    assert_eq!(del.status, 200, "{}", del.body());
    assert!(
        extract_cookie_pair(&del.headers, "imp_ui_device")
            .is_some_and(|(v, sc)| v.is_empty() && cookie_has_attr(sc, "Max-Age=0"))
    );
    assert_sse_closes_within(owner_sse, Duration::from_secs(2), "revoke imp_ui_device").await;
    assert_eq!(
        raw_http(addr2, "GET", "/imp/api/version", &[("Cookie", &owner_cookie)], None)
            .await
            .status,
        401
    );

    // Verify logged-out web device is marked revoked and owner device had advisory tailscale_login.
    let devs: Value = serde_json::from_str(
        raw_http(addr2, "GET", "/imp/api/auth/devices", &[("Authorization", &auth)], None)
            .await
            .body(),
    )
    .unwrap();
    let ro_rec = devs["devices"].as_array().unwrap().iter().find(|d| d["device_id"] == ro_dev_id).unwrap();
    assert!(!ro_rec["revoked_at_ms"].is_null(), "{ro_rec}");
    let own_rec = devs["devices"].as_array().unwrap().iter().find(|d| d["device_id"] == owner_dev_id).unwrap();
    assert_eq!(own_rec["tailscale_login"], "alice@example.com");
    srv2.shutdown().await;

    // 10. LOGIN_HTML device_auth-only (no static token) & token-only (no pair form, /pair -> 404).
    let mut dev_only = ServerConfig::new(&db);
    dev_only.port = 0;
    dev_only.device_auth = true;
    dev_only.auth_dir = Some(auth_dir.clone());
    dev_only.poll_ms = 25;
    let dsrv = start_server(dev_only).await.unwrap();
    let dl = raw_http(dsrv.addr(), "GET", "/", &[], None).await;
    assert_eq!(dl.status, 401);
    assert!(dl.body().contains("id=\"pair-code\"") && dl.body().contains("imp pair"));
    assert!(!dl.body().contains("id=\"tok\""));
    dsrv.shutdown().await;

    let mut tok_only = ServerConfig::new(&db);
    tok_only.port = 0;
    tok_only.auth_token = Some(tok.into());
    tok_only.auth_dir = Some(auth_dir.clone());
    tok_only.poll_ms = 25;
    let tsrv = start_server(tok_only).await.unwrap();
    let tl = raw_http(tsrv.addr(), "GET", "/", &[], None).await;
    assert_eq!(tl.status, 401);
    assert!(tl.body().contains("id=\"tok\"") && !tl.body().contains("id=\"pair-code\""));
    assert_eq!(raw_http(tsrv.addr(), "GET", "/pair", &[], None).await.status, 404);
    assert_eq!(raw_http(tsrv.addr(), "POST", "/api/auth/pair/web", &[], Some("{}")).await.status, 404);
    tsrv.shutdown().await;
}

#[tokio::test]
async fn tailscale_m1_remote_access_probe_states_rbac_and_timeout() {
    let (tmp, db, auth_dir) = setup_dirs();
    let tok = "ts-remote-secret-432";
    let auth = format!("Bearer {tok}");
    let state_file = tmp.path().join("mode.txt");
    let port_file = tmp.path().join("port.txt");
    let log_file = tmp.path().join("calls.log");
    let stub = write_stub_script(
        tmp.path(),
        "tailscale-stub",
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> "{log}"
mode=$(cat "{mode}")
port=$(cat "{port}")
case "$mode:$*" in
  daemon_stopped:*) echo "failed to connect to local tailscaled" >&2; exit 1 ;;
  slow:*) sleep 10; exit 0 ;;
  needs_login:"status --json")
    printf '{{"BackendState":"NeedsLogin","AuthURL":"https://login.tailscale.com/a/secret-auth-url"}}\n' ;;
  expired_key:"status --json")
    printf '{{"BackendState":"Running","Self":{{"DNSName":"box.tail1234.ts.net.","KeyExpiry":"2020-01-01T00:00:00Z"}}}}\n' ;;
  needs_machine_auth:"status --json")
    printf '{{"BackendState":"NeedsMachineAuth"}}\n' ;;
  cert_pending:"status --json")
    printf '{{"BackendState":"Running","Self":{{"DNSName":"box.tail1234.ts.net."}},"CurrentTailnet":{{"Name":"tail1234.ts.net","MagicDNSEnabled":true}},"CertDomains":[]}}\n' ;;
  *:"status --json")
    printf '{{"BackendState":"Running","Self":{{"DNSName":"box.tail1234.ts.net."}},"CurrentTailnet":{{"Name":"tail1234.ts.net","MagicDNSEnabled":true}},"CertDomains":["box.tail1234.ts.net"]}}\n' ;;
  off:"serve status --json")
    printf '{{}}\n' ;;
  active:"serve status --json"|cert_pending:"serve status --json")
    printf '{{"TCP":{{"443":{{"HTTPS":true}}}},"Web":{{"box.tail1234.ts.net:443":{{"Handlers":{{"/":{{"Proxy":"http://127.0.0.1:%s"}}}}}}}},"AllowFunnel":{{"box.tail1234.ts.net:443":false}}}}\n' "$port" ;;
  funnel_warning:"serve status --json")
    printf '{{"TCP":{{"443":{{"HTTPS":true}}}},"Web":{{"box.tail1234.ts.net:443":{{"Handlers":{{"/":{{"Proxy":"http://127.0.0.1:%s"}}}}}}}},"AllowFunnel":{{"box.tail1234.ts.net:443":true}}}}\n' "$port" ;;
  *) echo "unexpected: $*" >&2; exit 2 ;;
esac
"#,
            log = log_file.display(),
            mode = state_file.display(),
            port = port_file.display(),
        ),
    );

    let mut cfg = ServerConfig::new(&db).with_tailscale_bin(&stub);
    cfg.port = 0;
    cfg.auth_token = Some(tok.into());
    cfg.device_auth = true;
    cfg.auth_dir = Some(auth_dir.clone());
    cfg.public_url = Some("https://box.tail1234.ts.net".into());
    cfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    cfg.poll_ms = 25;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    std::fs::write(&port_file, addr.port().to_string()).unwrap();
    std::fs::write(&state_file, "active").unwrap();

    // Mint an active pairing + read_only device + owner device to verify RBAC & zero secret leak.
    let active_offer = start_offer(addr, "", tok, "owner", "Pending").await;
    let ro_offer = start_offer(addr, "", tok, "read_only", "RO").await;
    let ro_ex: Value = serde_json::from_str(
        raw_http(
            addr,
            "POST",
            "/api/auth/pair/exchange",
            &[("Content-Type", "application/json")],
            Some(&json!({ "code": ro_offer["code"] }).to_string()),
        )
        .await
        .body(),
    )
    .unwrap();
    let ro_bearer = format!("Bearer {}", ro_ex["access_token"].as_str().unwrap());

    assert_eq!(raw_http(addr, "GET", "/api/auth/remote-access", &[], None).await.status, 401);
    for (label, hdrs) in [
        ("read_only", vec![("Authorization", ro_bearer.as_str())]),
        ("agent principal", vec![("Authorization", auth.as_str()), ("x-impromptu-principal", "agent:w1")]),
        ("webmcp source", vec![("Authorization", auth.as_str()), ("x-impromptu-source", "webmcp")]),
        ("agent caller", vec![("Authorization", auth.as_str()), ("x-imp-caller", "agent")]),
        ("tainted", vec![("Authorization", auth.as_str()), ("x-impromptu-tainted", "1")]),
        ("imp tainted", vec![("Authorization", auth.as_str()), ("x-imp-tainted", "true")]),
        ("untrusted prov", vec![("Authorization", auth.as_str()), ("x-impromptu-provenance", "untrusted_data")]),
    ] {
        let r = raw_http(addr, "GET", "/api/auth/remote-access", &hdrs, None).await;
        assert_eq!(r.status, 403, "expected 403 for {label}, got {}", r.status);
    }

    for (mode, want_state, want_url) in [
        ("off", "off", None),
        ("daemon_stopped", "daemon_stopped", None),
        ("needs_login", "needs_login", None),
        ("expired_key", "needs_login", None),
        ("needs_machine_auth", "needs_machine_auth", None),
        ("cert_pending", "cert_pending", Some("https://box.tail1234.ts.net")),
        ("active", "active", Some("https://box.tail1234.ts.net")),
        ("funnel_warning", "funnel_warning", Some("https://box.tail1234.ts.net")),
    ] {
        std::fs::write(&state_file, mode).unwrap();
        let r = raw_http(addr, "GET", "/api/auth/remote-access", &[("Authorization", &auth)], None).await;
        assert_eq!(r.status, 200, "mode={mode}: {}", r.body());
        assert_eq!(header_val(&r.headers, "cache-control"), Some("private, no-store"));
        assert!(!r.body().contains(tok));
        assert!(!r.body().contains("secret-auth-url"));
        assert!(!r.body().contains(active_offer["qr_code"].as_str().unwrap()));
        assert!(!r.body().contains(active_offer["code"].as_str().unwrap()));
        let j: Value = serde_json::from_str(r.body()).unwrap();
        assert_eq!(j["state"], want_state, "mode={mode}: {j}");
        assert_eq!(j["https_url"].as_str(), want_url, "mode={mode}: {j}");
        assert_eq!(j["public_url"], "https://box.tail1234.ts.net");
        assert_eq!(j["device_auth"], true);
        assert_eq!(j["trusted_proxies_configured"], true);
        assert_eq!(j["allow_funnel"], false);
        assert!(!j["hints"].as_array().unwrap().is_empty(), "mode={mode}: {j}");
    }

    // Timeout cap <= 2 s (allow small process-spawn/HTTP scheduling overhead).
    std::fs::write(&state_file, "slow").unwrap();
    let t0 = Instant::now();
    let slow = raw_http(addr, "GET", "/api/auth/remote-access", &[("Authorization", &auth)], None).await;
    let elapsed = t0.elapsed();
    assert_eq!(slow.status, 200, "{}", slow.body());
    assert!(elapsed < Duration::from_secs(3), "probe exceeded 2s cap: {elapsed:?}");
    let slow_j: Value = serde_json::from_str(slow.body()).unwrap();
    assert_eq!(slow_j["state"], "daemon_stopped");

    // Verify strictly read-only invocations (zero host mutation).
    let calls = std::fs::read_to_string(&log_file).unwrap();
    for line in calls.lines() {
        assert!(
            matches!(line, "status --json" | "serve status --json"),
            "unexpected tailscale invocation: {line:?}"
        );
    }
    srv.shutdown().await;

    // not_installed when binary path does not exist (never touches host tailscaled).
    let mut missing_cfg = ServerConfig::new(&db)
        .with_tailscale_bin(tmp.path().join("does-not-exist-tailscale"));
    missing_cfg.port = 0;
    missing_cfg.auth_token = Some(tok.into());
    missing_cfg.auth_dir = Some(auth_dir.clone());
    missing_cfg.poll_ms = 25;
    let msrv = start_server(missing_cfg).await.unwrap();
    let mr = raw_http(
        msrv.addr(),
        "GET",
        "/api/auth/remote-access",
        &[("Authorization", &auth)],
        None,
    )
    .await;
    assert_eq!(mr.status, 200, "{}", mr.body());
    let mj: Value = serde_json::from_str(mr.body()).unwrap();
    assert_eq!(mj["state"], "not_installed");
    assert_eq!(mj["device_auth"], false);
    assert_eq!(mj["trusted_proxies_configured"], false);
    msrv.shutdown().await;
}

#[tokio::test]
async fn tailscale_m1_offline_store_helpers_and_qr_public_api() {
    let (tmp, db, auth_dir) = setup_dirs();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[ui]\ndevice_auth = true\nauth_dir = {:?}\npublic_url = \"https://box.tail1234.ts.net/imp\"\nbase_path = \"/imp\"\nport = 7700\n",
            auth_dir.to_string_lossy()
        ),
    )
    .unwrap();

    // Containment check rejects auth_dir inside store.db parent tree.
    let inside = db.parent().unwrap().join("auth");
    assert!(impromptu_ui::tailscale::open_offline_device_store(Some(&inside), &[db.as_path()]).is_err());

    let (offline, ui_cfg) =
        impromptu_ui::tailscale::open_offline_device_store_for_config(Some(&cfg_path), &[db.as_path()])
            .unwrap();
    assert!(offline.instance_id.starts_with("inst_"));
    let base_url = impromptu_ui::tailscale::resolve_pairing_base_url(&ui_cfg);
    assert_eq!(base_url.as_deref(), Some("https://box.tail1234.ts.net/imp"));
    assert_eq!(
        impromptu_ui::tailscale::resolve_local_pairing_base_url(&ui_cfg),
        "http://127.0.0.1:7700/imp"
    );

    let o1 = offline
        .start_pairing(impromptu_ui::tailscale::OfflinePairRequest {
            principal: "human:owner".into(),
            scope: DeviceScope::Owner,
            label: Some("CLI Phone".into()),
            ttl_secs: 300,
            base_url,
        })
        .unwrap();
    let web_url = o1.web_pair_url.as_deref().unwrap();
    assert!(web_url.starts_with("https://box.tail1234.ts.net/imp/pair#code="));
    let qr = impromptu_ui::tailscale::encode_qr(web_url).unwrap();
    let rendered = impromptu_ui::tailscale::render_qr_terminal(&qr);
    assert!(rendered.contains('█') && rendered.lines().count() > 10);

    // Pair two devices and revoke_all_devices cleanly.
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    offline
        .store
        .exchange_pairing(
            impromptu_ui::device_auth::PairExchangeInput {
                code: o1.code,
                ..Default::default()
            },
            ip,
            &offline.instance_id,
        )
        .unwrap();
    let o2 = offline
        .start_pairing(impromptu_ui::tailscale::OfflinePairRequest {
            principal: "human:owner".into(),
            scope: DeviceScope::ReadOnly,
            label: Some("CLI Tablet".into()),
            ttl_secs: 300,
            base_url: None,
        })
        .unwrap();
    offline
        .store
        .exchange_pairing(
            impromptu_ui::device_auth::PairExchangeInput {
                code: o2.code,
                ..Default::default()
            },
            ip,
            &offline.instance_id,
        )
        .unwrap();
    assert_eq!(offline.list_devices().unwrap().len(), 2);
    assert_eq!(offline.revoke_all_devices().unwrap(), 2);
    assert_eq!(offline.revoke_all_devices().unwrap(), 0);
    assert!(offline.list_devices().unwrap().iter().all(|d| d.revoked_at_ms.is_some()));
}
