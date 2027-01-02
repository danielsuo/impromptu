//! Integration tests for the stateless, zero-authority `StaticUiHost` (`clients/web/src/static_host.rs`).

use axum::body::{Body, Bytes};
use axum::extract::OriginalUri;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::Router;
use impromptu_ui::settings::IpCidr;
use impromptu_ui::static_host::{
    build_static_shell_html, FrameRateLimitConfig, StaticUiConfig, StaticUiHost,
    StaticUiHostError, StoreEndpoint, FRAME_NONCE_PLACEHOLDER, MAX_FRAME_HTML_BYTES,
    STATIC_UI_MIN_PROTOCOL_VERSION, STATIC_UI_PROTOCOL_VERSION,
};
use reqwest::redirect::Policy;
use reqwest::{Client, Url};
use serde_json::Value;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio_stream::wrappers::ReceiverStream;

struct Spawned {
    addr: SocketAddr,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for Spawned {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_router(router: Router) -> Spawned {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Spawned { addr, handle }
}

fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build client")
}

/// Sends a raw HTTP/1.1 request without client-side URL normalization (for `..` and `//` probes).
async fn raw_http_status(addr: SocketAddr, method: &str, target: &str) -> u16 {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let req = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.expect("write request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf);
    let first_line = text.lines().next().unwrap_or("");
    first_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("unexpected status line for {target}: {first_line:?}"))
}

fn extract_csp_nonce(csp: &str) -> String {
    let marker = "'nonce-";
    let start = csp.find(marker).expect("nonce in CSP") + marker.len();
    let end = csp[start..].find('\'').expect("closing quote") + start;
    csp[start..end].to_string()
}

#[test]
fn zero_store_coupling_and_hygiene_audit() {
    for (name, src) in [
        ("static_host.rs", include_str!("../src/static_host.rs")),
        ("static_host/plugin_assets.rs", include_str!("../src/static_host/plugin_assets.rs")),
        ("static_host/proxy.rs", include_str!("../src/static_host/proxy.rs")),
        ("static_host/rate_limit.rs", include_str!("../src/static_host/rate_limit.rs")),
    ] {
        for forbidden in [
            "impromptu_store",
            "impromptu_swarm",
            "impromptu_services",
            "StoreBackend",
            "PluginHost",
            "AgentServices",
            "rusqlite",
            "config.toml",
            "AppState",
            "super::api",
            "crate::api",
            "#[allow(",
            ".unwrap()",
            ".expect(",
            ".unwrap_or_default()",
        ] {
            assert!(!src.contains(forbidden), "{name} must not contain `{forbidden}`");
        }
        for line in src.lines().filter(|l| l.trim_start().starts_with("use ")) {
            assert!(!line.contains("Store"), "unexpected Store import in {name}: {line}");
        }
    }

    // Construct with zero database, store, network, or filesystem state.
    let host = StaticUiHost::builder(StaticUiConfig::default()).build().expect("default build");
    assert!(!host.proxy_enabled());
    assert!(host.stores().is_empty());
    let _router = host.router();
}

#[tokio::test]
async fn probes_and_hello_are_declarative_and_never_call_upstream() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let upstream = spawn_router(Router::new().fallback(move || {
        let h = Arc::clone(&hits_c);
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    }))
    .await;

    let mut cfg = StaticUiConfig {
        ui_version: "1.2.3".into(),
        asset_manifest_hash: "0123456789abcdef".into(),
        default_stores: vec![StoreEndpoint::direct("direct-a", "https://store-a.example.com")],
        ..StaticUiConfig::default()
    };
    cfg.proxy_stores
        .insert("alpha".into(), Url::parse(&format!("http://{}/secret", upstream.addr)).unwrap());
    let host = StaticUiHost::builder(cfg).build().expect("build host");
    assert!(host.proxy_enabled());
    let srv = spawn_router(host.router()).await;
    let client = http_client();

    let mut probe_boot_id: Option<String> = None;
    for path in ["/healthz", "/readyz"] {
        let resp = client.get(format!("http://{}{path}", srv.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["cache-control"], "no-store");
        assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true, "{path}: {body}");
        assert_eq!(body["role"], "ui", "{path}: {body}");
        assert_eq!(body["ui_version"], "1.2.3", "{path}: {body}");
        let bid = body["boot_id"].as_str().filter(|s| !s.is_empty()).expect("boot_id");
        if let Some(prev) = probe_boot_id.as_deref() {
            assert_eq!(bid, prev, "/healthz and /readyz boot_id must agree");
        } else {
            probe_boot_id = Some(bid.to_string());
        }
    }

    for path in ["/api/hello", "/.well-known/impromptu", "/config.json"] {
        let resp = client.get(format!("http://{}{path}", srv.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["cache-control"], "no-store");
        let raw = resp.text().await.unwrap();
        assert!(
            !raw.contains(&upstream.addr.to_string()) && !raw.contains("/secret"),
            "hello must not leak internal proxy upstream URL: {raw}"
        );
        let body: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(body["service"], "impromptu");
        assert_eq!(body["role"], "ui");
        assert_eq!(body["protocol_version"], STATIC_UI_PROTOCOL_VERSION);
        assert_eq!(body["min_protocol_version"], STATIC_UI_MIN_PROTOCOL_VERSION);
        assert_eq!(body["ui_version"], "1.2.3");
        assert_eq!(body["asset_manifest_hash"], "0123456789abcdef");
        assert_eq!(body["base_path"], "");
        assert_eq!(
            body["stores"],
            serde_json::json!([
                { "id": "direct-a", "url": "https://store-a.example.com", "proxied": false },
                { "id": "alpha", "url": "/stores/alpha", "proxied": true }
            ])
        );
        if path == "/config.json" {
            assert_eq!(body.get("default_store"), Some(&Value::Null));
        } else {
            assert_eq!(body.get("default_store"), None, "{path} must omit default_store");
        }
    }

    assert_eq!(hits.load(Ordering::SeqCst), 0, "probes/hello must make zero upstream calls");
}

#[tokio::test]
async fn config_json_default_store_selection_head_method_and_hello_isolation() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    let upstream = spawn_router(Router::new().fallback(move || {
        let h = Arc::clone(&hits_c);
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    }))
    .await;

    // 1. Default config (0 stores, default_store: None) -> `"default_store": null`.
    let empty_host = StaticUiHost::builder(StaticUiConfig::default()).build().expect("empty build");
    let empty_srv = spawn_router(empty_host.router()).await;
    let client = http_client();
    let empty_cfg: Value = client
        .get(format!("http://{}/config.json", empty_srv.addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty_cfg.get("default_store"), Some(&Value::Null));
    assert_eq!(empty_cfg["stores"], serde_json::json!([]));

    // 2. Multi-store selection: 2nd direct store, then proxied store (no upstream calls, no URL leak).
    for selected in ["direct-b", "alpha"] {
        let mut cfg = StaticUiConfig {
            ui_version: "2.0.0".into(),
            asset_manifest_hash: "fedcba9876543210".into(),
            default_stores: vec![
                StoreEndpoint::direct("direct-a", "https://store-a.example.com"),
                StoreEndpoint::direct("direct-b", "https://store-b.example.com"),
            ],
            default_store: Some(selected.into()),
            ..StaticUiConfig::default()
        };
        cfg.proxy_stores.insert(
            "alpha".into(),
            Url::parse(&format!("http://{}/internal-secret", upstream.addr)).unwrap(),
        );
        let host = StaticUiHost::builder(cfg).build().expect("build multi-store host");
        let srv = spawn_router(host.router()).await;

        let resp = client.get(format!("http://{}/config.json", srv.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["content-type"], "application/json; charset=utf-8");
        assert_eq!(resp.headers()["cache-control"], "no-store");
        assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
        let raw = resp.text().await.unwrap();
        assert!(
            !raw.contains(&upstream.addr.to_string()) && !raw.contains("/internal-secret"),
            "config.json must not leak proxy upstream URL: {raw}"
        );
        let body: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(body["service"], "impromptu");
        assert_eq!(body["role"], "ui");
        assert_eq!(body["protocol_version"], STATIC_UI_PROTOCOL_VERSION);
        assert_eq!(body["min_protocol_version"], STATIC_UI_MIN_PROTOCOL_VERSION);
        assert_eq!(body["ui_version"], "2.0.0");
        assert_eq!(body["asset_manifest_hash"], "fedcba9876543210");
        assert_eq!(body["base_path"], "");
        assert_eq!(body["default_store"], selected);
        assert_eq!(
            body["stores"],
            serde_json::json!([
                { "id": "direct-a", "url": "https://store-a.example.com", "proxied": false },
                { "id": "direct-b", "url": "https://store-b.example.com", "proxied": false },
                { "id": "alpha", "url": "/stores/alpha", "proxied": true }
            ])
        );

        let head = client.head(format!("http://{}/config.json", srv.addr)).send().await.unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(head.headers()["content-type"], "application/json; charset=utf-8");
        assert_eq!(head.headers()["cache-control"], "no-store");
        assert_eq!(head.headers()["x-content-type-options"], "nosniff");
        assert!(head.bytes().await.unwrap().is_empty());

        let post = client.post(format!("http://{}/config.json", srv.addr)).send().await.unwrap();
        assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);

        for hello_path in ["/api/hello", "/.well-known/impromptu"] {
            let h_resp =
                client.get(format!("http://{}{hello_path}", srv.addr)).send().await.unwrap();
            assert_eq!(h_resp.status(), StatusCode::OK);
            let h_body: Value = h_resp.json().await.unwrap();
            assert_eq!(h_body.get("default_store"), None, "{hello_path} must omit default_store");
        }

        for missing in [
            "/unknown-route",
            "/unknown.json",
            "/api/state",
            "/api/models/catalog",
            "/api/plugins",
        ] {
            let m_resp = client.get(format!("http://{}{missing}", srv.addr)).send().await.unwrap();
            assert_eq!(m_resp.status(), StatusCode::NOT_FOUND, "{missing}");
        }
    }

    // 3. Nested `base_path = "/imp"`: `/imp/config.json` serves `default_store` + `base_path: "/imp"`,
    // while root `/.well-known/impromptu` and `/imp/api/hello` omit `default_store`.
    let mut bp_cfg = StaticUiConfig {
        base_path: "/imp".into(),
        ui_version: "2.0.0".into(),
        asset_manifest_hash: "fedcba9876543210".into(),
        default_stores: vec![StoreEndpoint::direct("direct-a", "https://store-a.example.com")],
        default_store: Some("alpha".into()),
        ..StaticUiConfig::default()
    };
    bp_cfg.proxy_stores.insert(
        "alpha".into(),
        Url::parse(&format!("http://{}/internal-secret", upstream.addr)).unwrap(),
    );
    let bp_host = StaticUiHost::builder(bp_cfg).build().expect("build base_path host");
    let bp_srv = spawn_router(bp_host.router()).await;

    let bp_cfg_resp =
        client.get(format!("http://{}/imp/config.json", bp_srv.addr)).send().await.unwrap();
    assert_eq!(bp_cfg_resp.status(), StatusCode::OK);
    assert_eq!(bp_cfg_resp.headers()["content-type"], "application/json; charset=utf-8");
    assert_eq!(bp_cfg_resp.headers()["cache-control"], "no-store");
    assert_eq!(bp_cfg_resp.headers()["x-content-type-options"], "nosniff");
    let bp_raw = bp_cfg_resp.text().await.unwrap();
    assert!(
        !bp_raw.contains(&upstream.addr.to_string()) && !bp_raw.contains("/internal-secret"),
        "/imp/config.json must not leak proxy upstream URL: {bp_raw}"
    );
    let bp_body: Value = serde_json::from_str(&bp_raw).unwrap();
    assert_eq!(bp_body["service"], "impromptu");
    assert_eq!(bp_body["role"], "ui");
    assert_eq!(bp_body["protocol_version"], STATIC_UI_PROTOCOL_VERSION);
    assert_eq!(bp_body["min_protocol_version"], STATIC_UI_MIN_PROTOCOL_VERSION);
    assert_eq!(bp_body["ui_version"], "2.0.0");
    assert_eq!(bp_body["asset_manifest_hash"], "fedcba9876543210");
    assert_eq!(bp_body["base_path"], "/imp");
    assert_eq!(bp_body["default_store"], "alpha");
    assert_eq!(
        bp_body["stores"],
        serde_json::json!([
            { "id": "direct-a", "url": "https://store-a.example.com", "proxied": false },
            { "id": "alpha", "url": "/imp/stores/alpha", "proxied": true }
        ])
    );

    let bp_head =
        client.head(format!("http://{}/imp/config.json", bp_srv.addr)).send().await.unwrap();
    assert_eq!(bp_head.status(), StatusCode::OK);
    assert_eq!(bp_head.headers()["cache-control"], "no-store");
    assert_eq!(bp_head.headers()["x-content-type-options"], "nosniff");
    assert!(bp_head.bytes().await.unwrap().is_empty());

    let bp_post =
        client.post(format!("http://{}/imp/config.json", bp_srv.addr)).send().await.unwrap();
    assert_eq!(bp_post.status(), StatusCode::METHOD_NOT_ALLOWED);

    for hello_url in [
        format!("http://{}/.well-known/impromptu", bp_srv.addr),
        format!("http://{}/imp/api/hello", bp_srv.addr),
    ] {
        let h_resp = client.get(&hello_url).send().await.unwrap();
        assert_eq!(h_resp.status(), StatusCode::OK, "{hello_url}");
        let h_body: Value = h_resp.json().await.unwrap();
        assert_eq!(h_body["base_path"], "/imp", "{hello_url}");
        assert_eq!(h_body.get("default_store"), None, "{hello_url} must omit default_store");
    }

    assert_eq!(hits.load(Ordering::SeqCst), 0, "/config.json must make zero upstream calls");
}

#[tokio::test]
async fn embedded_pwa_bundle_cache_control_shell_csp_and_etag_304() {
    // Base64 of 32 zero bytes (valid CSP sha256 source).
    let hash = "'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='";
    let cfg = StaticUiConfig {
        allowed_store_origins: vec!["https://Store-A.EXAMPLE.com:443".into()],
        allow_any_https_store: true,
        shell_script_hashes: vec![hash.into()],
        ..StaticUiConfig::default()
    };
    let host = StaticUiHost::builder(cfg)
        .embedded_asset("index.html", "<h1>index</h1>")
        .embedded_assets([
            ("/shell.html", "<h1>shell</h1>"),
            ("sw.js", "self.addEventListener('install',()=>{});"),
            ("manifest.webmanifest", "{\"name\":\"Impromptu\"}"),
            ("assets/0123456789abcdef/ui/boot.js", "export const ok = true;"),
            ("assets/chunk-a1b2c3d4.css", "body{margin:0}"),
            ("assets/plain.js", "console.log(1);"),
            ("assets/icon.svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
            ("plugin-assets/demo/fedcba9876543210/ui/mod.js", "export default 1;"),
            ("assets/0123456789abcdef/bad.html", "<script>alert(1)</script>"),
        ])
        .build()
        .expect("build host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();

    for (path, expected) in [
        ("/", "<h1>index</h1>"),
        ("/index.html", "<h1>index</h1>"),
        ("/shell.html", "<h1>shell</h1>"),
    ] {
        let resp = client.get(format!("http://{}{path}", srv.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        assert_eq!(resp.headers()["content-type"], "text/html; charset=utf-8");
        assert_eq!(resp.headers()["cache-control"], "no-cache");
        assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
        assert_eq!(resp.headers()["referrer-policy"], "no-referrer");
        assert_eq!(resp.headers()["x-frame-options"], "DENY");
        let csp = resp.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("connect-src 'self' https://store-a.example.com https:;"), "{csp}");
        assert!(csp.contains(hash), "{csp}");
        assert!(!csp.contains("unsafe-eval") && !csp.contains("unsafe-inline"), "{csp}");
        assert_eq!(resp.text().await.unwrap(), expected);
    }

    let sw = client.get(format!("http://{}/sw.js", srv.addr)).send().await.unwrap();
    assert_eq!(sw.status(), StatusCode::OK);
    assert_eq!(sw.headers()["content-type"], "text/javascript; charset=utf-8");
    assert_eq!(sw.headers()["cache-control"], "no-cache");

    let mf = client.get(format!("http://{}/manifest.webmanifest", srv.addr)).send().await.unwrap();
    assert_eq!(mf.status(), StatusCode::OK);
    assert_eq!(mf.headers()["content-type"], "application/manifest+json; charset=utf-8");
    assert_eq!(mf.headers()["cache-control"], "no-cache");

    for hashed in [
        "/assets/0123456789abcdef/ui/boot.js",
        "/assets/chunk-a1b2c3d4.css",
        "/plugin-assets/demo/fedcba9876543210/ui/mod.js",
    ] {
        let resp = client.get(format!("http://{}{hashed}", srv.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{hashed}");
        assert_eq!(resp.headers()["cache-control"], "public, max-age=31536000, immutable");
        assert_eq!(resp.headers()["content-security-policy"], "default-src 'none'; sandbox");
        assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    }

    let plain = client.get(format!("http://{}/assets/plain.js", srv.addr)).send().await.unwrap();
    assert_eq!(plain.headers()["cache-control"], "no-cache");

    let svg = client.get(format!("http://{}/assets/icon.svg", srv.addr)).send().await.unwrap();
    assert_eq!(svg.headers()["content-type"], "image/svg+xml");
    assert_eq!(svg.headers()["content-security-policy"], "default-src 'none'; sandbox");

    let bad_html = client
        .get(format!("http://{}/assets/0123456789abcdef/bad.html", srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_html.status(), StatusCode::NOT_FOUND);

    // Weak ETag + If-None-Match -> 304 with 0-byte body.
    let boot_url = format!("http://{}/assets/0123456789abcdef/ui/boot.js", srv.addr);
    let first = client.get(&boot_url).send().await.unwrap();
    let etag = first.headers()["etag"].to_str().unwrap().to_string();
    assert!(etag.starts_with("W/\"") && etag.ends_with('"'), "expected weak ETag: {etag}");
    let strong = etag.strip_prefix("W/").unwrap().to_string();
    for inm in [etag.clone(), strong, format!("\"other\", {etag}"), "*".to_string()] {
        let r = client.get(&boot_url).header("if-none-match", &inm).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_MODIFIED, "If-None-Match: {inm}");
        assert_eq!(r.headers()["etag"], etag.as_str());
        assert_eq!(r.bytes().await.unwrap().len(), 0);
    }
    let miss = client.get(&boot_url).header("if-none-match", "W/\"stale\"").send().await.unwrap();
    assert_eq!(miss.status(), StatusCode::OK);
    assert_eq!(miss.text().await.unwrap(), "export const ok = true;");
}

#[tokio::test]
async fn disk_ui_dir_overlay_pre_body_304_mutation_and_symlink_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.js");
    std::fs::write(&secret, "SECRET").unwrap();

    std::fs::write(dir.path().join("index.html"), "<h1>disk</h1>").unwrap();
    let asset_dir = dir.path().join("assets/0123456789abcdef");
    std::fs::create_dir_all(&asset_dir).unwrap();
    let app_js = asset_dir.join("app.js");
    std::fs::write(&app_js, "const v = 1;").unwrap();
    // Backdate mtime past the 50ms racy-mtime guard without sleeping.
    let old_mtime = SystemTime::now() - Duration::from_secs(5);
    std::fs::File::options().write(true).open(&app_js).unwrap().set_modified(old_mtime).unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, asset_dir.join("escape.js")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("assets/escape_dir")).unwrap();
    }

    let cfg = StaticUiConfig { ui_dir: Some(dir.path().to_path_buf()), ..StaticUiConfig::default() };
    let host = StaticUiHost::builder(cfg)
        .embedded_asset("index.html", "<h1>embedded</h1>")
        .embedded_asset("sw.js", "// embedded sw")
        .embedded_asset("assets/0123456789abcdef/escape.js", "// must not shadow symlink")
        .build()
        .expect("build host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();

    // Disk overrides embedded; absent disk file falls back to embedded.
    let idx = client.get(format!("http://{}/", srv.addr)).send().await.unwrap();
    assert_eq!(idx.text().await.unwrap(), "<h1>disk</h1>");
    let sw = client.get(format!("http://{}/sw.js", srv.addr)).send().await.unwrap();
    assert_eq!(sw.text().await.unwrap(), "// embedded sw");

    // Warm disk ETag cache.
    let url = format!("http://{}/assets/0123456789abcdef/app.js", srv.addr);
    let r1 = client.get(&url).send().await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let etag1 = r1.headers()["etag"].to_str().unwrap().to_string();
    assert_eq!(r1.text().await.unwrap(), "const v = 1;");

    // Prove 304 short-circuits BEFORE opening/reading the file body.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&app_js, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::File::open(&app_js).is_err();
        let r_304 = client.get(&url).header("if-none-match", &etag1).send().await.unwrap();
        assert_eq!(r_304.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(r_304.bytes().await.unwrap().len(), 0);
        if unreadable {
            let r_uncond = client.get(&url).send().await.unwrap();
            assert_eq!(r_uncond.status(), StatusCode::FORBIDDEN);
        }
        std::fs::set_permissions(&app_js, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    // Mutate bytes (same length, newer mtime) -> ETag changes and returns 200.
    std::fs::write(&app_js, "const v = 2;").unwrap();
    let r2 = client.get(&url).header("if-none-match", &etag1).send().await.unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let etag2 = r2.headers()["etag"].to_str().unwrap().to_string();
    assert_ne!(etag1, etag2);
    assert_eq!(r2.text().await.unwrap(), "const v = 2;");

    // Symlink file or symlink dir fails closed with 403 and does not fall back to embedded asset.
    #[cfg(unix)]
    {
        for path in [
            "/assets/0123456789abcdef/escape.js",
            "/assets/escape_dir/secret.js",
        ] {
            let esc = client
                .get(format!("http://{}{path}", srv.addr))
                .send()
                .await
                .unwrap();
            assert_eq!(esc.status(), StatusCode::FORBIDDEN, "{path}");
            assert_eq!(esc.text().await.unwrap(), "", "{path}");
        }
    }
}

#[tokio::test]
async fn frame_endpoints_emit_strict_csp_and_fresh_nonces() {
    let host = StaticUiHost::builder(StaticUiConfig::default())
        .embedded_asset(
            "frame/custom.html",
            format!("<script nonce=\"{FRAME_NONCE_PLACEHOLDER}\">/* ok */</script>"),
        )
        .embedded_asset("frame/script.js", "export const x = 1;")
        .build()
        .expect("build host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();

    let url = format!("http://{}/imp-frame.html", srv.addr);
    let r1 = client
        .get(&url)
        .header("sec-fetch-site", "same-origin")
        .header("if-none-match", "*")
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers()["content-type"], "text/html; charset=utf-8");
    assert_eq!(r1.headers()["cache-control"], "no-store");
    assert_eq!(r1.headers()["x-content-type-options"], "nosniff");
    assert_eq!(r1.headers()["referrer-policy"], "no-referrer");
    assert_eq!(r1.headers()["cross-origin-resource-policy"], "same-origin");
    assert!(r1.headers().contains_key("permissions-policy"));
    let csp1 = r1.headers()["content-security-policy"].to_str().unwrap().to_string();
    for required in [
        "default-src 'none'",
        "script-src 'self' 'nonce-",
        "connect-src 'none'",
        "worker-src 'none'",
        "frame-src 'none'",
        "object-src 'none'",
        "form-action 'none'",
        "base-uri 'none'",
        "sandbox allow-scripts",
        "frame-ancestors 'self'",
    ] {
        assert!(csp1.contains(required), "missing `{required}` in CSP: {csp1}");
    }
    for banned in ["unsafe-eval", "unsafe-inline", "allow-same-origin", "blob:"] {
        assert!(!csp1.contains(banned), "forbidden `{banned}` in CSP: {csp1}");
    }
    let nonce1 = extract_csp_nonce(&csp1);
    let body1 = r1.text().await.unwrap();
    assert!(body1.contains(&format!("nonce=\"{nonce1}\"")));
    assert!(!body1.contains(FRAME_NONCE_PLACEHOLDER));

    let r2 = client.get(&url).send().await.unwrap();
    let nonce2 = extract_csp_nonce(r2.headers()["content-security-policy"].to_str().unwrap());
    assert_ne!(nonce1, nonce2, "each frame response must receive a fresh nonce");

    let cross = client.get(&url).header("sec-fetch-site", "cross-site").send().await.unwrap();
    assert_eq!(cross.status(), StatusCode::FORBIDDEN);
    let dup_site = client
        .get(&url)
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(dup_site.status(), StatusCode::FORBIDDEN);

    let custom = client.get(format!("http://{}/frame/custom.html", srv.addr)).send().await.unwrap();
    assert_eq!(custom.status(), StatusCode::OK);
    let cn = extract_csp_nonce(custom.headers()["content-security-policy"].to_str().unwrap());
    assert!(custom.text().await.unwrap().contains(&format!("nonce=\"{cn}\"")));

    assert_eq!(
        client.get(format!("http://{}/frame/missing.html", srv.addr)).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client.get(format!("http://{}/frame/script.js", srv.addr)).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn path_traversal_and_proxy_disabled_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let host = StaticUiHost::builder(StaticUiConfig {
        ui_dir: Some(dir.path().to_path_buf()),
        ..StaticUiConfig::default()
    })
    .build()
    .expect("build host");
    let srv = spawn_router(host.router()).await;

    for target in ["/stores/ok", "/stores/ok/", "/stores/ok/api/v1/read", "/stores/evil/api/v1/read"]
    {
        assert_eq!(raw_http_status(srv.addr, "GET", target).await, 404, "{target}");
    }

    for bad in [
        "/assets/../../etc/passwd",
        "/assets/%2e%2e/secret",
        "/assets/%2e%2e%2fsecret.js",
        "/assets/%252e%252e/secret.js",
        "/assets/a%5cb.js",
        "/assets/a//b.js",
        "/assets/.hidden.js",
        "/assets/a%00b.js",
        "/plugin-assets/../../etc/passwd",
        "/plugin-assets/%2e%2e/secret.js",
        "/frame/../../etc/passwd",
        "/frame/%2e%2e/index.html",
    ] {
        assert_eq!(raw_http_status(srv.addr, "GET", bad).await, 400, "{bad}");
    }
}

#[tokio::test]
async fn proxy_allowlist_ssrf_headers_redirect_cookie_blob_and_body_limits() {
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_c = Arc::clone(&trap_hits);
    let trap = spawn_router(Router::new().fallback(move || {
        let h = Arc::clone(&trap_c);
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            "trapped"
        }
    }))
    .await;

    let up_hits = Arc::new(AtomicUsize::new(0));
    let up_c = Arc::clone(&up_hits);
    let trap_url = format!("http://{}/metadata", trap.addr);
    let upstream_router = Router::new()
        .route(
            "/base/redirect",
            get(move || {
                let loc = trap_url.clone();
                async move { (StatusCode::FOUND, [(header::LOCATION, loc)], "") }
            }),
        )
        .route(
            "/base/cookies",
            get(|| async {
                let mut h = HeaderMap::new();
                h.append(
                    header::SET_COOKIE,
                    HeaderValue::from_static(
                        "sid=1; Domain=example.com; Path=/; HttpOnly; SameSite=Lax",
                    ),
                );
                h.append(
                    header::SET_COOKIE,
                    HeaderValue::from_static("__Host-tok=bad; Path=/; Secure"),
                );
                h.append(header::SET_COOKIE, HeaderValue::from_static("pref=dark"));
                (StatusCode::OK, h, "ok")
            }),
        )
        .route(
            "/base/api/v1/blobs/doc",
            get(|| async {
                (
                    [
                        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                        (header::CONTENT_DISPOSITION, "inline"),
                    ],
                    "<script>x</script>",
                )
            }),
        )
        .route(
            "/base/api/v1/blobs/img",
            get(|| async { ([(header::CONTENT_TYPE, "image/png")], "pngbytes") }),
        )
        .route(
            "/base/api/v1/blobs/dup-ct",
            get(|| async {
                let mut h = HeaderMap::new();
                h.append(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
                h.append(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
                (StatusCode::OK, h, "<script>x</script>")
            }),
        )
        .fallback(any(move |method: Method, OriginalUri(uri): OriginalUri, hdrs: HeaderMap, body: Bytes| {
            let h = Arc::clone(&up_c);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                let seen: BTreeMap<String, String> = hdrs
                    .iter()
                    .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                    .collect();
                let payload = serde_json::json!({
                    "method": method.as_str(),
                    "path_and_query": uri.path_and_query().map(|p| p.as_str()).unwrap_or(""),
                    "headers": seen,
                    "body": String::from_utf8_lossy(&body),
                });
                let mut out = HeaderMap::new();
                out.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
                out.insert(header::CONNECTION, HeaderValue::from_static("x-resp-hop"));
                out.insert(HeaderName::from_static("keep-alive"), HeaderValue::from_static("timeout=5"));
                out.insert(header::PROXY_AUTHENTICATE, HeaderValue::from_static("Basic"));
                out.insert(HeaderName::from_static("trailers"), HeaderValue::from_static("x-end"));
                out.insert(HeaderName::from_static("x-resp-hop"), HeaderValue::from_static("drop"));
                out.insert(HeaderName::from_static("clear-site-data"), HeaderValue::from_static("\"cookies\", \"storage\""));
                out.insert(HeaderName::from_static("service-worker-allowed"), HeaderValue::from_static("/"));
                out.insert(HeaderName::from_static("x-upstream-ok"), HeaderValue::from_static("yes"));
                (StatusCode::OK, out, payload.to_string())
            }
        }));
    let upstream = spawn_router(upstream_router).await;

    let mut cfg = StaticUiConfig { max_proxy_body_bytes: 64, ..StaticUiConfig::default() };
    cfg.proxy_stores
        .insert("ok".into(), Url::parse(&format!("http://{}/base", upstream.addr)).unwrap());
    let srv = spawn_router(StaticUiHost::builder(cfg).build().unwrap().router()).await;

    // Unknown store IDs -> 404.
    assert_eq!(raw_http_status(srv.addr, "GET", "/stores/evil/api/v1/read").await, 404);
    assert_eq!(raw_http_status(srv.addr, "GET", "/stores/OK/api/v1/read").await, 404);

    // Traversal, `@`, double-slash, and scheme smuggling -> 400.
    for bad in [
        "/stores/ok/..%2f..%2fadmin",
        "/stores/ok/../../admin",
        "/stores/ok/%2e%2e/admin",
        "/stores/ok/%252e%252e/admin",
        "/stores/ok/a%5cb",
        "/stores/ok/@attacker.com",
        "/stores/ok/%40attacker.com",
        "/stores/ok//attacker.com",
        "/stores/ok/https://attacker.com",
        "/stores/ok/http:attacker.com",
        "/stores/ok/http%3aattacker.com",
        "/stores/ok/api/%00",
        "/stores/ok/api/%zz",
        "/stores/../admin",
        "/stores/%2e%2e/admin",
    ] {
        assert_eq!(raw_http_status(srv.addr, "GET", bad).await, 400, "{bad}");
    }
    assert_eq!(raw_http_status(srv.addr, "TRACE", "/stores/ok/api/v1/read").await, 405);
    assert_eq!(up_hits.load(Ordering::SeqCst), 0, "rejected requests must never reach upstream");

    let client = http_client();

    // Redirects are never followed server-side.
    let redir = client.get(format!("http://{}/stores/ok/redirect", srv.addr)).send().await.unwrap();
    assert_eq!(redir.status(), StatusCode::FOUND);
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);

    // Set-Cookie isolation: strip Domain=, drop __Host-, force Path=/stores/ok/.
    let ck = client.get(format!("http://{}/stores/ok/cookies", srv.addr)).send().await.unwrap();
    let cookies: Vec<String> = ck
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert_eq!(
        cookies,
        vec![
            "sid=1; HttpOnly; SameSite=Lax; Path=/stores/ok/".to_string(),
            "pref=dark; Path=/stores/ok/".to_string(),
        ]
    );

    // Proxied blob hardening.
    let doc = client
        .get(format!("http://{}/stores/ok/api/v1/blobs/doc", srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(doc.headers()["x-content-type-options"], "nosniff");
    assert_eq!(doc.headers()["content-security-policy"], "sandbox");
    assert_eq!(doc.headers()["content-disposition"], "attachment");

    let img = client
        .get(format!("http://{}/stores/ok/api/v1/blobs/img", srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(img.headers()["x-content-type-options"], "nosniff");
    assert_eq!(img.headers()["content-security-policy"], "sandbox");
    assert!(!img.headers().contains_key(header::CONTENT_DISPOSITION));

    // Duplicate Content-Type headers and percent-encoded /blobs/ path still force attachment + sandbox.
    for blob_path in ["/stores/ok/api/v1/blobs/dup-ct", "/stores/ok/api/v1/%62lobs/dup-ct"] {
        let dup_ct = client
            .get(format!("http://{}{blob_path}", srv.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(dup_ct.headers()["content-security-policy"], "sandbox", "{blob_path}");
        assert_eq!(dup_ct.headers()["content-disposition"], "attachment", "{blob_path}");
        if blob_path.ends_with("/blobs/dup-ct") {
            assert_eq!(dup_ct.text().await.unwrap(), "<script>x</script>");
        }
    }

    // Header forwarding, hop-by-hop stripping, and untrusted forwarded-header stripping.
    let resp = client
        .get(format!("http://{}/stores/ok/api/v1/nodes/human:alice?limit=5", srv.addr))
        .header("authorization", "Bearer tok-123")
        .header("if-none-match", "W/\"abc\"")
        .header("last-event-id", "99")
        .header("connection", "keep-alive, x-custom-hop")
        .header("keep-alive", "timeout=5")
        .header("proxy-authorization", "Basic secret")
        .header("te", "trailers")
        .header("trailers", "x-end")
        .header("upgrade", "h2c")
        .header("x-custom-hop", "drop-me")
        .header("forwarded", "for=1.2.3.4")
        .header("x-forwarded-for", "1.2.3.4")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["x-upstream-ok"], "yes");
    for stripped in [
        "keep-alive",
        "proxy-authenticate",
        "trailers",
        "x-resp-hop",
        "connection",
        "clear-site-data",
        "service-worker-allowed",
    ] {
        assert!(!resp.headers().contains_key(stripped), "response leaked `{stripped}`");
    }
    let echo: Value = resp.json().await.unwrap();
    assert_eq!(echo["path_and_query"], "/base/api/v1/nodes/human:alice?limit=5");
    let seen = echo["headers"].as_object().unwrap();
    assert_eq!(seen["authorization"], "Bearer tok-123");
    assert_eq!(seen["if-none-match"], "W/\"abc\"");
    assert_eq!(seen["last-event-id"], "99");
    for stripped in [
        "connection",
        "keep-alive",
        "proxy-authorization",
        "te",
        "trailers",
        "upgrade",
        "x-custom-hop",
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-proto",
    ] {
        assert!(!seen.contains_key(stripped), "upstream received stripped header `{stripped}`");
    }

    // Subsequent unauthenticated request carries zero injected/stored credentials.
    let anon: Value = client
        .get(format!("http://{}/stores/ok/.well-known/impromptu", srv.addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(anon["path_and_query"], "/base/.well-known/impromptu");
    assert!(!anon["headers"].as_object().unwrap().contains_key("authorization"));

    // POST body forwarding and 413 cap.
    let ok_post: Value = client
        .post(format!("http://{}/stores/ok/api/v1/commit", srv.addr))
        .body("{\"op\":\"noop\"}")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok_post["method"], "POST");
    assert_eq!(ok_post["body"], "{\"op\":\"noop\"}");

    let big = client
        .post(format!("http://{}/stores/ok/api/v1/commit", srv.addr))
        .body(vec![b'x'; 65])
        .send()
        .await
        .unwrap();
    assert_eq!(big.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn proxy_streams_sse_incrementally_without_buffering() {
    let release_second = Arc::new(Notify::new());
    let frame2_sent = Arc::new(AtomicBool::new(false));
    let upstream_closed = Arc::new(Notify::new());
    type SeenSseHeaders = (Option<String>, Option<String>);
    let seen_headers: Arc<Mutex<Option<SeenSseHeaders>>> = Arc::new(Mutex::new(None));

    let rel_c = Arc::clone(&release_second);
    let sent_c = Arc::clone(&frame2_sent);
    let closed_c = Arc::clone(&upstream_closed);
    let seen_c = Arc::clone(&seen_headers);

    let upstream = spawn_router(Router::new().route(
        "/api/v1/events",
        get(move |hdrs: HeaderMap| {
            let rel = Arc::clone(&rel_c);
            let sent = Arc::clone(&sent_c);
            let closed = Arc::clone(&closed_c);
            let seen = Arc::clone(&seen_c);
            async move {
                let auth = hdrs.get("authorization").and_then(|v| v.to_str().ok()).map(String::from);
                let leid = hdrs.get("last-event-id").and_then(|v| v.to_str().ok()).map(String::from);
                *seen.lock().unwrap() = Some((auth, leid));
                let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
                tokio::spawn(async move {
                    let _ = tx.send(Ok(Bytes::from_static(b"id: 42\ndata: first\n\n"))).await;
                    tokio::select! {
                        _ = rel.notified() => {
                            sent.store(true, Ordering::SeqCst);
                            let _ = tx.send(Ok(Bytes::from_static(b"id: 43\ndata: second\n\n"))).await;
                        }
                        _ = tx.closed() => {
                            closed.notify_one();
                        }
                    }
                });
                let resp: Response = (
                    [(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")],
                    Body::from_stream(ReceiverStream::new(rx)),
                )
                    .into_response();
                resp
            }
        }),
    ))
    .await;

    let mut cfg = StaticUiConfig::default();
    cfg.proxy_stores.insert("main".into(), Url::parse(&format!("http://{}", upstream.addr)).unwrap());
    let srv = spawn_router(StaticUiHost::builder(cfg).build().unwrap().router()).await;
    let client = http_client();

    let mut resp = client
        .get(format!("http://{}/stores/main/api/v1/events", srv.addr))
        .header("authorization", "Bearer caller-sse-token")
        .header("last-event-id", "41")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream; charset=utf-8");
    assert_eq!(resp.headers()["x-accel-buffering"], "no");

    let mut received = String::new();
    while !received.contains("data: first\n\n") {
        let chunk = tokio::time::timeout(Duration::from_secs(2), resp.chunk())
            .await
            .expect("frame 1 timed out (buffered?)")
            .expect("chunk ok")
            .expect("expected frame 1 before EOF");
        received.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(
        !frame2_sent.load(Ordering::SeqCst),
        "frame 1 must arrive before upstream sends frame 2"
    );

    release_second.notify_one();
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(2), resp.chunk())
        .await
        .expect("frame 2 timed out")
        .expect("chunk ok")
    {
        received.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert_eq!(received, "id: 42\ndata: first\n\nid: 43\ndata: second\n\n");
    assert_eq!(
        *seen_headers.lock().unwrap(),
        Some((Some("Bearer caller-sse-token".into()), Some("41".into())))
    );

    // Dropping the downstream SSE response cancels the upstream stream promptly.
    let mut resp2 = client
        .get(format!("http://{}/stores/main/api/v1/events", srv.addr))
        .send()
        .await
        .unwrap();
    let _ = resp2.chunk().await.unwrap();
    drop(resp2);
    tokio::time::timeout(Duration::from_secs(2), upstream_closed.notified())
        .await
        .expect("upstream SSE stream should close when client disconnects");
}

#[tokio::test]
async fn proxy_coalesces_bounded_fixed_length_responses_and_streams_others() {
    let release_sse = Arc::new(Notify::new());
    let sse_second_sent = Arc::new(AtomicBool::new(false));
    let rel_sse = Arc::clone(&release_sse);
    let sent_sse = Arc::clone(&sse_second_sent);

    let release_chunked = Arc::new(Notify::new());
    let chunked_second_sent = Arc::new(AtomicBool::new(false));
    let rel_ch = Arc::clone(&release_chunked);
    let sent_ch = Arc::clone(&chunked_second_sent);

    let large_len = 1024 * 1024 + 17;
    let upstream = spawn_router(
        Router::new()
            .route(
                "/small",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        Bytes::from_static(br#"{"ok":true,"store_ok":true}"#),
                    )
                }),
            )
            .route(
                "/empty",
                get(|| async { (StatusCode::OK, Bytes::new()) }),
            )
            .route(
                "/gz",
                get(|| async {
                    (
                        [
                            (header::CONTENT_TYPE, "application/json"),
                            (header::CONTENT_ENCODING, "gzip"),
                        ],
                        Bytes::from_static(b"\x1f\x8b\x08\x00\x00\x00\x00\x00"),
                    )
                }),
            )
            .route("/no-content", get(|| async { StatusCode::NO_CONTENT }))
            .route("/not-modified", get(|| async { StatusCode::NOT_MODIFIED }))
            .route(
                "/large",
                get(move || async move {
                    (
                        [(header::CONTENT_TYPE, "application/octet-stream")],
                        Bytes::from(vec![b'x'; large_len]),
                    )
                }),
            )
            .route(
                "/chunked",
                get(move || {
                    let rel = Arc::clone(&rel_ch);
                    let sent = Arc::clone(&sent_ch);
                    async move {
                        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
                        tokio::spawn(async move {
                            let _ = tx.send(Ok(Bytes::from_static(b"part1"))).await;
                            rel.notified().await;
                            sent.store(true, Ordering::SeqCst);
                            let _ = tx.send(Ok(Bytes::from_static(b"part2"))).await;
                        });
                        (
                            [(header::CONTENT_TYPE, "application/json")],
                            Body::from_stream(ReceiverStream::new(rx)),
                        )
                    }
                }),
            )
            .route(
                "/sse-fixed",
                get(move || {
                    let rel = Arc::clone(&rel_sse);
                    let sent = Arc::clone(&sent_sse);
                    async move {
                        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
                        tokio::spawn(async move {
                            let _ = tx.send(Ok(Bytes::from_static(b"data: 1\n\n"))).await;
                            rel.notified().await;
                            sent.store(true, Ordering::SeqCst);
                            let _ = tx.send(Ok(Bytes::from_static(b"data: 2\n\n"))).await;
                        });
                        (
                            [
                                (header::CONTENT_TYPE, "text/event-stream"),
                                (header::CONTENT_LENGTH, "18"),
                            ],
                            Body::from_stream(ReceiverStream::new(rx)),
                        )
                    }
                }),
            )
            .route(
                "/truncated",
                get(|| async {
                    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(2);
                    tokio::spawn(async move {
                        let _ = tx.send(Ok(Bytes::from_static(b"abc"))).await;
                        let _ = tx.send(Err(std::io::Error::other("boom"))).await;
                    });
                    (
                        [
                            (header::CONTENT_TYPE, "application/json"),
                            (header::CONTENT_LENGTH, "10"),
                        ],
                        Body::from_stream(ReceiverStream::new(rx)),
                    )
                }),
            ),
    )
    .await;

    let mut cfg = StaticUiConfig::default();
    cfg.proxy_stores
        .insert("main".into(), Url::parse(&format!("http://{}", upstream.addr)).unwrap());
    let srv = spawn_router(StaticUiHost::builder(cfg).build().unwrap().router()).await;
    let client = http_client();

    // Bounded fixed-length JSON (including repeated keep-alive), empty, and gzip responses emit
    // Content-Length instead of chunked framing so headers + body coalesce in one write.
    for _ in 0..2 {
        let r = client.get(format!("http://{}/stores/main/small", srv.addr)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()), Some("27"));
        assert!(r.headers().get(header::TRANSFER_ENCODING).is_none());
        assert_eq!(r.bytes().await.unwrap().as_ref(), br#"{"ok":true,"store_ok":true}"#);
    }
    let head_r = client.head(format!("http://{}/stores/main/small", srv.addr)).send().await.unwrap();
    assert_eq!(head_r.status(), StatusCode::OK);
    assert_eq!(head_r.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()), Some("27"));
    assert!(head_r.bytes().await.unwrap().is_empty());

    let empty_r = client.get(format!("http://{}/stores/main/empty", srv.addr)).send().await.unwrap();
    assert_eq!(empty_r.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()), Some("0"));
    assert!(empty_r.headers().get(header::TRANSFER_ENCODING).is_none());
    assert!(empty_r.bytes().await.unwrap().is_empty());

    let gz_r = client.get(format!("http://{}/stores/main/gz", srv.addr)).send().await.unwrap();
    assert_eq!(gz_r.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()), Some("gzip"));
    assert_eq!(gz_r.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()), Some("8"));
    assert!(gz_r.headers().get(header::TRANSFER_ENCODING).is_none());
    assert_eq!(gz_r.bytes().await.unwrap().len(), 8);

    for (path, want) in [("/no-content", StatusCode::NO_CONTENT), ("/not-modified", StatusCode::NOT_MODIFIED)] {
        let r = client.get(format!("http://{}/stores/main{path}", srv.addr)).send().await.unwrap();
        assert_eq!(r.status(), want);
        assert!(r.bytes().await.unwrap().is_empty());
    }

    // Responses > 1 MiB continue to stream without buffering.
    let large_r = client.get(format!("http://{}/stores/main/large", srv.addr)).send().await.unwrap();
    assert_eq!(large_r.status(), StatusCode::OK);
    assert!(large_r.headers().get(header::CONTENT_LENGTH).is_none());
    assert_eq!(large_r.bytes().await.unwrap().len(), large_len);

    // Unknown-length chunked responses and SSE (even with Content-Length) stream incrementally.
    let mut ch_r = client.get(format!("http://{}/stores/main/chunked", srv.addr)).send().await.unwrap();
    let c1 = tokio::time::timeout(Duration::from_secs(2), ch_r.chunk()).await.unwrap().unwrap().unwrap();
    assert_eq!(c1.as_ref(), b"part1");
    assert!(!chunked_second_sent.load(Ordering::SeqCst));
    release_chunked.notify_one();
    assert_eq!(ch_r.bytes().await.unwrap().as_ref(), b"part2");

    let mut sse_r = client.get(format!("http://{}/stores/main/sse-fixed", srv.addr)).send().await.unwrap();
    let s1 = tokio::time::timeout(Duration::from_secs(2), sse_r.chunk()).await.unwrap().unwrap().unwrap();
    assert_eq!(s1.as_ref(), b"data: 1\n\n");
    assert!(!sse_second_sent.load(Ordering::SeqCst));
    release_sse.notify_one();
    assert_eq!(sse_r.bytes().await.unwrap().as_ref(), b"data: 2\n\n");

    // Truncated/errored fixed-length upstream body fails closed with 502 Bad Gateway.
    let trunc_r = client.get(format!("http://{}/stores/main/truncated", srv.addr)).send().await.unwrap();
    assert_eq!(trunc_r.status(), StatusCode::BAD_GATEWAY);
}

#[test]
fn config_validation_fails_closed() {
    let ok_url = Url::parse("http://127.0.0.1:8080").unwrap();
    for bad_id in ["", "Bad", "-lead", "a/b", &"a".repeat(33)] {
        let mut cfg = StaticUiConfig::default();
        cfg.proxy_stores.insert(bad_id.into(), ok_url.clone());
        assert!(matches!(
            StaticUiHost::builder(cfg).build(),
            Err(StaticUiHostError::InvalidStore(_))
        ));
    }

    for bad_url in [
        "http://user:pass@127.0.0.1:8080",
        "http://127.0.0.1:8080?token=secret",
        "http://127.0.0.1:8080#frag",
        "file:///etc/passwd",
        "ftp://example.com",
    ] {
        let mut cfg = StaticUiConfig::default();
        cfg.proxy_stores.insert("s1".into(), Url::parse(bad_url).unwrap());
        assert!(
            matches!(StaticUiHost::builder(cfg).build(), Err(StaticUiHostError::InvalidStore(_))),
            "{bad_url}"
        );
    }

    for bad_default_url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "http://",
        "https://user:pass@example.com",
        "not a url",
    ] {
        let cfg = StaticUiConfig {
            default_stores: vec![StoreEndpoint::direct("s1", bad_default_url)],
            ..StaticUiConfig::default()
        };
        assert!(
            matches!(StaticUiHost::builder(cfg).build(), Err(StaticUiHostError::InvalidStore(_))),
            "{bad_default_url}"
        );
    }

    // Duplicate ID across default_stores and proxy_stores, and proxied=true on default store.
    let mut dup = StaticUiConfig {
        default_stores: vec![StoreEndpoint::direct("s1", "https://example.com")],
        ..StaticUiConfig::default()
    };
    dup.proxy_stores.insert("s1".into(), ok_url);
    assert!(matches!(StaticUiHost::builder(dup).build(), Err(StaticUiHostError::InvalidStore(_))));

    let mut bad_def = StoreEndpoint::direct("s1", "https://example.com");
    bad_def.proxied = true;
    assert!(matches!(
        StaticUiHost::builder(StaticUiConfig {
            default_stores: vec![bad_def],
            ..StaticUiConfig::default()
        })
        .build(),
        Err(StaticUiHostError::InvalidStore(_))
    ));

    // Invalid, unknown, or empty-store default_store values fail closed.
    for bad_default in ["", "BadId", "missing"] {
        let cfg = StaticUiConfig {
            default_stores: vec![StoreEndpoint::direct("s1", "https://example.com")],
            default_store: Some(bad_default.into()),
            ..StaticUiConfig::default()
        };
        assert!(
            matches!(StaticUiHost::builder(cfg).build(), Err(StaticUiHostError::InvalidStore(_))),
            "expected InvalidStore for default_store={bad_default:?}"
        );
    }
    let cfg_empty =
        StaticUiConfig { default_store: Some("primary".into()), ..StaticUiConfig::default() };
    assert!(matches!(
        StaticUiHost::builder(cfg_empty).build(),
        Err(StaticUiHostError::InvalidStore(_))
    ));

    for bad_origin in ["*", "capacitor://localhost", "https://example.com/path"] {
        let cfg = StaticUiConfig {
            allowed_store_origins: vec![bad_origin.into()],
            ..StaticUiConfig::default()
        };
        assert!(matches!(
            StaticUiHost::builder(cfg).build(),
            Err(StaticUiHostError::InvalidConfig(_))
        ));
    }

    for bad_hash in ["'unsafe-inline'", "'sha256-AAAA'", "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="] {
        let cfg = StaticUiConfig {
            shell_script_hashes: vec![bad_hash.into()],
            ..StaticUiConfig::default()
        };
        assert!(matches!(
            StaticUiHost::builder(cfg).build(),
            Err(StaticUiHostError::InvalidConfig(_))
        ));
    }

    for cfg in [
        StaticUiConfig { ui_version: String::new(), ..StaticUiConfig::default() },
        StaticUiConfig { asset_manifest_hash: "bad/hash".into(), ..StaticUiConfig::default() },
        StaticUiConfig { max_proxy_body_bytes: 0, ..StaticUiConfig::default() },
        StaticUiConfig { proxy_connect_timeout: Duration::ZERO, ..StaticUiConfig::default() },
    ] {
        assert!(matches!(
            StaticUiHost::builder(cfg).build(),
            Err(StaticUiHostError::InvalidConfig(_))
        ));
    }

    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("not_a_dir");
    std::fs::write(&file, "x").unwrap();
    for bad_dir in [tmp.path().join("missing"), file] {
        let cfg = StaticUiConfig { ui_dir: Some(bad_dir), ..StaticUiConfig::default() };
        assert!(matches!(
            StaticUiHost::builder(cfg).build(),
            Err(StaticUiHostError::InvalidConfig(_))
        ));
    }

    for bad_path in ["../secret.js", "assets/%2e%2e/x.js", ".env", "assets//a.js", "assets/a%62.js"]
    {
        assert!(matches!(
            StaticUiHost::builder(StaticUiConfig::default()).embedded_asset(bad_path, "x").build(),
            Err(StaticUiHostError::InvalidAsset(_))
        ));
    }

    let oversized = vec![b'a'; (MAX_FRAME_HTML_BYTES as usize) + 1];
    assert!(matches!(
        StaticUiHost::builder(StaticUiConfig::default())
            .embedded_asset("imp-frame.html", oversized)
            .build(),
        Err(StaticUiHostError::InvalidAsset(_))
    ));
}

#[tokio::test]
async fn frame_cap_mint_one_time_use_and_scoped_plugin_user_assets_with_base_path() {
    let hash = "0123456789abcdef";
    let user_sha = "fedcba9876543210";
    let cfg = StaticUiConfig {
        base_path: "/imp".into(),
        ui_version: "2.0.0-test".into(),
        asset_manifest_hash: hash.into(),
        ..StaticUiConfig::default()
    };
    let host = StaticUiHost::builder(cfg)
        .embedded_assets([
            (format!("assets/{hash}/widgets/app.js"), "export default 1;\n"),
            (format!("assets/{hash}/ui/components/chunk-app.js"), "export const secret = 1;\n"),
            (format!("assets/{hash}/ui/theme/chunk-theme.js"), "export const t = 1;\n"),
            (format!("assets/{hash}/ui/core/host/chunk-host.js"), "export const h = 1;\n"),
            ("assets/ui/core/host/sse_worker.js".into(), "export const w = 1;\n"),
            (format!("assets/{hash}/ui/core/host/sse_worker.js"), "export const w = 1;\n"),
            (format!("assets/{hash}/ui/gallery/dev.js"), "export const g = 1;\n"),
            (format!("plugin-assets/alpha/{hash}/ui/entry.js"), "import './dep.js'; export const ok = 1;\n"),
            (format!("plugin-assets/alpha/{hash}/ui/dep.js"), "export const dep = 2;\n"),
            (format!("user-assets/{user_sha}/widgets/card.mjs"), "export const card = 3;\n"),
        ])
        .build()
        .unwrap();
    let srv = spawn_router(host.router()).await;
    let client = http_client();
    let origin = format!("http://{}", srv.addr);

    // Same-origin guards on POST /imp/api/frame (including omitted Origin / Sec-Fetch-Site).
    for (hdrs, name) in [
        (vec![], "omitted headers"),
        (vec![("origin", origin.as_str())], "omitted sec-fetch-site"),
        (vec![("sec-fetch-site", "same-origin")], "omitted origin"),
        (vec![("origin", origin.as_str()), ("sec-fetch-site", "cross-site")], "cross-site"),
        (vec![("origin", "https://evil.example"), ("sec-fetch-site", "same-origin")], "mismatched origin"),
    ] {
        let mut req = client.post(format!("{origin}/imp/api/frame")).json(&serde_json::json!({"srcHtml":"<p>x</p>"}));
        for (k, v) in hdrs { req = req.header(k, v); }
        assert_eq!(req.send().await.unwrap().status(), StatusCode::FORBIDDEN, "{name}");
    }
    assert_eq!(
        client.get(format!("{origin}/imp/api/frame/{}", "a".repeat(32)))
            .header("sec-fetch-dest", "iframe").header("sec-fetch-site", "same-origin")
            .send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // Inline HTML cap mint -> single-use GET with Sec-Fetch-Dest=iframe -> replay 404.
    let minted: serde_json::Value = client.post(format!("{origin}/imp/api/frame"))
        .header("origin", &origin).header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({"srcHtml":"<p>hello</p>","title":"W"}))
        .send().await.unwrap().json().await.unwrap();
    let cap_url = minted["url"].as_str().unwrap();
    assert!(cap_url.starts_with("/imp/api/frame/"));
    assert_eq!(
        client.get(format!("{origin}{cap_url}"))
            .header("sec-fetch-dest", "document").header("sec-fetch-site", "same-origin")
            .send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let doc = client.get(format!("{origin}{cap_url}"))
        .header("sec-fetch-dest", "iframe").header("sec-fetch-site", "same-origin")
        .send().await.unwrap();
    assert_eq!(doc.status(), StatusCode::OK);
    assert_eq!(doc.headers()["cache-control"], "no-store");
    let csp = doc.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(csp.contains("sandbox allow-scripts"));
    let html = doc.text().await.unwrap();
    assert!(html.contains("<p>hello</p>") && html.contains(minted["initNonce"].as_str().unwrap()));
    assert_eq!(
        client.get(format!("{origin}{cap_url}"))
            .header("sec-fetch-dest", "iframe").header("sec-fetch-site", "same-origin")
            .send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // Plugin asset srcUrl mints cap-scoped URL + serves GET/HEAD/OPTIONS + rejects bad caps/origins.
    let p_mint = client.post(format!("{origin}/imp/api/frame"))
        .header("origin", &origin).header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({"srcUrl": format!("/imp/plugin-assets/alpha/{hash}/ui/entry.js")}))
        .send().await.unwrap();
    assert_eq!(p_mint.status(), StatusCode::CREATED);
    let p_url = p_mint.json::<serde_json::Value>().await.unwrap()["url"].as_str().unwrap().to_string();
    let p_doc = client.get(format!("{origin}{p_url}"))
        .header("sec-fetch-dest", "iframe").header("sec-fetch-site", "same-origin")
        .send().await.unwrap().text().await.unwrap();
    let marker = format!("/imp/plugin-assets/alpha/{hash}/");
    let start = p_doc.find(&marker).unwrap();
    let scoped_entry = &p_doc[start..p_doc[start..].find('"').unwrap() + start];
    let asset_get = client.get(format!("{origin}{scoped_entry}")).header("origin", "null").send().await.unwrap();
    assert_eq!(asset_get.status(), StatusCode::OK);
    assert_eq!(asset_get.headers()["access-control-allow-origin"], "*");
    assert_eq!(asset_get.headers()["cross-origin-resource-policy"], "cross-origin");
    let etag = asset_get.headers()["etag"].to_str().unwrap().to_string();
    assert!(asset_get.text().await.unwrap().contains("export const ok = 1"));
    assert_eq!(
        client.get(format!("{origin}{scoped_entry}")).header("origin", "null").header("if-none-match", &etag).send().await.unwrap().status(),
        StatusCode::NOT_MODIFIED
    );
    assert_eq!(client.head(format!("{origin}{scoped_entry}")).header("origin", "null").send().await.unwrap().status(), StatusCode::OK);
    let opt = client.request(reqwest::Method::OPTIONS, format!("{origin}{scoped_entry}")).header("origin", "null").send().await.unwrap();
    assert_eq!(opt.status(), StatusCode::NO_CONTENT);
    assert_eq!(opt.headers()["access-control-allow-origin"], "*");
    assert_eq!(
        client.get(format!("{origin}{scoped_entry}")).header("origin", "https://evil.example").send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let forged = scoped_entry.replacen(&scoped_entry[marker.len()..marker.len() + 32], &"0".repeat(32), 1);
    assert_eq!(client.get(format!("{origin}{forged}")).header("origin", "null").send().await.unwrap().status(), StatusCode::NOT_FOUND);

    // User asset srcUrl + missing asset rejection + real ESM chunks & unhashed ui/core/host CORS isolation + bare/OPTIONS /assets.
    let u_mint = client.post(format!("{origin}/imp/api/frame"))
        .header("origin", &origin).header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({"srcUrl": format!("/imp/user-assets/{user_sha}/widgets/card.mjs")}))
        .send().await.unwrap();
    assert_eq!(u_mint.status(), StatusCode::CREATED);
    for bad_src in [
        format!("/imp/plugin-assets/alpha/{hash}/ui/missing.js"),
        format!("/imp/assets/{hash}/ui/components/chunk-app.js"),
        format!("/imp/assets/{hash}/ui/theme/chunk-theme.js"),
        format!("/imp/assets/{hash}/ui/core/host/chunk-host.js"),
        "/imp/assets/ui/core/host/sse_worker.js".into(),
    ] {
        assert_eq!(
            client.post(format!("{origin}/imp/api/frame"))
                .header("origin", &origin).header("sec-fetch-site", "same-origin")
                .json(&serde_json::json!({"srcUrl": bad_src}))
                .send().await.unwrap().status(),
            StatusCode::BAD_REQUEST,
            "{bad_src}"
        );
    }
    for excluded_path in [
        format!("/imp/assets/{hash}/ui/components/chunk-app.js"),
        format!("/imp/assets/{hash}/ui/theme/chunk-theme.js"),
        format!("/imp/assets/{hash}/ui/core/host/chunk-host.js"),
        "/imp/assets/ui/core/host/sse_worker.js".into(),
        format!("/imp/assets/{hash}/ui/core/host/sse_worker.js"),
    ] {
        let g = client.get(format!("{origin}{excluded_path}")).send().await.unwrap();
        assert_eq!(g.status(), StatusCode::OK, "{excluded_path}");
        assert_eq!(g.headers()["cross-origin-resource-policy"], "same-origin", "{excluded_path}");
        assert!(!g.headers().contains_key("access-control-allow-origin"), "{excluded_path}");
        let csp = g.headers()["content-security-policy"].to_str().unwrap();
        if excluded_path.ends_with("/ui/core/host/sse_worker.js") {
            assert!(
                csp.starts_with("default-src 'none'; script-src 'self'; connect-src 'self'")
                    && !csp.contains("sandbox"),
                "{excluded_path}: unexpected worker CSP {csp}"
            );
        } else {
            assert_eq!(csp, "default-src 'none'; sandbox", "{excluded_path}");
        }
        let opt = client.request(reqwest::Method::OPTIONS, format!("{origin}{excluded_path}")).send().await.unwrap();
        assert_eq!(opt.status(), StatusCode::NO_CONTENT, "OPTIONS {excluded_path}");
        assert_eq!(opt.headers()["cross-origin-resource-policy"], "same-origin", "OPTIONS {excluded_path}");
        assert!(!opt.headers().contains_key("access-control-allow-origin"), "OPTIONS {excluded_path}");
    }
    let pub_opt = client.request(reqwest::Method::OPTIONS, format!("{origin}/imp/assets/{hash}/widgets/app.js")).send().await.unwrap();
    assert_eq!(pub_opt.status(), StatusCode::NO_CONTENT);
    assert_eq!(pub_opt.headers()["access-control-allow-origin"], "*");
    assert_eq!(pub_opt.headers()["access-control-allow-methods"], "GET, HEAD, OPTIONS");
    assert_eq!(client.get(format!("{origin}/imp/assets")).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(client.request(reqwest::Method::OPTIONS, format!("{origin}/imp/assets")).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(client.get(format!("{origin}/imp/plugin-assets")).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(client.get(format!("{origin}/imp/assets/{hash}/ui/gallery/dev.js")).send().await.unwrap().status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn pair_guardrails_version_docs_mvp_plugins_logo_and_spa_fallback_with_base_path() {
    let hash = "0123456789abcdef";
    let cfg = StaticUiConfig {
        base_path: "/imp".into(),
        ui_version: "2.1.0-test".into(),
        asset_manifest_hash: hash.into(),
        default_stores: vec![StoreEndpoint::direct("direct1", "https://store.example.com")],
        ..StaticUiConfig::default()
    };
    let host = StaticUiHost::builder(cfg)
        .embedded_assets([
            ("index.html".to_string(), "<!doctype html><html><body>shell</body></html>"),
            (format!("assets/{hash}/app.js"), "console.log('ok');"),
            (format!("plugin-assets/alpha/{hash}/ui/entry.js"), "export default 1;"),
            (format!("plugin-assets/alpha/{hash}/ui/style.css"), "body{}"),
            ("llms.txt".into(), "# Impromptu\n"),
            ("custom-elements.json".into(), r#"{"schemaVersion":"1.0.0"}"#),
        ])
        .build()
        .unwrap();
    let srv = spawn_router(host.router()).await;
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let base = format!("http://{}/imp", srv.addr);

    // Root /.well-known/impromptu remains reachable when nested under base_path.
    let wk = client.get(format!("http://{}/.well-known/impromptu", srv.addr)).send().await.unwrap();
    assert_eq!(wk.status(), StatusCode::OK);
    assert_eq!(wk.json::<serde_json::Value>().await.unwrap()["base_path"], "/imp");

    // /pair (happy path: captures hash before replaceState, skips cross-origin exchange, rejects ?code=).
    let pair = client.get(format!("{base}/pair")).send().await.unwrap();
    assert_eq!(pair.status(), StatusCode::OK);
    assert_eq!(pair.headers()["cache-control"], "no-store");
    let pair_csp = pair.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(pair_csp.contains("https://store.example.com") && pair_csp.contains("nonce-"));
    let pair_body = pair.text().await.unwrap();
    assert!(pair_body.contains(r#"data-base-path="/imp""#) && pair_body.contains("direct1"));
    assert!(pair_body.find("rawHash=location.hash").unwrap() < pair_body.find("history.replaceState").unwrap());
    assert!(!pair_body.contains("/api/auth/pair/exchange") && pair_body.contains("!t.sameOrigin"));
    for needle in [
        r#"id="display-name""#,
        r#"id="profile-details""#,
        r#"id="profile-handle""#,
        r#"id="profile-title""#,
        r#"id="profile-bio""#,
        r#"html[data-scheme="light"]"#,
    ] {
        assert!(pair_body.contains(needle), "/pair missing {needle}");
    }
    let bad_pair = client.get(format!("{base}/pair?code=SECRET-9999")).send().await.unwrap();
    assert_eq!(bad_pair.status(), StatusCode::BAD_REQUEST);
    let bad_pair_body = bad_pair.text().await.unwrap();
    assert!(bad_pair_body.contains(r#"data-query-rejected="1""#) && !bad_pair_body.contains("SECRET-9999"));

    // /guardrails 303 redirect preserves allowed params and strips token/layout=mvp.
    let gr = client.get(format!("{base}/guardrails?window=w1&token=leak&layout=mvp&focus=b")).send().await.unwrap();
    assert_eq!(gr.status(), StatusCode::SEE_OTHER);
    assert_eq!(gr.headers()["location"], "/imp/?view=guardrails&window=w1&focus=b");

    // /api/version & /api/mvp/plugins (ring1a, omits absent bootUrl).
    let ver = client.get(format!("{base}/api/version")).send().await.unwrap();
    assert_eq!(ver.status(), StatusCode::OK);
    assert_eq!(ver.headers()["vary"], "Cookie, Authorization");
    let ver_json: serde_json::Value = ver.json().await.unwrap();
    assert_eq!(ver_json["ui_version"], "2.1.0-test");
    assert_eq!(ver_json["asset_manifest_hash"], hash);

    let mvp: serde_json::Value = client.get(format!("{base}/api/mvp/plugins")).send().await.unwrap().json().await.unwrap();
    assert_eq!(mvp["shell_url"], "/imp/shell.html");
    assert_eq!(mvp["enabled"][0]["name"], "alpha");
    assert_eq!(mvp["enabled"][0]["ring"], "ring1a");
    assert!(mvp["enabled"][0].get("bootUrl").is_none());
    assert_eq!(mvp["enabled"][0]["entryUrl"], format!("/imp/plugin-assets/alpha/{hash}/ui/entry.js"));
    assert_eq!(mvp["ui_assets"][0], format!("/imp/assets/{hash}/app.js"));

    // /llms.txt, /custom-elements.json, /manifest.json (rewritten ETag 304 check), logo assets, SPA fallback vs 404.
    assert_eq!(client.get(format!("{base}/llms.txt")).send().await.unwrap().text().await.unwrap(), "# Impromptu\n");
    assert_eq!(client.get(format!("{base}/custom-elements.json")).send().await.unwrap().status(), StatusCode::OK);
    let mf_resp = client.get(format!("{base}/manifest.json")).send().await.unwrap();
    let mf_etag = mf_resp.headers()["etag"].to_str().unwrap().to_string();
    let mf: serde_json::Value = mf_resp.json().await.unwrap();
    assert_eq!(mf["start_url"], "/imp/");
    assert_eq!(client.get(format!("{base}/manifest.json")).header("if-none-match", &mf_etag).send().await.unwrap().status(), StatusCode::NOT_MODIFIED);
    let fav = client.get(format!("{base}/favicon.svg?v=abcdef-102030-fedcba-r3")).send().await.unwrap();
    assert_eq!(fav.status(), StatusCode::OK);
    assert!(fav.headers().contains_key("content-security-policy"));
    assert!(fav.text().await.unwrap().contains("#102030"));
    assert_eq!(client.get(format!("{base}/apple-touch-icon.png")).send().await.unwrap().status(), StatusCode::OK);

    let spa = client.get(format!("{base}/workspace/tab-1")).send().await.unwrap();
    assert_eq!(spa.status(), StatusCode::OK);
    assert!(spa.text().await.unwrap().contains("shell"));
    for masked_404 in [
        format!("{base}/api/nonexistent"),
        format!("{base}/api/nodes/human%3Aalice"),
        format!("{base}/stores"),
        format!("{base}/stores/nonexistent"),
        format!("{base}/missing.js"),
    ] {
        let r = client.get(&masked_404).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{masked_404}");
        assert_eq!(r.json::<serde_json::Value>().await.unwrap()["error"], "not found", "{masked_404}");
    }
    assert_eq!(raw_http_status(srv.addr, "GET", "/imp/stores/%2e%2e/admin").await, 400);
}

#[tokio::test]
async fn base_path_normalization_proxy_paths_and_rejection() {
    for bad in ["/imp/../x", "/a//b", "/.well-known/x", "/imp?a=1"] {
        let cfg = StaticUiConfig { base_path: bad.into(), ..StaticUiConfig::default() };
        assert!(matches!(StaticUiHost::builder(cfg).build(), Err(StaticUiHostError::InvalidConfig(_))), "{bad}");
    }
    let upstream = spawn_router(Router::new().route("/ping", axum::routing::get(|| async {
        ([(axum::http::header::SET_COOKIE, "sid=abc; Path=/; HttpOnly")], "ok")
    }))).await;
    for raw_bp in ["imp", "/imp/"] {
        let mut cfg = StaticUiConfig { base_path: raw_bp.into(), ..StaticUiConfig::default() };
        cfg.proxy_stores.insert("main".into(), Url::parse(&format!("http://{}", upstream.addr)).unwrap());
        let host = StaticUiHost::builder(cfg).build().unwrap();
        assert_eq!(host.stores()[0].url, "/imp/stores/main");
        let srv = spawn_router(host.router()).await;
        let r = http_client().get(format!("http://{}/imp/stores/main/ping", srv.addr)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers()["set-cookie"].to_str().unwrap().contains("Path=/imp/stores/main/"));
    }
}

async fn spawn_router_with_connect_info(router: Router) -> Spawned {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Spawned { addr, handle }
}

#[tokio::test]
async fn post_frame_enforces_per_client_and_global_rate_limits_with_429_and_retry_after() {
    let bad_cfg = StaticUiConfig {
        frame_rate_limit: FrameRateLimitConfig {
            per_client_capacity: 0,
            ..FrameRateLimitConfig::default()
        },
        ..StaticUiConfig::default()
    };
    assert!(matches!(
        StaticUiHost::builder(bad_cfg).build(),
        Err(StaticUiHostError::InvalidConfig(_))
    ));

    let cfg = StaticUiConfig {
        trusted_proxies: vec![IpCidr::V4 {
            network: std::net::Ipv4Addr::LOCALHOST,
            prefix_len: 32,
        }],
        frame_rate_limit: FrameRateLimitConfig {
            per_client_capacity: 2,
            global_capacity: 3,
            window: Duration::from_secs(60),
            max_tracked_ips: 8,
        },
        ..StaticUiConfig::default()
    };
    let host = StaticUiHost::builder(cfg).build().expect("build host");
    let srv = spawn_router_with_connect_info(host.router()).await;
    let client = http_client();
    let origin = format!("http://{}", srv.addr);
    let mint_url = format!("{origin}/api/frame");

    // Client A succeeds twice (per-client limit = 2), then hits 429 on the 3rd request.
    for _ in 0..2 {
        let r = client
            .post(&mint_url)
            .header("origin", &origin)
            .header("sec-fetch-site", "same-origin")
            .header("x-forwarded-for", "198.51.100.10")
            .json(&serde_json::json!({"srcHtml": "<p>ok</p>"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CREATED);
    }
    let a_limited = client
        .post(&mint_url)
        .header("origin", &origin)
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "198.51.100.10")
        .json(&serde_json::json!({"srcHtml": "<p>ok</p>"}))
        .send()
        .await
        .unwrap();
    assert_eq!(a_limited.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_a: u64 = a_limited.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(retry_a >= 1);
    let a_body: Value = a_limited.json().await.unwrap();
    assert_eq!(a_body["code"], "E_RATE_LIMITED");
    assert!(a_body["retry_after_secs"].as_u64().unwrap() >= 1);

    // Client B uses the 3rd global token, then hits the global limit on its 2nd request.
    let b_ok = client
        .post(&mint_url)
        .header("origin", &origin)
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "198.51.100.20")
        .json(&serde_json::json!({"srcHtml": "<p>ok</p>"}))
        .send()
        .await
        .unwrap();
    assert_eq!(b_ok.status(), StatusCode::CREATED);

    let b_global = client
        .post(&mint_url)
        .header("origin", &origin)
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "198.51.100.20")
        .json(&serde_json::json!({"srcHtml": "<p>ok</p>"}))
        .send()
        .await
        .unwrap();
    assert_eq!(b_global.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_b: u64 = b_global.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(retry_b >= 1);
    let b_body: Value = b_global.json().await.unwrap();
    assert_eq!(b_body["code"], "E_RATE_LIMITED");
}

#[tokio::test]
async fn post_frame_untrusted_x_forwarded_for_cannot_bypass_per_client_rate_limit() {
    let cfg = StaticUiConfig {
        frame_rate_limit: FrameRateLimitConfig {
            per_client_capacity: 2,
            global_capacity: 50,
            window: Duration::from_secs(60),
            max_tracked_ips: 8,
        },
        ..StaticUiConfig::default()
    };
    assert!(cfg.trusted_proxies.is_empty());
    let host = StaticUiHost::builder(cfg).build().expect("build host");
    let srv = spawn_router_with_connect_info(host.router()).await;
    let client = http_client();
    let origin = format!("http://{}", srv.addr);
    let mint_url = format!("{origin}/api/frame");

    // Rotating spoofed X-Forwarded-For headers must NOT create separate buckets when trusted_proxy is off.
    for fake_ip in ["203.0.113.1", "203.0.113.2"] {
        let r = client
            .post(&mint_url)
            .header("origin", &origin)
            .header("sec-fetch-site", "same-origin")
            .header("x-forwarded-for", fake_ip)
            .json(&serde_json::json!({"srcHtml": "<p>ok</p>"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CREATED, "fake_ip={fake_ip}");
    }
    let blocked = client
        .post(&mint_url)
        .header("origin", &origin)
        .header("sec-fetch-site", "same-origin")
        .header("x-forwarded-for", "203.0.113.3")
        .json(&serde_json::json!({"srcHtml": "<p>ok</p>"}))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry: u64 = blocked.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(retry >= 1);
    let body: Value = blocked.json().await.unwrap();
    assert_eq!(body["code"], "E_RATE_LIMITED");
}

#[tokio::test]
async fn pair_emits_hash_only_deep_link_with_zero_query_secrets() {
    let cfg = StaticUiConfig {
        base_path: "/imp".into(),
        default_stores: vec![StoreEndpoint::direct("direct1", "https://store.example.com")],
        ..StaticUiConfig::default()
    };
    let host = StaticUiHost::builder(cfg).build().expect("build host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();

    let pair = client
        .get(format!("http://{}/imp/pair", srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(pair.status(), StatusCode::OK);
    let html = pair.text().await.unwrap();
    assert!(
        html.contains("'impromptu://pair#code='+encodeURIComponent(c)+'&store='+encodeURIComponent(t.originUrl)"),
        "expected hash-only impromptu://pair#code=...&store=... deep-link emitter"
    );
    assert!(
        !html.contains("impromptu://pair?"),
        "deep-link emitter must never place pairing secrets in query string"
    );
    assert!(
        !html.contains("?code="),
        "/pair HTML must never emit ?code= query strings"
    );
    assert!(
        html.contains(r#"data-default-store="""#),
        "expected empty data-default-store when unset"
    );
    assert!(
        html.contains("useRoot=!!s.proxied&&(stores.length===1||(!!defStore&&s.id===defStore))")
            && html.contains("originUrl:useRoot?(location.origin+base):(u.indexOf('/')===0?(location.origin+u):u)"),
        "expected sole/default proxied store to target UI root while keeping secondary/direct stores explicit"
    );
    assert!(
        html.contains(r#"id="code-ready""#)
            && html.contains("Pairing code loaded from link.")
            && !html.contains("ce.value=pc")
            && !html.contains("cr.textContent=pc"),
        "expected non-secret #code-ready cue without echoing pairing code into DOM"
    );
    assert!(
        html.contains("viewport-fit=cover")
            && html.contains(r##"<meta name="theme-color" content="#282c34">"##)
            && html.contains("min-block-size:100dvh")
            && html.contains("env(safe-area-inset-top,0px)")
            && html.contains("env(safe-area-inset-right,0px)")
            && html.contains("env(safe-area-inset-bottom,0px)")
            && html.contains("env(safe-area-inset-left,0px)")
            && html.contains("font-size:16px")
            && html.contains("Open in Impromptu (iOS)")
            && html.contains("install the PWA")
            && html.contains("if(c&&isIos)"),
        "expected PWA-aligned /pair HTML (100dvh, 16px inputs, viewport-fit, iOS-gated app link, Android PWA hint)"
    );
    let shell_meta = build_static_shell_html("0123456789abcdef", "0.0.0", true, "/imp");
    assert!(
        shell_meta.contains(r#"<meta name="apple-mobile-web-app-status-bar-style" content="default">"#)
            && !shell_meta.contains("black-translucent"),
        "expected default Apple status-bar style so theme-color controls light/dark contrast"
    );

    // Configured default_store is emitted HTML-escaped into data-default-store.
    let mut proxy_stores = BTreeMap::new();
    proxy_stores.insert("primary".into(), Url::parse("http://127.0.0.1:19001").unwrap());
    proxy_stores.insert("secondary".into(), Url::parse("http://127.0.0.1:19002").unwrap());
    let multi_cfg = StaticUiConfig {
        base_path: "/imp".into(),
        default_store: Some("primary".into()),
        proxy_stores,
        ..StaticUiConfig::default()
    };
    let multi_host = StaticUiHost::builder(multi_cfg).build().expect("build multi host");
    let multi_srv = spawn_router(multi_host.router()).await;
    let multi_html = client
        .get(format!("http://{}/imp/pair", multi_srv.addr))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(multi_html.contains(r#"data-default-store="primary""#));

    let rejected = client
        .get(format!("http://{}/imp/pair?code=SECRET-1234", srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    let rej_html = rejected.text().await.unwrap();
    assert!(rej_html.contains(r#"data-query-rejected="1""#));
    assert!(!rej_html.contains("SECRET-1234"));
}

#[tokio::test]
async fn static_host_rejects_non_embedded_ring1_and_wildcard_scopes_while_serving_valid_ring2() {
    let hash = "0123456789abcdef";
    let ext_hash = "fedcba9876543210";
    let dir = tempfile::tempdir().unwrap();
    let race_dir = dir.path().join(format!("plugin-assets/race/{ext_hash}/ui/dist"));
    std::fs::create_dir_all(&race_dir).unwrap();
    std::fs::write(race_dir.join("board.js"), "export const ok = 1;").unwrap();
    let rogue_dir = dir.path().join(format!("plugin-assets/rogue/{ext_hash}/ui"));
    std::fs::create_dir_all(&rogue_dir).unwrap();
    std::fs::write(rogue_dir.join("entry.js"), "console.log('pwn');").unwrap();
    // Attempt to shadow compiled-in embedded ring1a asset & inject a new file under its sha16.
    let shadow_dir = dir.path().join(format!("plugin-assets/alpha/{hash}/ui"));
    std::fs::create_dir_all(&shadow_dir).unwrap();
    std::fs::write(shadow_dir.join("entry.js"), "export const shadowed = true;").unwrap();
    std::fs::write(shadow_dir.join("injected.js"), "export const injected = true;").unwrap();

    let cfg = StaticUiConfig {
        ui_dir: Some(dir.path().to_path_buf()),
        ui_version: "2.2.0-test".into(),
        asset_manifest_hash: hash.into(),
        ..StaticUiConfig::default()
    };
    let host = StaticUiHost::builder(cfg)
        .embedded_asset("index.html", "<!doctype html><html><body>shell</body></html>")
        .embedded_asset(format!("plugin-assets/alpha/{hash}/ui/entry.js"), "export const a = 1;")
        .build()
        .unwrap();
    let srv = spawn_router(host.router()).await;
    let client = http_client();
    let origin = format!("http://{}", srv.addr);

    // 1. Unmanifested external disk asset fails closed with 403 while embedded ring1a serves 200.
    assert_eq!(
        client.get(format!("{origin}/plugin-assets/rogue/{ext_hash}/ui/entry.js")).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let alpha_resp = client.get(format!("{origin}/plugin-assets/alpha/{hash}/ui/entry.js")).send().await.unwrap();
    assert_eq!(alpha_resp.status(), StatusCode::OK);
    assert_eq!(alpha_resp.text().await.unwrap(), "export const a = 1;");
    assert_eq!(
        client.get(format!("{origin}/plugin-assets/alpha/{hash}/ui/injected.js")).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // 2. Hand-edited ui_dir/mvp_plugins.json claiming ring1a/ring1b/first-party for non-embedded
    //    package fails closed with 403 on BOTH /api/mvp/plugins and /plugin-assets/...
    for bad_entry in [
        serde_json::json!({
            "name": "rogue", "sha16": ext_hash, "trust": "first-party", "ring": "ring1a",
            "blocks": []
        }),
        serde_json::json!({
            "name": "rogue", "sha16": ext_hash, "trust": "first-party", "ring": "ring1b",
            "blocks": []
        }),
        serde_json::json!({
            "name": "rogue", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring1a",
            "blocks": []
        }),
        serde_json::json!({
            "name": "alpha", "sha16": ext_hash, "trust": "first-party", "ring": "ring1a",
            "blocks": []
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "entryUrl": format!("/plugin-assets/race/{ext_hash}/ui/dist/board.js"),
            "blocks": []
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{
                "kind": "race.board",
                "capabilities": { "reads": ["*"], "writes": ["ac.move:race"] }
            }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{
                "kind": "race.board",
                "capabilities": { "reads": ["race:1"], "writes": ["race:*"] }
            }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{
                "kind": "race.board",
                "capabilities": { "reads": ["race:1"], "writes": ["agent_command:tasks.create"] }
            }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{
                "kind": "race.board",
                "representations": [{ "paradigm": "imp.module@1" }]
            }]
        }),
        serde_json::json!({
            "name": "alpha", "sha16": hash, "trust": "first-party", "ring": "ring1a",
            "entryUrl": format!("/plugin-assets/race/{ext_hash}/ui/dist/board.js")
        }),
        serde_json::json!({
            "name": "alpha", "sha16": hash, "trust": "first-party", "ring": "ring1a",
            "styleUrls": [format!("/plugin-assets/alpha/{hash}/../race/{ext_hash}/x.css")]
        }),
        serde_json::json!({
            "name": "alpha", "sha16": hash, "trust": "first-party", "ring": "ring1a",
            "bootUrl": format!("/plugin-assets/alpha/{hash}/ui/entry.js?x=1")
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{ "kind": "race.board", "capabilities": { "capabilities": ["state.*"] } }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{ "kind": "race.board", "capabilities": { "tainted": true, "writes": ["ac.move:race"] } }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{ "kind": "race.board", "capabilities": { "tainted": true }, "representations": [{ "paradigm": "imp.frame@1" }] }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "tainted": "yes"
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "styleUrls": "bad"
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "layouts": {}
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{ "kind": "race.board", "capabilities": "bad" }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{ "kind": "race.board", "representations": "bad" }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "blocks": [{ "kind": "other.board" }]
        }),
        serde_json::json!({
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
            "pages": [{ "id": "race", "mode": "custom" }]
        }),
    ] {
        let doc = serde_json::json!({
            "enabled": [bad_entry],
            "disabled": [],
            "ui_version": "2.2.0-test",
            "asset_manifest_hash": hash
        });
        std::fs::write(dir.path().join("mvp_plugins.json"), doc.to_string()).unwrap();
        assert_eq!(
            client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "expected 403 for {doc}"
        );
        assert_eq!(
            client.get(format!("{origin}/plugin-assets/race/{ext_hash}/ui/dist/board.js")).send().await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "expected 403 asset block for {doc}"
        );
    }

    // 3. Valid mixed manifest: embedded ring1a alpha + external ring2 race with concrete scopes
    //    serves both /api/mvp/plugins and assets cleanly, plus mints /api/frame for ring2.
    let valid_doc = serde_json::json!({
        "enabled": [
            {
                "name": "alpha", "sha16": hash, "trust": "first-party", "ring": "ring1a",
                "entryUrl": format!("/plugin-assets/alpha/{hash}/ui/entry.js"),
                "blocks": []
            },
            {
                "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
                "blocks": [{
                    "kind": "race.board",
                    "capabilities": {
                        "capabilities": ["widgets"],
                        "reads": ["race:summary"],
                        "writes": ["ac.move:race", "agent_command:race.start"]
                    },
                    "representations": [
                        { "paradigm": "imp.view@1" },
                        { "paradigm": "imp.frame@1" }
                    ]
                }],
                "pages": [{ "id": "race", "mode": "frame" }]
            }
        ],
        "disabled": [],
        "ui_version": "2.2.0-test",
        "asset_manifest_hash": hash
    });
    std::fs::write(dir.path().join("mvp_plugins.json"), valid_doc.to_string()).unwrap();
    let ok_mvp = client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap();
    assert_eq!(ok_mvp.status(), StatusCode::OK);
    let parsed: Value = ok_mvp.json().await.unwrap();
    assert_eq!(parsed["enabled"][0]["ring"], "ring1a");
    assert_eq!(parsed["enabled"][1]["ring"], "ring2");
    assert_eq!(
        client.get(format!("{origin}/plugin-assets/alpha/{hash}/ui/entry.js")).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        client.get(format!("{origin}/plugin-assets/race/{ext_hash}/ui/dist/board.js")).send().await.unwrap().status(),
        StatusCode::OK
    );
    let ok_mint = client
        .post(format!("{origin}/api/frame"))
        .header("origin", &origin)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({"srcUrl": format!("/plugin-assets/race/{ext_hash}/ui/dist/board.js")}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_mint.status(), StatusCode::CREATED);

    // 4. Ring3b tainted external package cannot serve executable .js assets or mint frames.
    let ring3b_doc = serde_json::json!({
        "enabled": [{
            "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring3b",
            "tainted": true,
            "blocks": [{
                "kind": "race.board",
                "capabilities": { "reads": ["race:summary"], "writes": [] },
                "representations": [{ "paradigm": "imp.view@1" }]
            }]
        }],
        "disabled": []
    });
    std::fs::write(dir.path().join("mvp_plugins.json"), ring3b_doc.to_string()).unwrap();
    assert_eq!(
        client.get(format!("{origin}/plugin-assets/race/{ext_hash}/ui/dist/board.js")).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let bad_mint = client
        .post(format!("{origin}/api/frame"))
        .header("origin", &origin)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({"srcUrl": format!("/plugin-assets/race/{ext_hash}/ui/dist/board.js")}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mint.status(), StatusCode::FORBIDDEN);

    // 5. Duplicate (name, sha16) entries cannot overwrite ring3b with ring2.
    let dup_doc = serde_json::json!({
        "enabled": [
            { "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring3b", "tainted": true },
            { "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2", "tainted": false }
        ],
        "disabled": []
    });
    std::fs::write(dir.path().join("mvp_plugins.json"), dup_doc.to_string()).unwrap();
    assert_eq!(client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap().status(), StatusCode::FORBIDDEN);
    assert_eq!(client.get(format!("{origin}/plugin-assets/race/{ext_hash}/ui/dist/board.js")).send().await.unwrap().status(), StatusCode::FORBIDDEN);

    // 6. Embedded plugin declared ring2 in embedded mvp_plugins.json cannot be promoted to ring1a by ui_dir.
    let emb_dir = tempfile::tempdir().unwrap();
    let emb_mvp = serde_json::json!({
        "enabled": [
            { "name": "alpha", "sha16": hash, "trust": "first-party", "ring": "ring1a" },
            { "name": "race", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2" }
        ],
        "disabled": []
    });
    let emb_host = StaticUiHost::builder(StaticUiConfig {
        ui_dir: Some(emb_dir.path().to_path_buf()),
        ui_version: "2.2.0-test".into(),
        asset_manifest_hash: hash.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("mvp_plugins.json", emb_mvp.to_string())
    .embedded_asset(format!("plugin-assets/alpha/{hash}/ui/entry.js"), "export const a = 1;")
    .embedded_asset(format!("plugin-assets/race/{ext_hash}/ui/dist/board.js"), "export const r = 2;")
    .build()
    .unwrap();
    let emb_srv = spawn_router(emb_host.router()).await;
    let emb_origin = format!("http://{}", emb_srv.addr);
    assert_eq!(client.get(format!("{emb_origin}/plugin-assets/race/{ext_hash}/ui/dist/board.js")).send().await.unwrap().status(), StatusCode::OK);
    let emb_inject = emb_dir.path().join(format!("plugin-assets/race/{ext_hash}/ui/dist"));
    std::fs::create_dir_all(&emb_inject).unwrap();
    std::fs::write(emb_inject.join("injected.js"), "export const x = 1;").unwrap();
    assert_eq!(client.get(format!("{emb_origin}/plugin-assets/race/{ext_hash}/ui/dist/injected.js")).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    let promote = serde_json::json!({
        "enabled": [{ "name": "race", "sha16": ext_hash, "trust": "first-party", "ring": "ring1a" }],
        "disabled": []
    });
    std::fs::write(emb_dir.path().join("mvp_plugins.json"), promote.to_string()).unwrap();
    assert_eq!(client.get(format!("{emb_origin}/api/mvp/plugins")).send().await.unwrap().status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn first_party_plugin_pack_omnibox_entry_microphone_gate_and_ring2_ring3_isolation() {
    use impromptu_ui::static_host::UI_CAPABILITY_MICROPHONE;
    use impromptu_ui::EmbeddedPluginAssetPack;

    const S2T_TOML: &[u8] = br#"
name = "speech2text"
version = "0.1.0"
rpc_version = 1
handshake = true

[capabilities]
allow = []
allow_in_subagent = false

[[groups]]
name = "speech2text"
scope = "agent"
kind = "capability"
default_enabled = true

[ui]
entry = "ui/dist/index.js"
styles = ["ui/speech2text.css"]

[ui.omnibox]
enabled = true

[ui.capabilities]
capabilities = ["ui.read", "state.read:config", "microphone"]
reads = ["config"]

[[ui.blocks]]
kind = "speech2text.mic"
title = "Speech to Text"
icon = "mic"
cardinality = "singleton"

[ui.blocks.capabilities]
capabilities = ["ui.read", "state.read:config"]
reads = ["config"]
writes = []

[[ui.blocks.representations]]
paradigm = "imp.module@1"
min_version = 1
max_version = 1
display_modes = ["chrome"]
offline = "online_only"
entry = "ui/dist/index.js"
"#;

    const PLAIN_TOML: &[u8] = br#"
name = "plain"
version = "0.1.0"
rpc_version = 1
handshake = true

[capabilities]
allow = []

[ui]
entry = "ui/dist/index.js"

[ui.capabilities]
capabilities = ["ui.read"]
"#;

    const S2T_PACK: EmbeddedPluginAssetPack = EmbeddedPluginAssetPack {
        plugin: "speech2text",
        assets: &[
            ("plugin.toml", S2T_TOML),
            ("ui/dist/dictation.js", b"export const dictate = () => true;\n"),
            ("ui/dist/index.js", b"export const registerWorkbenchPlugin = () => true;\n"),
            ("ui/dist/service.js", b"export const probeService = () => null;\n"),
            ("ui/speech2text.css", b".imp-s2t-mic { display: inline-flex; }\n"),
        ],
    };
    const PLAIN_PACK: EmbeddedPluginAssetPack = EmbeddedPluginAssetPack {
        plugin: "plain",
        assets: &[
            ("plugin.toml", PLAIN_TOML),
            ("ui/dist/index.js", b"export const plain = 1;\n"),
        ],
    };

    assert_eq!(UI_CAPABILITY_MICROPHONE, "microphone");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let hash = "abcdef0123456789";
    let ext_hash = "1122334455667788";

    // 1. Uninstalled / non-microphone Ring1a pack -> microphone=(), omnibox.enabled == false, ui/dist/index.js entryUrl.
    let nomic_dir = tempfile::tempdir().unwrap();
    let nomic_host = StaticUiHost::builder(StaticUiConfig {
        ui_dir: Some(nomic_dir.path().to_path_buf()),
        ui_version: "2.3.0-test".into(),
        asset_manifest_hash: hash.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", "<!doctype html><title>s</title>")
    .embedded_asset("shell.html", "<!doctype html><title>s</title>")
    .embedded_plugin_packs([PLAIN_PACK])
    .build()
    .unwrap();
    let nomic_srv = spawn_router(nomic_host.router()).await;
    let nomic_origin = format!("http://{}", nomic_srv.addr);
    let nomic_root = client.get(format!("{nomic_origin}/")).send().await.unwrap();
    assert_eq!(
        nomic_root.headers()["permissions-policy"],
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
    );
    let nomic_mvp: Value =
        client.get(format!("{nomic_origin}/api/mvp/plugins")).send().await.unwrap().json().await.unwrap();
    let plain_entry = &nomic_mvp["enabled"][0];
    assert_eq!(plain_entry["name"], "plain");
    assert_eq!(plain_entry["omnibox"], serde_json::json!({ "enabled": false }));
    let plain_sha = plain_entry["sha16"].as_str().unwrap().to_string();
    assert_eq!(plain_entry["entryUrl"], format!("/plugin-assets/plain/{plain_sha}/ui/dist/index.js"));

    // Disk ui_dir/mvp_plugins.json cannot escalate a non-microphone Ring1a pack to microphone=(self).
    std::fs::write(
        nomic_dir.path().join("mvp_plugins.json"),
        serde_json::json!({
            "enabled": [{
                "name": "plain", "sha16": plain_sha, "trust": "first-party", "ring": "ring1a",
                "capabilities": ["microphone"],
                "entryUrl": format!("/plugin-assets/plain/{plain_sha}/ui/dist/index.js"),
                "blocks": []
            }],
            "disabled": []
        })
        .to_string(),
    )
    .unwrap();
    let escalated_root = client.get(format!("{nomic_origin}/")).send().await.unwrap();
    assert_eq!(
        escalated_root.headers()["permissions-policy"],
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
    );

    // 2. Enabled Ring1a speech2text pack -> microphone=(self), omnibox.enabled == true, all 4 assets 200,
    //    plugin.toml 404, and <imp-frame> strictly stays microphone=().
    let s2t_dir = tempfile::tempdir().unwrap();
    let s2t_host = StaticUiHost::builder(StaticUiConfig {
        ui_dir: Some(s2t_dir.path().to_path_buf()),
        ui_version: "2.3.0-test".into(),
        asset_manifest_hash: hash.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", "<!doctype html><title>s</title>")
    .embedded_asset("shell.html", "<!doctype html><title>s</title>")
    .embedded_plugin_packs([PLAIN_PACK, S2T_PACK])
    .build()
    .unwrap();
    let s2t_srv = spawn_router(s2t_host.router()).await;
    let s2t_origin = format!("http://{}", s2t_srv.addr);

    for shell_path in ["/", "/index.html", "/shell.html", "/workspace/thread-1"] {
        let r = client.get(format!("{s2t_origin}{shell_path}")).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{shell_path}");
        assert_eq!(
            r.headers()["permissions-policy"],
            "camera=(), microphone=(self), geolocation=(), payment=(), usb=()",
            "{shell_path}"
        );
    }

    let mvp: Value =
        client.get(format!("{s2t_origin}/api/mvp/plugins")).send().await.unwrap().json().await.unwrap();
    let s2t = mvp["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "speech2text")
        .expect("speech2text in enabled[]");
    let s2t_sha = s2t["sha16"].as_str().unwrap().to_string();
    assert_eq!(s2t["trust"], "first-party");
    assert_eq!(s2t["ring"], "ring1a");
    assert_eq!(s2t["omnibox"], serde_json::json!({ "enabled": true }));
    assert_eq!(s2t["entryUrl"], format!("/plugin-assets/speech2text/{s2t_sha}/ui/dist/index.js"));
    assert_eq!(
        s2t["styleUrls"],
        serde_json::json!([format!("/plugin-assets/speech2text/{s2t_sha}/ui/speech2text.css")])
    );
    assert!(s2t["capabilities"].as_array().unwrap().iter().any(|c| c == "microphone"));
    assert_eq!(s2t["blocks"][0]["kind"], "speech2text.mic");
    assert_eq!(s2t["blocks"][0]["representations"][0]["paradigm"], "imp.module@1");

    for rel in [
        "ui/dist/dictation.js",
        "ui/dist/index.js",
        "ui/dist/service.js",
        "ui/speech2text.css",
    ] {
        let ar = client
            .get(format!("{s2t_origin}/plugin-assets/speech2text/{s2t_sha}/{rel}"))
            .send()
            .await
            .unwrap();
        assert_eq!(ar.status(), StatusCode::OK, "asset {rel}");
        assert_eq!(ar.headers()["cache-control"], "public, max-age=31536000, immutable");
    }
    assert_eq!(
        client
            .get(format!("{s2t_origin}/plugin-assets/speech2text/{s2t_sha}/plugin.toml"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // <imp-frame> template AND minted capability frame both remain strictly at microphone=().
    let frame_tpl = client
        .get(format!("{s2t_origin}/imp-frame.html"))
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap();
    assert_eq!(frame_tpl.status(), StatusCode::OK);
    assert_eq!(
        frame_tpl.headers()["permissions-policy"],
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
    );
    let mint: Value = client
        .post(format!("{s2t_origin}/api/frame"))
        .header("origin", &s2t_origin)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({ "srcHtml": "<p>x</p>" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let frame_url = mint["url"].as_str().unwrap();
    let frame_cap = client
        .get(format!("{s2t_origin}{frame_url}"))
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-dest", "iframe")
        .send()
        .await
        .unwrap();
    assert_eq!(frame_cap.status(), StatusCode::OK);
    assert_eq!(
        frame_cap.headers()["permissions-policy"],
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
    );

    // 3. Disabled speech2text reverts to microphone=(), moves to disabled[], and blocks assets.
    let dis_host = StaticUiHost::builder(StaticUiConfig {
        ui_version: "2.3.0-test".into(),
        asset_manifest_hash: hash.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", "<!doctype html><title>s</title>")
    .embedded_asset("shell.html", "<!doctype html><title>s</title>")
    .embedded_plugin_packs([PLAIN_PACK, S2T_PACK])
    .disabled_plugins(["speech2text"])
    .build()
    .unwrap();
    let dis_srv = spawn_router(dis_host.router()).await;
    let dis_origin = format!("http://{}", dis_srv.addr);
    for shell_path in ["/", "/shell.html"] {
        let r = client.get(format!("{dis_origin}{shell_path}")).send().await.unwrap();
        assert_eq!(
            r.headers()["permissions-policy"],
            "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
        );
    }
    let dis_mvp: Value =
        client.get(format!("{dis_origin}/api/mvp/plugins")).send().await.unwrap().json().await.unwrap();
    assert!(!dis_mvp["enabled"].as_array().unwrap().iter().any(|p| p["name"] == "speech2text"));
    assert_eq!(dis_mvp["disabled"], serde_json::json!(["speech2text"]));
    assert_eq!(
        client
            .get(format!("{dis_origin}/plugin-assets/speech2text/{s2t_sha}/ui/dist/index.js"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Disk mvp_plugins.json grants microphone=(self) strictly when the compiled-in mic Ring1 pack
    // remains in enabled[] with `microphone`; omitting it, stripping `capabilities`, or adding it
    // to disabled[] reverts to microphone=() (and disabled[] blocks asset serving).
    let ext_dir = s2t_dir.path().join(format!("plugin-assets/extpkg/{ext_hash}/ui/dist"));
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(ext_dir.join("card.js"), "export const c = 1;\n").unwrap();
    std::fs::write(
        s2t_dir.path().join("mvp_plugins.json"),
        serde_json::json!({
            "enabled": [
                {
                    "name": "speech2text", "sha16": s2t_sha, "trust": "first-party", "ring": "ring1a",
                    "omnibox": { "enabled": true }, "capabilities": ["ui.read", "microphone"], "blocks": []
                },
                {
                    "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
                    "omnibox": false, "blocks": []
                }
            ],
            "disabled": []
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        client.get(format!("{s2t_origin}/")).send().await.unwrap().headers()["permissions-policy"],
        "camera=(), microphone=(self), geolocation=(), payment=(), usb=()"
    );
    // Omitting `speech2text` (only external ring2 enabled) or stripping `capabilities: []` narrows to microphone=().
    for narrowed in [
        serde_json::json!({
            "enabled": [{
                "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
                "omnibox": false, "blocks": []
            }],
            "disabled": []
        }),
        serde_json::json!({
            "enabled": [{
                "name": "speech2text", "sha16": s2t_sha, "trust": "first-party", "ring": "ring1a",
                "omnibox": { "enabled": true }, "capabilities": ["ui.read"], "blocks": []
            }],
            "disabled": []
        }),
    ] {
        std::fs::write(s2t_dir.path().join("mvp_plugins.json"), narrowed.to_string()).unwrap();
        assert_eq!(
            client.get(format!("{s2t_origin}/")).send().await.unwrap().headers()["permissions-policy"],
            "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
            "narrowed disk manifest must revert to microphone=(): {narrowed}"
        );
    }
    std::fs::write(
        s2t_dir.path().join("mvp_plugins.json"),
        serde_json::json!({
            "enabled": [{
                "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": "ring2",
                "omnibox": { "enabled": false }, "blocks": []
            }],
            "disabled": ["speech2text"]
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        client.get(format!("{s2t_origin}/")).send().await.unwrap().headers()["permissions-policy"],
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()"
    );
    assert_eq!(
        client
            .get(format!("{s2t_origin}/plugin-assets/speech2text/{s2t_sha}/ui/dist/index.js"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // 4. External Ring2 / Ring3a / Ring3b packages cannot claim omnibox, entryUrl, or microphone
    //    (neither over disk ui_dir/mvp_plugins.json nor embedded mvp_plugins.json).
    for ring in ["ring2", "ring3a", "ring3b"] {
        let forbidden_entries = [
            serde_json::json!({
                "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": ring,
                "omnibox": true, "blocks": []
            }),
            serde_json::json!({
                "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": ring,
                "omnibox": { "enabled": true }, "blocks": []
            }),
            serde_json::json!({
                "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": ring,
                "entryUrl": format!("/plugin-assets/extpkg/{ext_hash}/ui/dist/card.js"),
                "blocks": []
            }),
            serde_json::json!({
                "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": ring,
                "capabilities": ["microphone"], "blocks": []
            }),
            serde_json::json!({
                "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": ring,
                "capabilities": { "capabilities": ["microphone"] }, "blocks": []
            }),
            serde_json::json!({
                "name": "extpkg", "sha16": ext_hash, "trust": "sandboxed", "ring": ring,
                "blocks": [{
                    "kind": "extpkg.mic",
                    "capabilities": { "capabilities": ["ui.read", "microphone"] },
                    "representations": [{ "paradigm": "imp.view@1" }]
                }]
            }),
        ];
        for bad in forbidden_entries {
            let doc = serde_json::json!({ "enabled": [bad], "disabled": [] }).to_string();
            std::fs::write(nomic_dir.path().join("mvp_plugins.json"), &doc).unwrap();
            assert_eq!(
                client.get(format!("{nomic_origin}/api/mvp/plugins")).send().await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "disk must reject {doc}"
            );
            assert_eq!(
                client.get(format!("{nomic_origin}/")).send().await.unwrap().headers()["permissions-policy"],
                "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
                "shell must keep microphone=() for {doc}"
            );
            assert!(
                matches!(
                    StaticUiHost::builder(StaticUiConfig::default())
                        .embedded_asset("mvp_plugins.json", doc.clone())
                        .build(),
                    Err(StaticUiHostError::InvalidAsset(_))
                ),
                "embedded build must reject {doc}"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn static_host_ui_assets_root_overlay_swap_rollback_and_symlink_confinement() {
    use impromptu_ui::EmbeddedPluginAssetPack;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    let tmp = tempfile::tempdir().unwrap();
    let overlay_link = tmp.path().join("ui-assets");
    let base_hash = "0123456789abcdef";

    // Mutual exclusion with `ui_dir` and plugin subdir validation.
    assert!(matches!(
        StaticUiHost::builder(StaticUiConfig {
            ui_dir: Some(tmp.path().to_path_buf()),
            ui_assets_root: Some(overlay_link.clone()),
            ..StaticUiConfig::default()
        })
        .build(),
        Err(StaticUiHostError::InvalidConfig(_))
    ));
    assert!(matches!(
        StaticUiHost::builder(StaticUiConfig {
            ui_assets_root: Some(overlay_link.clone()),
            ui_assets_plugin_subdirs: vec![PathBuf::from("../escape")],
            ..StaticUiConfig::default()
        })
        .build(),
        Err(StaticUiHostError::InvalidConfig(_))
    ));

    static WB_ASSETS: &[(&str, &[u8])] = &[
        ("ui/topbar.css", b".tb { color: #111; }\n"),
        ("ui/dist/index.js", b"export const wb = 1;\n"),
    ];
    let build_host = || {
        StaticUiHost::builder(StaticUiConfig {
            ui_assets_root: Some(overlay_link.clone()),
            ui_assets_plugin_subdirs: vec![
                PathBuf::from("packages"),
                PathBuf::from("extra/plugins"),
            ],
            ui_version: "base000000000001".into(),
            asset_manifest_hash: base_hash.into(),
            ..StaticUiConfig::default()
        })
        .embedded_asset(
            "index.html",
            format!(
                "<!doctype html><html><body><script type=\"module\" src=\"/assets/{base_hash}/ui/shell_boot.js\"></script></body></html>"
            ),
        )
        .embedded_asset(format!("assets/{base_hash}/ui/theme.css"), ":root { --v: base; }\n")
        .embedded_asset("assets/ui/theme.css", ":root { --v: base; }\n")
        .embedded_asset(format!("assets/{base_hash}/ui/shell_boot.js"), "export const boot = 1;\n")
        .embedded_asset("assets/ui/shell_boot.js", "export const boot = 1;\n")
        .embedded_plugin_packs([EmbeddedPluginAssetPack { plugin: "workbench", assets: WB_ASSETS }])
        .build()
        .expect("build overlay host")
    };

    let host = build_host();
    let peer_host = build_host();
    let srv = spawn_router(host.router()).await;
    let peer = spawn_router(peer_host.router()).await;
    let origin = format!("http://{}", srv.addr);
    let peer_origin = format!("http://{}", peer.addr);
    let client = http_client();

    let atomic_swap = |target: &std::path::Path| {
        let staging = tmp.path().join("ui-assets.tmp");
        let _ = std::fs::remove_file(&staging);
        symlink(target, &staging).unwrap();
        std::fs::rename(&staging, &overlay_link).unwrap();
    };

    // 1. Absent overlay -> baseline version + embedded assets; distinct boot_ids per instance.
    let rz0: Value =
        client.get(format!("{origin}/readyz")).send().await.unwrap().json().await.unwrap();
    let peer_rz0: Value =
        client.get(format!("{peer_origin}/readyz")).send().await.unwrap().json().await.unwrap();
    let boot0 = rz0["boot_id"].as_str().unwrap().to_string();
    assert_ne!(boot0, peer_rz0["boot_id"].as_str().unwrap());
    assert_eq!(rz0["ui_version"], "base000000000001");
    let t0 = client
        .get(format!("{origin}/assets/{base_hash}/ui/theme.css"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(t0.contains("--v: base"));

    // 2. Dangling top-level symlink still serves baseline embedded assets cleanly.
    atomic_swap(&tmp.path().join("nonexistent-release"));
    let rz_dangling: Value =
        client.get(format!("{origin}/readyz")).send().await.unwrap().json().await.unwrap();
    assert_eq!(rz_dangling["boot_id"], boot0);
    assert_eq!(rz_dangling["ui_version"], "base000000000001");

    // 3. Swap rel1 (`clients/web/dist/theme.css`) -> rotates `ui_version` + `asset_manifest_hash`, keeps `boot_id`,
    //    serves updated theme + embedded `ui/shell_boot.js`, and matches `peer` version identically.
    let rel1 = tmp.path().join("rel-1");
    std::fs::create_dir_all(rel1.join("clients/web/dist")).unwrap();
    std::fs::write(rel1.join("clients/web/dist/theme.css"), ":root { --v: rel1-alpha; }\n").unwrap();
    atomic_swap(&rel1);

    let rz1: Value =
        client.get(format!("{origin}/readyz")).send().await.unwrap().json().await.unwrap();
    let hz1: Value =
        client.get(format!("{origin}/healthz")).send().await.unwrap().json().await.unwrap();
    let peer_rz1: Value =
        client.get(format!("{peer_origin}/readyz")).send().await.unwrap().json().await.unwrap();
    assert_eq!(rz1["boot_id"], boot0);
    assert_eq!(hz1, rz1);
    let v1 = rz1["ui_version"].as_str().unwrap().to_string();
    assert_ne!(v1, "base000000000001");
    assert_eq!(peer_rz1["ui_version"], v1, "ephemeral & live hosts must agree on ui_version");

    let ver1: Value =
        client.get(format!("{origin}/api/version")).send().await.unwrap().json().await.unwrap();
    let cfg1: Value =
        client.get(format!("{origin}/config.json")).send().await.unwrap().json().await.unwrap();
    let h1 = ver1["asset_manifest_hash"].as_str().unwrap().to_string();
    assert_ne!(h1, base_hash);
    assert_eq!(cfg1["ui_version"], v1);
    assert_eq!(cfg1["asset_manifest_hash"], h1);
    assert_eq!(
        client.get(format!("{origin}/assets/{base_hash}/ui/theme.css")).send().await.unwrap().status(),
        StatusCode::NOT_FOUND,
        "stale manifest hash must 404 after overlay swap"
    );
    let t1 = client
        .get(format!("{origin}/assets/{h1}/ui/theme.css"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(t1.contains("rel1-alpha"));
    assert_eq!(
        client.get(format!("{origin}/assets/{h1}/ui/shell_boot.js")).send().await.unwrap().status(),
        StatusCode::OK,
        "unmodified embedded asset must serve under rotated manifest hash"
    );
    let shell1 = client.get(format!("{origin}/")).send().await.unwrap().text().await.unwrap();
    assert!(shell1.contains(&format!("/assets/{h1}/ui/shell_boot.js")), "{shell1}");

    // 4. Swap rel2 (`packages/workbench/ui/topbar.css`) -> flips `ui_version` + serves overlaid pack.
    let rel2 = tmp.path().join("rel-2");
    std::fs::create_dir_all(rel2.join("clients/web/dist")).unwrap();
    std::fs::create_dir_all(rel2.join("packages/workbench/ui")).unwrap();
    std::fs::write(rel2.join("clients/web/dist/theme.css"), ":root { --v: rel1-alpha; }\n").unwrap();
    std::fs::write(rel2.join("packages/workbench/ui/topbar.css"), ".tb { --v: rel2-wb; }\n").unwrap();
    atomic_swap(&rel2);
    let rz2: Value =
        client.get(format!("{origin}/readyz")).send().await.unwrap().json().await.unwrap();
    assert_eq!(rz2["boot_id"], boot0);
    let v2 = rz2["ui_version"].as_str().unwrap().to_string();
    assert_ne!(v2, v1);
    assert_eq!(&v2[..8], &v1[..8], "CSS-only overlay swap must preserve non-CSS 8-hex prefix: {v1} -> {v2}");
    let mvp2: Value =
        client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap().json().await.unwrap();
    let wb_sha2 = mvp2["enabled"][0]["sha16"].as_str().unwrap();
    let wb_css = client
        .get(format!("{origin}/plugin-assets/workbench/{wb_sha2}/ui/topbar.css"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(wb_css.contains("rel2-wb"));
    assert_eq!(
        client
            .get(format!("{origin}/plugin-assets/workbench/{wb_sha2}/ui/dist/index.js"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 5. Swap rel3 (`extra/plugins/ext_chat/ui/panel.css`) -> flips `ui_version` without exposing unembedded plugin.
    let rel3 = tmp.path().join("rel-3");
    std::fs::create_dir_all(rel3.join("extra/plugins/ext_chat/ui")).unwrap();
    std::fs::write(rel3.join("extra/plugins/ext_chat/ui/panel.css"), ".ec { --v: rel3; }\n").unwrap();
    atomic_swap(&rel3);
    let rz3: Value =
        client.get(format!("{origin}/readyz")).send().await.unwrap().json().await.unwrap();
    let v3 = rz3["ui_version"].as_str().unwrap().to_string();
    assert_ne!(v3, v2);
    assert_ne!(v3, v1);

    // 6. Sub-ms atomic rollback to rel1 restores exact `v1`; symlink inside overlay fails closed (404).
    atomic_swap(&rel1);
    let rz_rb: Value =
        client.get(format!("{origin}/readyz")).send().await.unwrap().json().await.unwrap();
    assert_eq!(rz_rb["ui_version"], v1);

    let secret = tmp.path().join("outside.css");
    std::fs::write(&secret, "/* SECRET */").unwrap();
    let rel_bad = tmp.path().join("rel-bad");
    std::fs::create_dir_all(rel_bad.join("clients/web/dist")).unwrap();
    symlink(&secret, rel_bad.join("clients/web/dist/theme.css")).unwrap();
    atomic_swap(&rel_bad);
    let ver_bad: Value =
        client.get(format!("{origin}/api/version")).send().await.unwrap().json().await.unwrap();
    let h_bad = ver_bad["asset_manifest_hash"].as_str().unwrap();
    assert_eq!(
        client.get(format!("{origin}/assets/{h_bad}/ui/theme.css")).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client.get(format!("{origin}/assets/ui/theme.css")).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // Removing the overlay symlink returns cleanly to baseline `ui_version` and embedded assets.
    std::fs::remove_file(&overlay_link).unwrap();
    let rz_clear: Value =
        client.get(format!("{origin}/readyz")).send().await.unwrap().json().await.unwrap();
    assert_eq!(rz_clear["boot_id"], boot0);
    assert_eq!(rz_clear["ui_version"], "base000000000001");
}

#[cfg(unix)]
#[tokio::test]
async fn static_host_overlay_rewrites_shell_meta_preserves_frame_excluded_and_404s_symlink_docs() {
    let tmp = tempfile::tempdir().unwrap();
    let overlay_link = tmp.path().join("ui-assets");
    let atomic_swap = |target: &std::path::Path| {
        let stage = tmp.path().join("ui-assets.next");
        let _ = std::fs::remove_file(&stage);
        std::os::unix::fs::symlink(target, &stage).unwrap();
        std::fs::rename(&stage, &overlay_link).unwrap();
    };

    let base_hash = "1122334455667788";
    let base_ver = "basever000000001";
    let raw_plug_sha = "99aabbccddeeff00";
    let shell_html = format!(
        "<!doctype html><html><head>\
         <meta name=\"imp-asset-manifest\" content=\"{base_hash}\">\
         <meta content=\"{base_ver}\" name=\"imp-ui-build-id\">\
         <link rel=\"stylesheet\" href=\"/assets/{base_hash}/ui/theme.css\">\
         <script type=\"module\" src=\"/assets/{base_hash}/ui/shell_boot.js\"></script>\
         </head><body>ok</body></html>"
    );
    let host = StaticUiHost::builder(StaticUiConfig {
        ui_version: base_ver.into(),
        asset_manifest_hash: base_hash.into(),
        ui_assets_root: Some(overlay_link.clone()),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(shell_html.clone()))
    .embedded_asset("shell.html", Bytes::from(shell_html))
    .embedded_asset(
        format!("assets/{base_hash}/ui/theme.css"),
        Bytes::from_static(b":root { --v: base; }\n"),
    )
    .embedded_asset(
        format!("assets/{base_hash}/ui/shell_boot.js"),
        Bytes::from_static(b"export const BOOT = 'base';\n"),
    )
    .embedded_asset(
        format!("assets/{base_hash}/ui/shell/direct_store_boot.js"),
        Bytes::from_static(b"export const DIRECT = 'base';\n"),
    )
    .embedded_asset(
        format!("assets/{base_hash}/ui/core/host/runtime.js"),
        Bytes::from_static(b"export const HOST = 'base';\n"),
    )
    .embedded_asset(
        format!("plugin-assets/rawplug/{raw_plug_sha}/ui/panel.css"),
        Bytes::from_static(b".raw { color: red; }\n"),
    )
    .build()
    .unwrap();

    let srv = spawn_router(host.router()).await;
    let origin = format!("http://{}", srv.addr);
    let client = reqwest::Client::new();

    // 1. Empty overlay retains every frame-excluded UI asset AND raw embedded plugin asset.
    let rel_empty = tmp.path().join("rel-empty");
    std::fs::create_dir_all(&rel_empty).unwrap();
    atomic_swap(&rel_empty);
    let mp_empty: Value =
        client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap().json().await.unwrap();
    let ui_assets: Vec<&str> = mp_empty["ui_assets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected in [
        format!("/assets/{base_hash}/ui/theme.css"),
        format!("/assets/{base_hash}/ui/shell_boot.js"),
        format!("/assets/{base_hash}/ui/shell/direct_store_boot.js"),
        format!("/assets/{base_hash}/ui/core/host/runtime.js"),
    ] {
        assert!(ui_assets.contains(&expected.as_str()), "missing {expected} in {ui_assets:?}");
    }
    let enabled_names: Vec<&str> = mp_empty["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(enabled_names.contains(&"rawplug"), "raw embedded plugin dropped: {mp_empty}");

    // 2. Partial overlay with ONLY `clients/web/dist/shell_boot.js` (no `dist/asset_manifest.json`) flips
    //    both `ui_version` and `asset_manifest_hash`, rewrites `<meta name="imp-asset-manifest">`
    //    and `<meta name="imp-ui-build-id">` on `/` and `/shell.html`, and serves updated bytes.
    let rel_boot = tmp.path().join("rel-boot");
    std::fs::create_dir_all(rel_boot.join("clients/web/dist")).unwrap();
    std::fs::write(rel_boot.join("clients/web/dist/shell_boot.js"), "export const BOOT = 'overlaid';\n")
        .unwrap();
    atomic_swap(&rel_boot);
    let ver_boot: Value =
        client.get(format!("{origin}/api/version")).send().await.unwrap().json().await.unwrap();
    let h_boot = ver_boot["asset_manifest_hash"].as_str().unwrap();
    let v_boot = ver_boot["ui_version"].as_str().unwrap();
    assert_ne!(h_boot, base_hash);
    assert_ne!(v_boot, base_ver);
    for path in ["/", "/index.html", "/shell.html"] {
        let resp = client.get(format!("{origin}{path}")).send().await.unwrap();
        assert_eq!(
            resp.headers().get("x-imp-ui-build-id").and_then(|v| v.to_str().ok()),
            Some(v_boot),
            "{path} missing or stale x-imp-ui-build-id header"
        );
        let html = resp.text().await.unwrap();
        assert!(
            html.contains(&format!("<meta name=\"imp-asset-manifest\" content=\"{h_boot}\">")),
            "{path} stale imp-asset-manifest: {html}"
        );
        assert!(
            html.contains(&format!("<meta content=\"{v_boot}\" name=\"imp-ui-build-id\">")),
            "{path} stale imp-ui-build-id: {html}"
        );
        assert!(!html.contains(base_hash), "{path} still contains base hash: {html}");
    }
    assert_eq!(
        client
            .get(format!("{origin}/assets/{h_boot}/ui/shell_boot.js"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "export const BOOT = 'overlaid';\n"
    );
    assert_eq!(
        client.get(format!("{origin}/assets/{base_hash}/ui/shell_boot.js")).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // 3. Plugin-only overlay (hash unchanged, ui_version bumped) still updates `imp-ui-build-id`.
    let rel_plug = tmp.path().join("rel-plug");
    std::fs::create_dir_all(rel_plug.join("packages/rawplug/ui")).unwrap();
    std::fs::write(rel_plug.join("packages/rawplug/ui/panel.css"), ".raw { color: blue; }\n")
        .unwrap();
    atomic_swap(&rel_plug);
    let ver_plug: Value =
        client.get(format!("{origin}/api/version")).send().await.unwrap().json().await.unwrap();
    assert_eq!(ver_plug["asset_manifest_hash"].as_str().unwrap(), base_hash);
    let v_plug = ver_plug["ui_version"].as_str().unwrap();
    assert_ne!(v_plug, base_ver);
    let resp_plug = client.get(format!("{origin}/")).send().await.unwrap();
    assert_eq!(
        resp_plug.headers().get("x-imp-ui-build-id").and_then(|v| v.to_str().ok()),
        Some(v_plug),
        "/ missing or stale x-imp-ui-build-id after plugin-only overlay"
    );
    let html_plug = resp_plug.text().await.unwrap();
    assert!(html_plug.contains(&format!("content=\"{v_plug}\" name=\"imp-ui-build-id\"")));
    assert!(html_plug.contains(&format!("name=\"imp-asset-manifest\" content=\"{base_hash}\"")));

    // 4. Symlinked `clients/web/dist/shell_boot.js`, `clients/web/dist/llms.txt`, and `clients/web/manifest.webmanifest`
    //    strictly return 404 (never fall back to embedded bytes or bundled defaults).
    let secret = tmp.path().join("outside.txt");
    std::fs::write(&secret, "secret").unwrap();
    let rel_sym = tmp.path().join("rel-sym");
    std::fs::create_dir_all(rel_sym.join("clients/web/dist")).unwrap();
    std::os::unix::fs::symlink(&secret, rel_sym.join("clients/web/dist/shell_boot.js")).unwrap();
    std::os::unix::fs::symlink(&secret, rel_sym.join("clients/web/dist/llms.txt")).unwrap();
    std::os::unix::fs::symlink(&secret, rel_sym.join("clients/web/manifest.webmanifest")).unwrap();
    atomic_swap(&rel_sym);
    let ver_sym: Value =
        client.get(format!("{origin}/api/version")).send().await.unwrap().json().await.unwrap();
    let h_sym = ver_sym["asset_manifest_hash"].as_str().unwrap();
    for path in [
        format!("/assets/{h_sym}/ui/shell_boot.js"),
        "/llms.txt".to_string(),
        "/manifest.webmanifest".to_string(),
        "/manifest.json".to_string(),
    ] {
        assert_eq!(
            client.get(format!("{origin}{path}")).send().await.unwrap().status(),
            StatusCode::NOT_FOUND,
            "expected strict 404 for symlinked {path}"
        );
    }
}

fn sha256_csp_hash(content: &str) -> String {
    impromptu_ui::asset_pack::csp_sha256_source(content)
}

fn extract_importmap_json(html: &str) -> Option<&str> {
    let start_tag = "<script type=\"importmap\">";
    let start = html.find(start_tag)? + start_tag.len();
    let end = html[start..].find("</script>")? + start;
    Some(&html[start..end])
}

fn sample_sw_js() -> &'static [u8] {
    b"const e=s=>s.startsWith('__IMP'+'_')&&s.endsWith('__')?'':s;\n\
export const SW_BUILD_VERSION = e('__IMP_UI_VERSION__'), SW_ASSET_MANIFEST_HASH = e('__IMP_ASSET_MANIFEST_HASH__');\n\
const cfg = { instanceId: e('__IMP_INSTANCE_ID__'), basePath: e('__IMP_BASE_PATH__'), hotReload: e('__IMP_HOT_RELOAD__') === '1' };\n"
}

fn seed_ui_css_assets(
    mut builder: impromptu_ui::static_host::StaticUiHostBuilder,
    hash: &str,
) -> impromptu_ui::static_host::StaticUiHostBuilder {
    let entries: &[(&str, &[u8])] = &[
        ("ui/theme.css", b":root { --imp-surface-1: #282c34; }\n"),
        ("ui/theme/themes/warm-paper.css", b"[data-theme='warm-paper'] { --imp-bg: #f7f3ed; }\n"),
        ("ui/theme/themes/terminal.css", b"[data-theme='terminal'] { --imp-bg: #0c1110; }\n"),
        ("ui/theme/themes/terminal-one-dark.css", b"[data-theme='terminal-one-dark'] { --imp-bg: #282c34; }\n"),
        ("ui/boot.css", b"body { margin: 0; }\n"),
        ("ui/components/button.css", b".imp-btn { display: inline-flex; }\n"),
        ("ui/components/callout.css", b".imp-callout { padding: 8px; }\n"),
        ("ui/components/canvas_annotator.css", b".imp-annotator-lazy { display: block; }\n"),
        ("ui/theme/index.js", b"export const theme = 'ok';\n"),
        ("ui/shell_boot.js", b"export const boot = true;\n"),
    ];
    for &(rel, bytes) in entries {
        builder = builder
            .embedded_asset(format!("assets/{hash}/{rel}"), Bytes::from_static(bytes))
            .embedded_asset(format!("assets/{rel}"), Bytes::from_static(bytes));
    }
    builder
}

#[tokio::test]
async fn static_shell_enrichment_serves_importmap_csp_bundles_sw_and_full_manifest() {
    let hash = "7952e520bfe03d24".to_string();
    let ver = "7952e520bfe03d24".to_string();
    let extra_hash = "'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='";

    // Minimal legacy 714B-style static shell (mirrors protected `imp/src/ui_bridge.rs`) +
    // exact 96-byte iconless manifest stub + placeholder-bearing `sw.js`.
    let legacy_shell = format!(
        "<!doctype html>\n\
<html lang=\"en\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <title>Impromptu</title>\n\
  <link rel=\"stylesheet\" href=\"/assets/{hash}/ui/theme.css\">\n\
  <link rel=\"stylesheet\" href=\"/assets/{hash}/ui/boot.css\">\n\
  <link rel=\"manifest\" href=\"/manifest.webmanifest\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-static-ui=\"1\"></div>\n\
  <script type=\"module\" src=\"/assets/{hash}/ui/shell_boot.js\"></script>\n\
</body>\n\
</html>\n"
    );
    let legacy_stub_manifest =
        br#"{"name":"Impromptu","short_name":"Impromptu","start_url":"/","display":"standalone","scope":"/"}"#;

    let builder = StaticUiHost::builder(StaticUiConfig {
        base_path: "/imp".into(),
        ui_version: ver.clone(),
        asset_manifest_hash: hash.clone(),
        allowed_store_origins: vec!["https://store.example.com".into()],
        shell_script_hashes: vec![extra_hash.into()],
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(legacy_shell.clone()))
    .embedded_asset("shell.html", Bytes::from(legacy_shell))
    .embedded_asset("sw.js", Bytes::from_static(sample_sw_js()))
    .embedded_asset("manifest.webmanifest", Bytes::from_static(legacy_stub_manifest));
    let host = seed_ui_css_assets(builder, &hash).build().expect("build host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();

    for path in ["/imp/", "/imp/index.html", "/imp/shell.html", "/imp/tasks"] {
        let resp = client.get(format!("http://{}{path}", srv.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let csp = resp.headers()["content-security-policy"].to_str().unwrap().to_string();
        let etag = resp.headers()["etag"].to_str().unwrap().to_string();
        assert!(csp.contains(extra_hash), "must preserve configured shell_script_hashes: {csp}");
        assert!(
            csp.contains("connect-src 'self' https://store.example.com;"),
            "must preserve allowed_store_origins: {csp}"
        );
        assert!(!csp.contains("unsafe-inline") && !csp.contains("unsafe-eval"), "{csp}");

        let body = resp.text().await.unwrap();
        assert!(body.contains("data-imp-static-ui=\"1\""), "{path}: {body}");
        assert!(!body.contains("imp-instance-id"), "{path} must not emit imp-instance-id: {body}");
        assert!(body.contains("<meta name=\"imp-base-path\" content=\"/imp\">"), "{body}");
        assert!(
            body.contains(&format!("<meta name=\"imp-ui-build-id\" content=\"{ver}\">")),
            "{body}"
        );
        assert!(
            body.contains(&format!("<meta name=\"imp-asset-manifest\" content=\"{hash}\">")),
            "{body}"
        );
        assert!(body.contains("/imp/icon-192.png"), "missing PWA icon link: {body}");
        assert!(body.contains("name=\"theme-color\""), "missing theme-color meta: {body}");
        assert!(
            body.contains(&format!(
                "<link rel=\"stylesheet\" href=\"/imp/assets/{hash}/ui/bundle.css\" data-imp-ui-bundle=\"1\">"
            )),
            "missing data-imp-ui-bundle link: {body}"
        );
        assert_eq!(body.matches("<script type=\"importmap\">").count(), 1, "{body}");
        let im_json = extract_importmap_json(&body).expect("importmap script");
        let im_val: Value = serde_json::from_str(im_json).expect("valid importmap JSON");
        assert_eq!(
            im_val["imports"]["@imp/theme"],
            format!("/imp/assets/{hash}/ui/theme/index.js")
        );
        assert_eq!(im_val["imports"]["@imp/core/"], format!("/imp/assets/{hash}/ui/core/"));
        assert_eq!(
            im_val["imports"]["@imp/components/"],
            format!("/imp/assets/{hash}/ui/components/")
        );
        let expected_im_hash = sha256_csp_hash(im_json);
        assert!(
            csp.contains(&expected_im_hash),
            "CSP missing exact importmap hash {expected_im_hash}: {csp}"
        );

        // ETag / 304 must match the enriched bytes (not the raw 714B HTML).
        let r304 = client
            .get(format!("http://{}{path}", srv.addr))
            .header("if-none-match", &etag)
            .send()
            .await
            .unwrap();
        assert_eq!(r304.status(), StatusCode::NOT_MODIFIED, "{path}");
        assert_eq!(r304.headers()["etag"], etag.as_str());
        assert!(
            r304.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .contains(&expected_im_hash)
        );
        assert!(r304.bytes().await.unwrap().is_empty());
    }

    // Both synthesized CSS bundles must serve 200 with immutable Sandboxed CORS/MIME headers + 304.
    for (rel, must_contain, must_omit) in [
        ("ui/bundle.css", ".imp-btn", ".imp-callout"),
        ("ui/components-extra.css", ".imp-callout", ".imp-annotator-lazy"),
    ] {
        let url = format!("http://{}/imp/assets/{hash}/{rel}", srv.addr);
        let r = client.get(&url).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{rel}");
        assert_eq!(r.headers()["content-type"], "text/css; charset=utf-8");
        assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, immutable");
        assert_eq!(r.headers()["content-security-policy"], "default-src 'none'; sandbox");
        assert_eq!(r.headers()["access-control-allow-origin"], "*");
        assert_eq!(r.headers()["cross-origin-resource-policy"], "cross-origin");
        let etag = r.headers()["etag"].to_str().unwrap().to_string();
        let css = r.text().await.unwrap();
        assert!(css.contains(must_contain), "{rel} missing {must_contain}: {css}");
        assert!(!css.contains(must_omit), "{rel} unexpectedly included {must_omit}: {css}");
        assert!(!css.contains(".imp-annotator-lazy"), "{rel} leaked lazy CSS: {css}");
        let r304 = client.get(&url).header("if-none-match", &etag).send().await.unwrap();
        assert_eq!(r304.status(), StatusCode::NOT_MODIFIED, "{rel}");
        let opt = client.request(Method::OPTIONS, &url).send().await.unwrap();
        assert_eq!(opt.status(), StatusCode::NO_CONTENT, "OPTIONS {rel}");
    }
    // Wrong manifest hash must 404.
    let stale_bundle = client
        .get(format!("http://{}/imp/assets/0000000000000000/ui/bundle.css", srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_bundle.status(), StatusCode::NOT_FOUND);

    // `/sw.js` must substitute all `__IMP_*__` placeholders and compute ETag/304 on substituted bytes.
    let sw_url = format!("http://{}/imp/sw.js", srv.addr);
    let sw_resp = client.get(&sw_url).send().await.unwrap();
    assert_eq!(sw_resp.status(), StatusCode::OK);
    assert_eq!(sw_resp.headers()["service-worker-allowed"], "/imp/");
    let sw_etag = sw_resp.headers()["etag"].to_str().unwrap().to_string();
    let sw_body = sw_resp.text().await.unwrap();
    for placeholder in [
        "__IMP_UI_VERSION__",
        "__IMP_ASSET_MANIFEST_HASH__",
        "__IMP_INSTANCE_ID__",
        "__IMP_BASE_PATH__",
        "__IMP_HOT_RELOAD__",
    ] {
        assert!(!sw_body.contains(placeholder), "unsubstituted {placeholder} in /sw.js");
    }
    assert!(sw_body.contains(&format!("'{ver}'")), "missing ui_version in /sw.js");
    assert!(sw_body.contains(&format!("'{hash}'")), "missing asset_manifest_hash in /sw.js");
    assert!(sw_body.contains("'/imp'"), "missing base_path in /sw.js");
    let sw_304 = client.get(&sw_url).header("if-none-match", &sw_etag).send().await.unwrap();
    assert_eq!(sw_304.status(), StatusCode::NOT_MODIFIED);

    // Exact 96-byte iconless stub manifest upgrades to full DEFAULT_MANIFEST_BYTES with base_path rewriting.
    let mf_resp = client
        .get(format!("http://{}/imp/manifest.webmanifest", srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(mf_resp.status(), StatusCode::OK);
    let mf_json: Value = mf_resp.json().await.unwrap();
    assert_eq!(mf_json["start_url"], "/imp/");
    assert_eq!(mf_json["scope"], "/imp/");
    let icons = mf_json["icons"].as_array().expect("upgraded manifest must include icons[]");
    assert!(icons.len() >= 4, "expected full icon set: {mf_json}");
    assert!(icons.iter().all(|i| i["src"].as_str().is_some_and(|s| s.starts_with("/imp/"))));
    assert_eq!(mf_json["share_target"]["action"], "/imp/");
    assert_eq!(mf_json["share_target"]["method"], "GET");
    assert_eq!(mf_json["share_target"]["params"]["title"], "share_title");
    assert_eq!(mf_json["share_target"]["params"]["text"], "share_text");
    assert_eq!(mf_json["share_target"]["params"]["url"], "share_url");
    let shortcuts = mf_json["shortcuts"].as_array().expect("manifest must include shortcuts[]");
    let shortcut_urls: Vec<&str> = shortcuts.iter().filter_map(|s| s["url"].as_str()).collect();
    assert_eq!(
        shortcut_urls,
        vec!["/imp/?action=record", "/imp/?action=capture", "/imp/?action=search"]
    );
    assert!(shortcuts.iter().all(|s| {
        s["icons"]
            .as_array()
            .is_some_and(|arr| arr.iter().all(|i| i["src"].as_str().is_some_and(|u| u.starts_with("/imp/"))))
    }));
}

#[tokio::test]
async fn static_shell_respects_custom_html_unsafe_css_fallback_and_dist_shell_html() {
    let hash = "1122334455667788";
    // 1. Unsafe CSS (`@import` / relative `url(...)`) must cause bundle.css & components-extra.css to 404
    //    and prevent emitting `data-imp-ui-bundle="1"` in enriched shell HTML.
    let legacy_shell = format!(
        "<!doctype html><html><head>\
         <meta name=\"imp-asset-manifest\" content=\"{hash}\">\
         <meta name=\"imp-static-shell\" content=\"1\">\
         <link rel=\"stylesheet\" href=\"/assets/{hash}/ui/theme.css\">\
         <link rel=\"stylesheet\" href=\"/assets/{hash}/ui/boot.css\">\
         </head><body><div id=\"imp-root\" data-imp-static-ui=\"1\"></div>\
         <script type=\"module\" src=\"/assets/{hash}/ui/shell_boot.js\"></script></body></html>"
    );
    let host_unsafe = StaticUiHost::builder(StaticUiConfig {
        ui_version: "ver-unsafe".into(),
        asset_manifest_hash: hash.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(legacy_shell))
    .embedded_asset(
        format!("assets/{hash}/ui/theme.css"),
        Bytes::from_static(b"@import url('./other.css'); :root{}\n"),
    )
    .embedded_asset(
        format!("assets/{hash}/ui/boot.css"),
        Bytes::from_static(b"body{margin:0}\n"),
    )
    .embedded_asset(
        format!("assets/{hash}/ui/components/callout.css"),
        Bytes::from_static(b".c{background:url('./bg.png')}\n"),
    )
    .build()
    .expect("build unsafe css host");
    let srv_unsafe = spawn_router(host_unsafe.router()).await;
    let client = http_client();

    let idx = client.get(format!("http://{}/", srv_unsafe.addr)).send().await.unwrap();
    assert_eq!(idx.status(), StatusCode::OK);
    let idx_html = idx.text().await.unwrap();
    assert!(!idx_html.contains("data-imp-ui-bundle=\"1\""), "must not link broken bundle: {idx_html}");
    assert!(idx_html.contains(&format!("/assets/{hash}/ui/theme.css")), "{idx_html}");
    assert!(extract_importmap_json(&idx_html).is_some(), "{idx_html}");
    assert_eq!(
        client
            .get(format!("http://{}/assets/{hash}/ui/bundle.css", srv_unsafe.addr))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(format!("http://{}/assets/{hash}/ui/components-extra.css", srv_unsafe.addr))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // 2. Non-static-shell HTML with an untrusted inline `<script>` must NEVER be modified or auto-hashed.
    let untrusted_html = "<!doctype html><html><head><title>Custom</title></head><body><script>alert(1)</script></body></html>";
    // 3. Pre-built `clients/web/dist/shell.html`-style document already carrying `<script type="importmap">` must not be double-injected.
    let prebuilt_importmap = format!(
        "{{\"imports\":{{\"@imp/theme\":\"./assets/{hash}/ui/theme/index.js\",\"@imp/core/\":\"./assets/{hash}/ui/core/\",\"@imp/components/\":\"./assets/{hash}/ui/components/\"}}}}"
    );
    let dist_shell_fixture = format!(
        "<!doctype html><html lang=\"en\"><head>\
         <meta charset=\"utf-8\">\
         <meta name=\"imp-asset-manifest\" content=\"{hash}\">\
         <meta name=\"imp-static-shell\" content=\"1\">\
         <script type=\"importmap\">{prebuilt_importmap}</script>\
         <link rel=\"stylesheet\" href=\"./assets/{hash}/ui/bundle.css\" data-imp-ui-bundle=\"1\">\
         </head><body><div id=\"imp-root\" data-imp-shell=\"mvp\"></div></body></html>"
    );
    let host_custom = seed_ui_css_assets(
        StaticUiHost::builder(StaticUiConfig {
            ui_version: "ver-custom".into(),
            asset_manifest_hash: hash.into(),
            ..StaticUiConfig::default()
        })
        .embedded_asset("index.html", untrusted_html)
        .embedded_asset("shell.html", Bytes::from(dist_shell_fixture.clone())),
        hash,
    )
    .build()
    .expect("build custom host");
    let srv_custom = spawn_router(host_custom.router()).await;

    let r_custom = client.get(format!("http://{}/", srv_custom.addr)).send().await.unwrap();
    assert_eq!(r_custom.status(), StatusCode::OK);
    let csp_custom = r_custom.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(!csp_custom.contains(&sha256_csp_hash("alert(1)")), "must not hash untrusted script");
    assert_eq!(r_custom.text().await.unwrap(), untrusted_html);

    let r_dist = client.get(format!("http://{}/shell.html", srv_custom.addr)).send().await.unwrap();
    assert_eq!(r_dist.status(), StatusCode::OK);
    let dist_csp = r_dist.headers()["content-security-policy"].to_str().unwrap().to_string();
    let dist_html = r_dist.text().await.unwrap();
    assert_eq!(
        dist_html.matches("<script type=\"importmap\">").count(),
        1,
        "must not double-inject importmap into prebuilt shell.html"
    );
    assert_eq!(dist_html, dist_shell_fixture);
    assert!(
        dist_csp.contains(&sha256_csp_hash(&prebuilt_importmap)),
        "canonical relative importmap in dist shell.html must match CSP hash: {dist_csp}"
    );

    // 4. `build_static_shell_html` + disk `ui_dir` CSS bundling + placeholder-free custom `sw.js` & custom manifest.
    let ui_dir = tempfile::tempdir().unwrap();
    let dh = "abcdef0123456789";
    std::fs::create_dir_all(ui_dir.path().join("dist")).unwrap();
    std::fs::create_dir_all(ui_dir.path().join("components")).unwrap();
    let theme_bytes = b":root { --imp-disk: 1; }\n";
    let callout_bytes = b".imp-disk-callout { opacity: 1; }\n";
    std::fs::write(ui_dir.path().join("dist/theme.css"), theme_bytes).unwrap();
    std::fs::write(ui_dir.path().join("components/callout.css"), callout_bytes).unwrap();
    let disk_mf = serde_json::json!({
        "schema_version": 1,
        "asset_manifest_hash": dh,
        "ui_version": dh,
        "theme_bootstrap": "",
        "assets": {
            "ui/theme.css": {
                "sha256": "0".repeat(64), "sha16": "0".repeat(16),
                "bytes": theme_bytes.len(), "gzip_bytes": theme_bytes.len(),
                "mime": "text/css; charset=utf-8"
            },
            "ui/components/callout.css": {
                "sha256": "1".repeat(64), "sha16": "1".repeat(16),
                "bytes": callout_bytes.len(), "gzip_bytes": callout_bytes.len(),
                "mime": "text/css; charset=utf-8"
            }
        }
    });
    std::fs::write(ui_dir.path().join("dist/asset_manifest.json"), disk_mf.to_string()).unwrap();
    let custom_sw = "self.addEventListener('fetch', () => {});\n";
    let custom_mf = "{\"name\":\"Impromptu\"}";
    let canon_shell =
        impromptu_ui::static_host::build_static_shell_html(dh, dh, true, "");
    let host_disk = StaticUiHost::builder(StaticUiConfig {
        ui_dir: Some(ui_dir.path().to_path_buf()),
        ui_version: dh.into(),
        asset_manifest_hash: dh.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(canon_shell))
    .embedded_asset("sw.js", custom_sw)
    .embedded_asset("manifest.webmanifest", custom_mf)
    .build()
    .expect("build disk host");
    let srv_disk = spawn_router(host_disk.router()).await;

    let r_disk_idx = client.get(format!("http://{}/", srv_disk.addr)).send().await.unwrap();
    assert_eq!(r_disk_idx.status(), StatusCode::OK);
    let disk_csp = r_disk_idx.headers()["content-security-policy"].to_str().unwrap().to_string();
    let disk_html = r_disk_idx.text().await.unwrap();
    assert!(disk_html.contains("data-imp-ui-bundle=\"1\""), "{disk_html}");
    assert!(disk_html.contains("data-imp-static-ui=\"1\""), "{disk_html}");
    assert!(!disk_html.contains("imp-instance-id"), "{disk_html}");
    let disk_im = extract_importmap_json(&disk_html).expect("disk importmap");
    assert!(disk_csp.contains(&sha256_csp_hash(disk_im)), "{disk_csp}");

    let r_disk_bundle = client
        .get(format!("http://{}/assets/{dh}/ui/bundle.css", srv_disk.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(r_disk_bundle.status(), StatusCode::OK);
    assert!(r_disk_bundle.text().await.unwrap().contains("--imp-disk:1"));

    let r_disk_extra = client
        .get(format!("http://{}/assets/{dh}/ui/components-extra.css", srv_disk.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(r_disk_extra.status(), StatusCode::OK);
    assert!(r_disk_extra.text().await.unwrap().contains(".imp-disk-callout"));

    // Placeholder-free custom sw.js and non-stub custom manifest remain byte-for-byte intact.
    assert_eq!(
        client.get(format!("http://{}/sw.js", srv_disk.addr)).send().await.unwrap().text().await.unwrap(),
        custom_sw
    );
    assert_eq!(
        client
            .get(format!("http://{}/manifest.webmanifest", srv_disk.addr))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        custom_mf
    );

    // Non-canonical importmap inside a static shell must NOT be auto-hashed into CSP.
    let rogue_im = "{\"imports\":{\"@imp/theme\":\"https://evil.example/x.js\"}}";
    let rogue_shell = format!(
        "<!doctype html><html><head><meta name=\"imp-static-shell\" content=\"1\">\
         <script type=\"importmap\">{rogue_im}</script></head><body></body></html>"
    );
    let host_rogue = StaticUiHost::builder(StaticUiConfig {
        ui_version: "v1".into(),
        asset_manifest_hash: dh.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(rogue_shell))
    .build()
    .expect("build rogue host");
    let srv_rogue = spawn_router(host_rogue.router()).await;
    let r_rogue = client.get(format!("http://{}/", srv_rogue.addr)).send().await.unwrap();
    let rogue_csp = r_rogue.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(!rogue_csp.contains(&sha256_csp_hash(rogue_im)), "must never hash rogue importmap: {rogue_csp}");
}

#[cfg(unix)]
#[tokio::test]
async fn static_shell_overlay_updates_importmap_csp_etag_bundles_and_sw() {
    let tmp = tempfile::tempdir().unwrap();
    let overlay_link = tmp.path().join("ui-assets");
    let atomic_swap = |target: &std::path::Path| {
        let stage = tmp.path().join("ui-assets.next");
        let _ = std::fs::remove_file(&stage);
        std::os::unix::fs::symlink(target, &stage).unwrap();
        std::fs::rename(&stage, &overlay_link).unwrap();
    };

    let base_hash = "7952e520bfe03d24".to_string();
    let base_ver = "basever000000001".to_string();
    let shell_html = format!(
        "<!doctype html>\n\
<html lang=\"en\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{base_hash}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <title>Impromptu</title>\n\
  <link rel=\"stylesheet\" href=\"/assets/{base_hash}/ui/theme.css\">\n\
  <link rel=\"stylesheet\" href=\"/assets/{base_hash}/ui/boot.css\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-static-ui=\"1\"></div>\n\
  <script type=\"module\" src=\"/assets/{base_hash}/ui/shell_boot.js\"></script>\n\
</body>\n\
</html>\n"
    );

    let builder = StaticUiHost::builder(StaticUiConfig {
        ui_version: base_ver.clone(),
        asset_manifest_hash: base_hash.clone(),
        ui_assets_root: Some(overlay_link.clone()),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(shell_html.clone()))
    .embedded_asset("shell.html", Bytes::from(shell_html))
    .embedded_asset("sw.js", Bytes::from_static(sample_sw_js()));
    let host = seed_ui_css_assets(builder, &base_hash).build().expect("build overlay host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();
    let origin = format!("http://{}", srv.addr);

    // Baseline request before overlay exists.
    let base_resp = client.get(format!("{origin}/")).send().await.unwrap();
    assert_eq!(base_resp.status(), StatusCode::OK);
    let base_etag = base_resp.headers()["etag"].to_str().unwrap().to_string();
    let base_csp = base_resp.headers()["content-security-policy"].to_str().unwrap().to_string();
    let base_body = base_resp.text().await.unwrap();
    let base_im = extract_importmap_json(&base_body).expect("base importmap");
    assert!(base_csp.contains(&sha256_csp_hash(base_im)));

    // Stage an overlay modifying `clients/web/dist/theme.css` + `clients/web/components/callout.css`.
    let rel1 = tmp.path().join("rel1");
    std::fs::create_dir_all(rel1.join("clients/web/dist")).unwrap();
    std::fs::create_dir_all(rel1.join("clients/web/components")).unwrap();
    std::fs::write(rel1.join("clients/web/dist/theme.css"), ":root { --imp-overlay-marker: 1; }\n").unwrap();
    std::fs::write(rel1.join("clients/web/components/callout.css"), ".imp-callout-overlay { color: cyan; }\n")
        .unwrap();
    atomic_swap(&rel1);

    let ver_json: Value =
        client.get(format!("{origin}/api/version")).send().await.unwrap().json().await.unwrap();
    let eff_hash = ver_json["asset_manifest_hash"].as_str().unwrap().to_string();
    let eff_ver = ver_json["ui_version"].as_str().unwrap().to_string();
    assert_ne!(eff_hash, base_hash);
    assert_ne!(eff_ver, base_ver);

    // Stale baseline ETag must NOT return 304; response must carry rewritten importmap + matching CSP hash.
    let ov_resp = client
        .get(format!("{origin}/"))
        .header("if-none-match", &base_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(ov_resp.status(), StatusCode::OK);
    let ov_etag = ov_resp.headers()["etag"].to_str().unwrap().to_string();
    assert_ne!(ov_etag, base_etag);
    let ov_csp = ov_resp.headers()["content-security-policy"].to_str().unwrap().to_string();
    let ov_body = ov_resp.text().await.unwrap();
    let ov_im = extract_importmap_json(&ov_body).expect("overlay importmap");
    assert!(ov_im.contains(&format!("/assets/{eff_hash}/ui/core/")), "{ov_im}");
    assert!(!ov_im.contains(&base_hash), "stale base hash in overlay importmap: {ov_im}");
    let ov_im_hash = sha256_csp_hash(ov_im);
    assert!(ov_csp.contains(&ov_im_hash), "overlay CSP missing {ov_im_hash}: {ov_csp}");
    assert!(!ov_csp.contains(&sha256_csp_hash(base_im)), "stale CSP hash left in {ov_csp}");

    // Matching overlay ETag returns 304.
    let ov_304 = client
        .get(format!("{origin}/"))
        .header("if-none-match", &ov_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(ov_304.status(), StatusCode::NOT_MODIFIED);

    // Overlay synthesized `ui/bundle.css` and `ui/components-extra.css` reflect overlaid CSS bytes under `eff_hash`.
    let ov_bundle = client
        .get(format!("{origin}/assets/{eff_hash}/ui/bundle.css"))
        .send()
        .await
        .unwrap();
    assert_eq!(ov_bundle.status(), StatusCode::OK);
    let ov_bundle_css = ov_bundle.text().await.unwrap();
    assert!(ov_bundle_css.contains("--imp-overlay-marker:1"), "{ov_bundle_css}");

    let ov_extra = client
        .get(format!("{origin}/assets/{eff_hash}/ui/components-extra.css"))
        .send()
        .await
        .unwrap();
    assert_eq!(ov_extra.status(), StatusCode::OK);
    let ov_extra_css = ov_extra.text().await.unwrap();
    assert!(ov_extra_css.contains(".imp-callout-overlay"), "{ov_extra_css}");

    // Overlay `/sw.js` substitutes active `eff_ver` and `eff_hash`.
    let ov_sw = client.get(format!("{origin}/sw.js")).send().await.unwrap();
    assert_eq!(ov_sw.status(), StatusCode::OK);
    let ov_sw_body = ov_sw.text().await.unwrap();
    assert!(ov_sw_body.contains(&format!("'{eff_ver}'")), "missing eff_ver in overlay sw.js");
    assert!(ov_sw_body.contains(&format!("'{eff_hash}'")), "missing eff_hash in overlay sw.js");
    assert!(!ov_sw_body.contains("__IMP_"), "unsubstituted placeholder in overlay sw.js");
}

fn expected_weak_etag(bytes: &[u8]) -> String {
    let csp = sha256_csp_hash(std::str::from_utf8(bytes).expect("utf8 test asset"));
    let b64 = csp
        .strip_prefix("'sha256-")
        .and_then(|s| s.strip_suffix('\''))
        .expect("csp sha256 source");
    let val = |c: u8| -> u8 {
        match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("unexpected base64 byte {c}"),
        }
    };
    let mut raw = Vec::with_capacity(32);
    for chunk in b64.as_bytes().as_chunks::<4>().0 {
        let a = val(chunk[0]);
        let b = val(chunk[1]);
        raw.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]);
            raw.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]);
                raw.push((c << 6) | d);
            }
        }
    }
    let mut hex_out = String::with_capacity(raw.len() * 2 + 4);
    hex_out.push_str("W/\"");
    for byte in raw {
        use std::fmt::Write as _;
        let _ = write!(hex_out, "{byte:02x}");
    }
    hex_out.push('"');
    hex_out
}

#[tokio::test]
async fn static_host_extra_ui_js_lazily_attaches_components_extra_css_preamble() {
    let hash = "7952e520bfe03d24".to_string();
    let ver = "7952e520bfe03d24".to_string();
    let raw_tabs = b"import { ImpElement } from './element.js';\nexport const IMP_TABS_TAG = 'imp-tabs';\n";
    let raw_decision = b"export const IMP_DECISION_CARD_TAG = 'imp-decision-card';\n";
    let raw_already = b"if(typeof document!=='undefined'&&!document.querySelector('link[data-imp-ui-extra-bundle]')){}\nexport const IMP_MENU_TAG = 'imp-menu';\n";
    let raw_core_non_extra = b"export const reactive = true;\n";
    let raw_shell_boot = b"export const boot = true;\n";
    let shell_html = build_static_shell_html(&hash, &ver, true, "/imp");

    let builder = StaticUiHost::builder(StaticUiConfig {
        base_path: "/imp".into(),
        ui_version: ver.clone(),
        asset_manifest_hash: hash.clone(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(shell_html.clone()))
    .embedded_asset("shell.html", Bytes::from(shell_html))
    .embedded_asset(format!("assets/{hash}/ui/components/tabs.js"), Bytes::from_static(raw_tabs))
    .embedded_asset("assets/ui/components/tabs.js", Bytes::from_static(raw_tabs))
    .embedded_asset(
        format!("assets/{hash}/ui/components/decision_card.js"),
        Bytes::from_static(raw_decision),
    )
    .embedded_asset("assets/ui/components/decision_card.js", Bytes::from_static(raw_decision))
    .embedded_asset(
        format!("assets/{hash}/ui/components/menu.js"),
        Bytes::from_static(raw_already),
    )
    .embedded_asset(
        format!("assets/{hash}/ui/core/reactive.js"),
        Bytes::from_static(raw_core_non_extra),
    )
    .embedded_asset(
        format!("assets/{hash}/ui/shell_boot.js"),
        Bytes::from_static(raw_shell_boot),
    );
    let host = seed_ui_css_assets(builder, &hash).build().expect("build host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();
    let origin = format!("http://{}", srv.addr);

    // 1. Cold `/` and `/shell.html` still omit `components-extra.css`.
    for path in ["/imp/", "/imp/shell.html"] {
        let resp = client.get(format!("{origin}{path}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let html = resp.text().await.unwrap();
        assert!(
            html.contains(&format!(
                "<link rel=\"stylesheet\" href=\"/imp/assets/{hash}/ui/bundle.css\" data-imp-ui-bundle=\"1\">"
            )),
            "{path}: {html}"
        );
        let has_extra_link = html.contains(&format!("href=\"/imp/assets/{hash}/ui/components-extra.css\""))
            || html.contains(&format!("href='/imp/assets/{hash}/ui/components-extra.css'"))
            || html
                .split("<link")
                .skip(1)
                .any(|seg| seg.split('>').next().is_some_and(|tag| tag.contains("components-extra.css")));
        assert!(!has_extra_link, "{path} must not eagerly link extra CSS: {html}");
        if path == "/imp/shell.html" {
            assert!(!html.contains("components-extra.css"), "{path} must omit extra CSS: {html}");
        }
        assert!(!html.contains("data-imp-ui-extra-bundle"), "{path}: {html}");
    }

    // 2. Embedded EXTRA_UI_JS modules (`tabs.js`, `decision_card.js`) prepend the preamble once,
    //    with matching ETag, 304, Content-Length, HEAD, and relative URL resolution under `--base-path`.
    for (rel, raw_bytes) in [
        ("ui/components/tabs.js", raw_tabs.as_slice()),
        ("ui/components/decision_card.js", raw_decision.as_slice()),
    ] {
        let url = format!("{origin}/imp/assets/{hash}/{rel}");
        let r = client.get(&url).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{rel}");
        assert_eq!(r.headers()["content-type"], "text/javascript; charset=utf-8");
        assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, immutable");
        let etag = r.headers()["etag"].to_str().unwrap().to_string();
        let cl: usize = r.headers()["content-length"].to_str().unwrap().parse().unwrap();
        let body_bytes = r.bytes().await.unwrap();
        assert_eq!(body_bytes.len(), cl, "{rel} Content-Length must match exact served bytes");
        let expected_etag = expected_weak_etag(&body_bytes);
        assert_eq!(etag, expected_etag, "{rel} ETag must hash transformed bytes");
        let raw_etag = expected_weak_etag(raw_bytes);
        assert_ne!(etag, raw_etag, "{rel} ETag must not be pre-preamble hash");

        let body = std::str::from_utf8(&body_bytes).unwrap();
        assert_eq!(
            body.matches("data-imp-ui-extra-bundle").count(),
            2,
            "{rel} should contain preamble querySelector + setAttribute exactly once: {body}"
        );
        assert!(body.contains("new URL('components-extra.css',b.href).href"), "{rel}: {body}");
        assert!(body.contains("b.parentNode.insertBefore(l,b.nextSibling)"), "{rel}: {body}");
        assert!(body.ends_with(std::str::from_utf8(raw_bytes).unwrap()), "{rel}: {body}");

        // Stale pre-preamble ETag must NOT return 304; transformed ETag MUST return 304.
        let r_stale = client.get(&url).header("if-none-match", &raw_etag).send().await.unwrap();
        assert_eq!(r_stale.status(), StatusCode::OK, "{rel} stale pre-preamble ETag");
        let r_304 = client.get(&url).header("if-none-match", &etag).send().await.unwrap();
        assert_eq!(r_304.status(), StatusCode::NOT_MODIFIED, "{rel} 304");
        assert_eq!(r_304.headers()["etag"], etag.as_str());
        assert!(r_304.bytes().await.unwrap().is_empty());

        // HEAD returns empty body with matching ETag and Content-Length.
        let r_head = client.head(&url).send().await.unwrap();
        assert_eq!(r_head.status(), StatusCode::OK, "HEAD {rel}");
        assert_eq!(r_head.headers()["etag"], etag.as_str(), "HEAD {rel} ETag");
        assert_eq!(
            r_head.headers().get("content-length").and_then(|v| v.to_str().ok()),
            Some(cl.to_string().as_str()),
            "HEAD {rel} Content-Length"
        );
        assert!(r_head.bytes().await.unwrap().is_empty());

        // Under `--base-path /imp`, `new URL('components-extra.css', b.href)` resolves cleanly.
        let bundle_href = reqwest::Url::parse(&format!("{origin}/imp/assets/{hash}/ui/bundle.css")).unwrap();
        let resolved_extra = bundle_href.join("components-extra.css").unwrap();
        assert_eq!(resolved_extra.path(), format!("/imp/assets/{hash}/ui/components-extra.css"));
        let r_css = client.get(resolved_extra).send().await.unwrap();
        assert_eq!(r_css.status(), StatusCode::OK);
    }

    // 3. Idempotency: module already containing `data-imp-ui-extra-bundle` is NOT double-prepended.
    let menu_url = format!("{origin}/imp/assets/{hash}/ui/components/menu.js");
    let r_menu = client.get(&menu_url).send().await.unwrap();
    assert_eq!(r_menu.status(), StatusCode::OK);
    let menu_etag = r_menu.headers()["etag"].to_str().unwrap().to_string();
    let menu_bytes = r_menu.bytes().await.unwrap();
    assert_eq!(menu_bytes.as_ref(), raw_already.as_slice());
    assert_eq!(menu_etag, expected_weak_etag(raw_already));

    // 4. Non-EXTRA_UI_JS modules (`ui/core/reactive.js`, `ui/shell_boot.js`) stay byte-for-byte untouched.
    for (rel, raw_bytes) in [
        ("ui/core/reactive.js", raw_core_non_extra.as_slice()),
        ("ui/shell_boot.js", raw_shell_boot.as_slice()),
    ] {
        let url = format!("{origin}/imp/assets/{hash}/{rel}");
        let r = client.get(&url).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{rel}");
        let body = r.bytes().await.unwrap();
        assert_eq!(body.as_ref(), raw_bytes, "{rel} must remain untouched");
        assert!(!std::str::from_utf8(&body).unwrap().contains("data-imp-ui-extra-bundle"));
    }

    // 5. Unbundled host (`ui_css_bundled == false`, e.g. unsafe CSS) omits the preamble completely.
    let host_unbundled = StaticUiHost::builder(StaticUiConfig {
        ui_version: "ver-unbundled".into(),
        asset_manifest_hash: hash.clone(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(build_static_shell_html(&hash, "ver-unbundled", true, "")))
    .embedded_asset(
        format!("assets/{hash}/ui/theme.css"),
        Bytes::from_static(b"@import url('./x.css'); :root{}\n"),
    )
    .embedded_asset(format!("assets/{hash}/ui/boot.css"), Bytes::from_static(b"body{}\n"))
    .embedded_asset(format!("assets/{hash}/ui/components/tabs.js"), Bytes::from_static(raw_tabs))
    .build()
    .expect("build unbundled host");
    let srv_unb = spawn_router(host_unbundled.router()).await;
    let r_unb = client
        .get(format!("http://{}/assets/{hash}/ui/components/tabs.js", srv_unb.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(r_unb.status(), StatusCode::OK);
    let unb_etag = r_unb.headers()["etag"].to_str().unwrap().to_string();
    let unb_bytes = r_unb.bytes().await.unwrap();
    assert_eq!(unb_bytes.as_ref(), raw_tabs.as_slice());
    assert_eq!(unb_etag, expected_weak_etag(raw_tabs));
}

#[cfg(unix)]
#[tokio::test]
async fn static_host_overlay_extra_ui_js_preamble_under_base_path_and_unbundled_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let overlay_link = tmp.path().join("ui-assets");
    let atomic_swap = |target: &std::path::Path| {
        let stage = tmp.path().join("ui-assets.next");
        let _ = std::fs::remove_file(&stage);
        std::os::unix::fs::symlink(target, &stage).unwrap();
        std::fs::rename(&stage, &overlay_link).unwrap();
    };

    let base_hash = "7952e520bfe03d24".to_string();
    let base_ver = "basever000000001".to_string();
    let shell_html = build_static_shell_html(&base_hash, &base_ver, true, "/imp");
    let builder = StaticUiHost::builder(StaticUiConfig {
        base_path: "/imp".into(),
        ui_version: base_ver.clone(),
        asset_manifest_hash: base_hash.clone(),
        ui_assets_root: Some(overlay_link.clone()),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(shell_html.clone()))
    .embedded_asset("shell.html", Bytes::from(shell_html))
    .embedded_asset(
        format!("assets/{base_hash}/ui/components/tabs.js"),
        Bytes::from_static(b"export const tabs = 'base';\n"),
    )
    .embedded_asset(
        format!("assets/{base_hash}/ui/core/reactive.js"),
        Bytes::from_static(b"export const core = 'base';\n"),
    );
    let host = seed_ui_css_assets(builder, &base_hash).build().expect("build overlay host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();
    let origin = format!("http://{}", srv.addr);

    // Stage an overlay overriding `clients/web/components/dist/tabs.js` + `clients/web/components/callout.css`.
    let rel1 = tmp.path().join("rel1");
    std::fs::create_dir_all(rel1.join("clients/web/components/dist")).unwrap();
    let overlay_tabs = b"export const tabs = 'overlay-v1';\n";
    std::fs::write(rel1.join("clients/web/components/dist/tabs.js"), overlay_tabs).unwrap();
    std::fs::write(rel1.join("clients/web/components/callout.css"), ".imp-callout-ov { color: lime; }\n")
        .unwrap();
    atomic_swap(&rel1);

    let ver_json: Value = client
        .get(format!("{origin}/imp/api/version"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let eff_hash = ver_json["asset_manifest_hash"].as_str().unwrap().to_string();
    assert_ne!(eff_hash, base_hash);

    // Overlaid `tabs.js` gets the preamble + consistent ETag/304/HEAD/Content-Length.
    let tabs_url = format!("{origin}/imp/assets/{eff_hash}/ui/components/tabs.js");
    let r = client.get(&tabs_url).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let etag = r.headers()["etag"].to_str().unwrap().to_string();
    let cl: usize = r.headers()["content-length"].to_str().unwrap().parse().unwrap();
    let body_bytes = r.bytes().await.unwrap();
    assert_eq!(body_bytes.len(), cl);
    assert_eq!(etag, expected_weak_etag(&body_bytes));
    let body = std::str::from_utf8(&body_bytes).unwrap();
    assert!(body.contains("data-imp-ui-extra-bundle"), "overlay tabs.js missing preamble: {body}");
    assert!(body.ends_with("export const tabs = 'overlay-v1';\n"), "{body}");

    let r_304 = client.get(&tabs_url).header("if-none-match", &etag).send().await.unwrap();
    assert_eq!(r_304.status(), StatusCode::NOT_MODIFIED);
    let r_head = client.head(&tabs_url).send().await.unwrap();
    assert_eq!(r_head.status(), StatusCode::OK);
    assert_eq!(r_head.headers()["etag"], etag.as_str());
    assert_eq!(
        r_head.headers().get("content-length").and_then(|v| v.to_str().ok()),
        Some(cl.to_string().as_str())
    );

    // Non-extra core asset remains untouched under overlay.
    let r_core = client
        .get(format!("{origin}/imp/assets/{eff_hash}/ui/core/reactive.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_core.status(), StatusCode::OK);
    assert_eq!(r_core.bytes().await.unwrap().as_ref(), b"export const core = 'base';\n");

    // Swap to an overlay with unsafe CSS so `ui_css_bundled == false` -> preamble omitted on `tabs.js`.
    let rel2 = tmp.path().join("rel2");
    std::fs::create_dir_all(rel2.join("clients/web/components/dist")).unwrap();
    std::fs::create_dir_all(rel2.join("clients/web/dist")).unwrap();
    std::fs::write(rel2.join("clients/web/components/dist/tabs.js"), b"export const tabs = 'overlay-v2';\n")
        .unwrap();
    std::fs::write(rel2.join("clients/web/dist/theme.css"), "@import url('./bad.css'); :root{}\n").unwrap();
    atomic_swap(&rel2);

    let ver2: Value = client
        .get(format!("{origin}/imp/api/version"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let eff_hash2 = ver2["asset_manifest_hash"].as_str().unwrap().to_string();
    let r2 = client
        .get(format!("{origin}/imp/assets/{eff_hash2}/ui/components/tabs.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.bytes().await.unwrap().as_ref(), b"export const tabs = 'overlay-v2';\n");

    // Swap to an overlay that supplies explicit `clients/web/bundle.css` + `clients/web/components-extra.css`
    // (alongside unsafe theme.css so synthesis is skipped) -> preamble re-enables and links resolve.
    let rel3 = tmp.path().join("rel3");
    std::fs::create_dir_all(rel3.join("clients/web/components/dist")).unwrap();
    std::fs::create_dir_all(rel3.join("clients/web/dist")).unwrap();
    std::fs::write(rel3.join("clients/web/components/dist/tabs.js"), b"export const tabs = 'overlay-v3';\n")
        .unwrap();
    std::fs::write(rel3.join("clients/web/dist/theme.css"), "@import url('./bad.css'); :root{}\n").unwrap();
    std::fs::write(rel3.join("clients/web/bundle.css"), ":root{--imp-explicit-bundle:1}\n").unwrap();
    std::fs::write(rel3.join("clients/web/components-extra.css"), "imp-tabs{display:block}\n").unwrap();
    atomic_swap(&rel3);

    let ver3: Value = client
        .get(format!("{origin}/imp/api/version"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let eff_hash3 = ver3["asset_manifest_hash"].as_str().unwrap().to_string();
    assert_ne!(eff_hash3, eff_hash2);
    let r3 = client
        .get(format!("{origin}/imp/assets/{eff_hash3}/ui/components/tabs.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    let b3 = r3.text().await.unwrap();
    assert_eq!(b3.matches("data-imp-ui-extra-bundle").count(), 2, "{b3}");
    assert!(b3.ends_with("export const tabs = 'overlay-v3';\n"), "{b3}");
    let r3_extra = client
        .get(format!("{origin}/imp/assets/{eff_hash3}/ui/components-extra.css"))
        .send()
        .await
        .unwrap();
    assert_eq!(r3_extra.status(), StatusCode::OK);
    assert_eq!(r3_extra.text().await.unwrap(), "imp-tabs{display:block}\n");

    // Also verify all `EXTRA_UI_JS` entries and all 26 `EXTRA_UI_CSS` entries: every
    // `EXTRA_UI_CSS` has a companion `ui/components/*.js` in `EXTRA_UI_JS`, every
    // `ui/components/*` entry in `EXTRA_UI_JS` receives the preamble exactly once, and pure
    // `ui/core/*` helpers (e.g. `ui/core/commands.js` loaded on direct-store cold `/`) plus
    // `LAZY_UI_JS` / shell boot stay untouched.
    for css in impromptu_ui::asset_pack::EXTRA_UI_CSS {
        let companion = format!("{}.js", css.strip_suffix(".css").unwrap());
        assert!(
            companion.starts_with("ui/components/")
                && impromptu_ui::asset_pack::EXTRA_UI_JS.contains(&companion.as_str()),
            "EXTRA_UI_CSS '{css}' missing companion '{companion}' in EXTRA_UI_JS"
        );
    }
    let emb_hash = "abcdef0123456789";
    let mut full = StaticUiHost::builder(StaticUiConfig {
        ui_version: emb_hash.into(),
        asset_manifest_hash: emb_hash.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset(
        "index.html",
        Bytes::from(build_static_shell_html(emb_hash, emb_hash, true, "")),
    );
    full = seed_ui_css_assets(full, emb_hash);
    for &js in impromptu_ui::asset_pack::EXTRA_UI_JS {
        full = full.embedded_asset(
            format!("assets/{emb_hash}/{js}"),
            Bytes::from(format!("export const k = '{js}';\n")),
        );
    }
    for &lazy in impromptu_ui::asset_pack::LAZY_UI_JS {
        full = full.embedded_asset(
            format!("assets/{emb_hash}/{lazy}"),
            Bytes::from(format!("export const lazy = '{lazy}';\n")),
        );
    }
    let srv_full = spawn_router(full.build().expect("build full host").router()).await;
    for &js in impromptu_ui::asset_pack::EXTRA_UI_JS {
        let r = client
            .get(format!("http://{}/assets/{emb_hash}/{js}", srv_full.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{js}");
        let txt = r.text().await.unwrap();
        if js.starts_with("ui/components/") {
            assert_eq!(txt.matches("data-imp-ui-extra-bundle").count(), 2, "{js}: {txt}");
        } else {
            assert!(
                !txt.contains("data-imp-ui-extra-bundle"),
                "pure core helper {js} must not pull components-extra.css: {txt}"
            );
        }
    }
    for &lazy in impromptu_ui::asset_pack::LAZY_UI_JS {
        let r = client
            .get(format!("http://{}/assets/{emb_hash}/{lazy}", srv_full.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{lazy}");
        let txt = r.text().await.unwrap();
        assert!(!txt.contains("data-imp-ui-extra-bundle"), "{lazy} must remain untouched: {txt}");
    }
}

#[tokio::test]
async fn static_host_feedback_channel_and_user_name_embedded_overlay_and_validation() {
    let client = http_client();

    // 1. Default config: feedback_destination=false, feedback_channel omitted on both
    //    /api/mvp/plugins and /config.json, and user_name omitted (null/None) + viewer omitted.
    let def_host = StaticUiHost::builder(StaticUiConfig::default()).build().expect("default host");
    let def_srv = spawn_router(def_host.router()).await;
    let def_mvp: Value = client
        .get(format!("http://{}/api/mvp/plugins", def_srv.addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(def_mvp["feedback_destination"], false, "{def_mvp}");
    assert_eq!(def_mvp.get("feedback_channel"), None, "{def_mvp}");
    assert!(def_mvp["user_name"].is_null(), "{def_mvp}");
    assert_eq!(def_mvp.get("user_name"), None, "{def_mvp}");
    assert_eq!(def_mvp.get("viewer"), None, "{def_mvp}");
    let def_cfg: Value = client
        .get(format!("http://{}/config.json", def_srv.addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(def_cfg.get("feedback_channel"), None, "{def_cfg}");

    // 2. Configured feedback_channel + safe SingleUser user_name on embedded host AND
    //    IMP_UI_ASSETS_ROOT overlay (both valid present overlay and rejected root).
    let tmp = tempfile::tempdir().unwrap();
    let overlay_root = tmp.path().join("overlay");
    std::fs::create_dir_all(overlay_root.join("packages")).unwrap();
    let rejected_root = tmp.path().join("overlay_not_a_dir");
    std::fs::write(&rejected_root, b"not a directory").unwrap();

    for (label, ui_assets_root) in [
        ("embedded", None),
        ("overlay", Some(overlay_root.clone())),
        ("rejected_overlay", Some(rejected_root)),
    ] {
        let host = StaticUiHost::builder(StaticUiConfig {
            ui_assets_root,
            feedback_channel: Some("  ops::feedback  ".into()),
            user_name: Some("human:Alice.Smith@example.test".into()),
            ..StaticUiConfig::default()
        })
        .build()
        .expect(label);
        let srv = spawn_router(host.router()).await;
        let mvp: Value = client
            .get(format!("http://{}/api/mvp/plugins", srv.addr))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mvp["feedback_destination"], true, "{label}: {mvp}");
        assert_eq!(mvp["feedback_channel"], "ops::feedback", "{label}: {mvp}");
        assert_eq!(mvp["user_name"], "alice.smith", "{label}: {mvp}");
        assert_eq!(mvp.get("viewer"), None, "{label}: {mvp}");
        let cfg: Value = client
            .get(format!("http://{}/config.json", srv.addr))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cfg["feedback_channel"], "ops::feedback", "{label}: {cfg}");
        let hello: Value = client
            .get(format!("http://{}/api/hello", srv.addr))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hello.get("feedback_channel"), None, "{label}: {hello}");
    }

    // 3. `imp::flywheel` and plain channels pass; empty, control chars, uppercase, and paths reject.
    for good in ["main", "imp::flywheel", "ops::feedback", "team_1-2"] {
        StaticUiHost::builder(StaticUiConfig {
            feedback_channel: Some(good.into()),
            ..StaticUiConfig::default()
        })
        .build()
        .unwrap_or_else(|e| panic!("expected valid feedback_channel '{good}': {e}"));
    }
    for bad in ["", "   ", "imp::flywheel\n", "a\0b", "IMP::Flywheel", "../etc", "a::b::c", "#main"] {
        assert!(
            matches!(
                StaticUiHost::builder(StaticUiConfig {
                    feedback_channel: Some(bad.into()),
                    ..StaticUiConfig::default()
                })
                .build(),
                Err(StaticUiHostError::InvalidConfig(_))
            ),
            "expected invalid feedback_channel {bad:?} to fail closed"
        );
    }
    for bad_user in ["", "   ", "owner", "human", "agent:lead", "/etc/passwd", "alice\nbob"] {
        assert!(
            matches!(
                StaticUiHost::builder(StaticUiConfig {
                    user_name: Some(bad_user.into()),
                    ..StaticUiConfig::default()
                })
                .build(),
                Err(StaticUiHostError::InvalidConfig(_))
            ),
            "expected unsafe user_name {bad_user:?} to fail closed"
        );
    }
}

#[tokio::test]
async fn static_shell_renders_zero_cls_skeleton_with_exact_style_csp_hash() {
    use impromptu_ui::asset_pack::{SHELL_SKELETON_CSS, SHELL_SKELETON_HTML};

    let hash = "7952e520bfe03d24".to_string();
    let ver = "7952e520bfe03d24".to_string();
    let expected_style_hash = sha256_csp_hash(SHELL_SKELETON_CSS);
    let expected_style_tag = format!("<style>{SHELL_SKELETON_CSS}</style>");

    // 1. Canonical `build_static_shell_html` embeds `<style>{SHELL_SKELETON_CSS}</style>` and
    //    `<div id="imp-root" data-imp-static-ui="1">{SHELL_SKELETON_HTML}</div>` directly, and
    //    `StaticUiHost` pins its exact SHA-256 hash in `style-src` across `/` and `/shell.html`
    //    (plus 304 revalidation and `--base-path`).
    let canon_shell = build_static_shell_html(&hash, &ver, true, "/imp");
    assert!(canon_shell.contains(&expected_style_tag), "canonical shell missing skeleton style: {canon_shell}");
    assert!(
        canon_shell.contains(&format!(
            "<div id=\"imp-root\" data-imp-static-ui=\"1\">{SHELL_SKELETON_HTML}</div>"
        )),
        "canonical shell missing #imp-root skeleton HTML: {canon_shell}"
    );
    assert!(!canon_shell.contains("style=\""), "skeleton must not use inline style attributes");

    // 2. Legacy minimal shell (without importmap or skeleton) is enriched with the skeleton and
    //    exact `style-src` hash, while preserving `shell_script_hashes` and `allowed_store_origins`.
    let legacy_shell = format!(
        "<!doctype html>\n\
<html lang=\"en\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <title>Impromptu</title>\n\
  <link rel=\"stylesheet\" href=\"/assets/{hash}/ui/theme.css\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-static-ui=\"1\"></div>\n\
  <script type=\"module\" src=\"/assets/{hash}/ui/shell_boot.js\"></script>\n\
</body>\n\
</html>\n"
    );
    let client = http_client();

    for (label, html_in) in [("canonical", canon_shell.clone()), ("legacy_enriched", legacy_shell)] {
        let host = seed_ui_css_assets(
            StaticUiHost::builder(StaticUiConfig {
                base_path: "/imp".into(),
                ui_version: ver.clone(),
                asset_manifest_hash: hash.clone(),
                ..StaticUiConfig::default()
            })
            .embedded_asset("index.html", Bytes::from(html_in.clone()))
            .embedded_asset("shell.html", Bytes::from(html_in)),
            &hash,
        )
        .build()
        .expect(label);
        let srv = spawn_router(host.router()).await;

        for path in ["/imp/", "/imp/shell.html"] {
            let resp = client.get(format!("http://{}{path}", srv.addr)).send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{label} {path}");
            let csp = resp.headers()["content-security-policy"].to_str().unwrap().to_string();
            let etag = resp.headers()["etag"].to_str().unwrap().to_string();
            assert!(
                csp.contains(&format!("style-src 'self' {expected_style_hash};")),
                "{label} {path} CSP missing exact skeleton style-src hash {expected_style_hash}: {csp}"
            );
            assert!(!csp.contains("unsafe-inline"), "{label} {path}: {csp}");
            let body = resp.text().await.unwrap();
            assert_eq!(body.matches(&expected_style_tag).count(), 1, "{label} {path}: {body}");
            assert_eq!(body.matches("data-imp-boot-skeleton=\"1\"").count(), 1, "{label} {path}: {body}");
            assert!(body.contains(SHELL_SKELETON_HTML), "{label} {path}: {body}");

            let r304 = client
                .get(format!("http://{}{path}", srv.addr))
                .header("if-none-match", &etag)
                .send()
                .await
                .unwrap();
            assert_eq!(r304.status(), StatusCode::NOT_MODIFIED, "{label} {path} 304");
            let csp304 = r304.headers()["content-security-policy"].to_str().unwrap();
            assert!(
                csp304.contains(&format!("style-src 'self' {expected_style_hash};")),
                "{label} {path} 304 CSP missing style hash: {csp304}"
            );
        }
    }

    // 3. Untrusted/non-canonical `<style>` inside a static shell or custom HTML must NEVER be
    //    auto-hashed into `style-src`.
    let rogue_style = "body{background:red}";
    let rogue_shell = format!(
        "<!doctype html><html><head><meta name=\"imp-static-shell\" content=\"1\">\
         <script type=\"importmap\">{{\"imports\":{{\"@imp/theme\":\"/assets/{hash}/ui/theme/index.js\",\"@imp/core/\":\"/assets/{hash}/ui/core/\",\"@imp/components/\":\"/assets/{hash}/ui/components/\"}}}}</script>\
         <style>{rogue_style}</style></head><body><div id=\"imp-root\" data-imp-shell=\"mvp\"></div></body></html>"
    );
    let custom_html = "<!doctype html><html><head><style>body{color:blue}</style></head><body>hi</body></html>";
    let host_untrusted = StaticUiHost::builder(StaticUiConfig {
        ui_version: ver.clone(),
        asset_manifest_hash: hash.clone(),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(rogue_shell))
    .embedded_asset("shell.html", custom_html)
    .build()
    .expect("build untrusted host");
    let srv_u = spawn_router(host_untrusted.router()).await;

    for (path, bad_css) in [("/", rogue_style), ("/shell.html", "body{color:blue}")] {
        let resp = client.get(format!("http://{}{path}", srv_u.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let csp = resp.headers()["content-security-policy"].to_str().unwrap().to_string();
        assert!(
            !csp.contains(&sha256_csp_hash(bad_css)),
            "{path} must never hash non-canonical style: {csp}"
        );
        assert!(
            !csp.contains(&expected_style_hash),
            "{path} without skeleton style must not advertise skeleton style hash: {csp}"
        );
        assert!(csp.contains("style-src 'self';"), "{path}: {csp}");
    }

    // 4. Prebuilt `shell.html` carrying `<style>{SHELL_SKELETON_CSS}</style>` + relative
    //    importmap (mirroring `clients/web/dist/shell.html`) keeps its exact bytes and gets both script and
    //    style SHA-256 CSP hashes without double-injection.
    let prebuilt_importmap = format!(
        "{{\"imports\":{{\"@imp/theme\":\"./assets/{hash}/ui/theme/index.js\",\"@imp/core/\":\"./assets/{hash}/ui/core/\",\"@imp/components/\":\"./assets/{hash}/ui/components/\"}}}}"
    );
    let prebuilt_shell = format!(
        "<!doctype html>\n\
<html lang=\"en\" dir=\"ltr\" data-theme=\"terminal-one-dark\" data-scheme=\"dark\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <script type=\"importmap\">{prebuilt_importmap}</script>\n\
  {expected_style_tag}\n\
  <link rel=\"stylesheet\" href=\"./assets/{hash}/ui/bundle.css\" data-imp-ui-bundle=\"1\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-shell=\"mvp\">{SHELL_SKELETON_HTML}</div>\n\
</body>\n\
</html>\n"
    );
    let host_prebuilt = seed_ui_css_assets(
        StaticUiHost::builder(StaticUiConfig {
            ui_version: ver.clone(),
            asset_manifest_hash: hash.clone(),
            ..StaticUiConfig::default()
        })
        .embedded_asset("shell.html", Bytes::from(prebuilt_shell.clone())),
        &hash,
    )
    .build()
    .expect("build prebuilt host");
    let srv_p = spawn_router(host_prebuilt.router()).await;
    let r_p = client.get(format!("http://{}/shell.html", srv_p.addr)).send().await.unwrap();
    assert_eq!(r_p.status(), StatusCode::OK);
    let p_csp = r_p.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(p_csp.contains(&sha256_csp_hash(&prebuilt_importmap)), "{p_csp}");
    assert!(p_csp.contains(&format!("style-src 'self' {expected_style_hash};")), "{p_csp}");
    assert_eq!(r_p.text().await.unwrap(), prebuilt_shell);
}

fn extract_inline_mvp_plugins(html: &str) -> Option<&str> {
    let tag = "<script type=\"application/json\" id=\"imp-mvp-plugins\">";
    let start = html.find(tag)? + tag.len();
    let end = html[start..].find("</script>")? + start;
    Some(&html[start..end])
}

#[tokio::test]
async fn static_shell_inlines_mvp_plugins_on_index_only_and_fails_closed() {
    let hash = "7952e520bfe03d24".to_string();
    let ver = "7952e520bfe03d24".to_string();
    let ui_dir = tempfile::tempdir().unwrap();
    let canon_shell =
        impromptu_ui::static_host::build_static_shell_html(&hash, &ver, true, "/imp");
    let client = http_client();

    // 1. Canonical `/`, `/index.html`, and SPA fallback inline `#imp-mvp-plugins` matching
    //    `GET /api/mvp/plugins` 1:1 (placed after `#imp-root` and before the module entry),
    //    without widening `script-src`, while `/shell.html` stays free of `#imp-mvp-plugins`
    //    and `user_name` / `feedback_channel`.
    let builder = StaticUiHost::builder(StaticUiConfig {
        base_path: "/imp".into(),
        ui_version: ver.clone(),
        asset_manifest_hash: hash.clone(),
        ui_dir: Some(ui_dir.path().to_path_buf()),
        feedback_channel: Some("ops::feedback".into()),
        user_name: Some("alice.smith".into()),
        ..StaticUiConfig::default()
    })
    .embedded_asset("index.html", Bytes::from(canon_shell.clone()))
    .embedded_asset("shell.html", Bytes::from(canon_shell.clone()))
    .embedded_asset(
        format!("plugin-assets/workbench/{hash}/ui/dist/boot.js"),
        Bytes::from_static(b"export const boot = true;\n"),
    );
    let host = seed_ui_css_assets(builder, &hash).build().expect("build host");
    let srv = spawn_router(host.router()).await;
    let origin = format!("http://{}", srv.addr);

    let api_mvp: Value = client
        .get(format!("{origin}/imp/api/mvp/plugins"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let shell_resp = client.get(format!("{origin}/imp/shell.html")).send().await.unwrap();
    assert_eq!(shell_resp.status(), StatusCode::OK);
    let shell_csp = shell_resp.headers()["content-security-policy"].to_str().unwrap().to_string();
    let shell_body = shell_resp.text().await.unwrap();
    assert!(!shell_body.contains("imp-mvp-plugins"), "/shell.html must omit #imp-mvp-plugins");
    assert!(!shell_body.contains("alice.smith"), "/shell.html must omit user_name");
    assert!(!shell_body.contains("ops::feedback"), "/shell.html must omit feedback_channel");

    let mut base_etag = String::new();
    for path in ["/imp/", "/imp/index.html", "/imp/tasks"] {
        let resp = client.get(format!("{origin}{path}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let csp = resp.headers()["content-security-policy"].to_str().unwrap().to_string();
        assert_eq!(csp, shell_csp, "{path} must not widen CSP for application/json data block");
        let etag = resp.headers()["etag"].to_str().unwrap().to_string();
        let body = resp.text().await.unwrap();
        assert_eq!(
            body.matches("id=\"imp-mvp-plugins\"").count(),
            1,
            "{path} must contain exactly one #imp-mvp-plugins"
        );
        let root_pos = body.find("id=\"imp-root\"").expect("imp-root");
        let inline_pos = body.find("id=\"imp-mvp-plugins\"").expect("imp-mvp-plugins");
        let entry_pos = body.find("<script type=\"module\"").expect("module entry");
        assert!(
            root_pos < inline_pos && inline_pos < entry_pos,
            "{path} expected #imp-root < #imp-mvp-plugins < module entry"
        );
        let inline_raw = extract_inline_mvp_plugins(&body).expect("extract inline JSON");
        let inline_val: Value = serde_json::from_str(inline_raw).expect("valid inline JSON");
        assert_eq!(inline_val, api_mvp, "{path} inline manifest must match /api/mvp/plugins");
        assert_eq!(etag, expected_weak_etag(body.as_bytes()), "{path} ETag must hash final body");

        let r304 = client
            .get(format!("{origin}{path}"))
            .header("if-none-match", &etag)
            .send()
            .await
            .unwrap();
        assert_eq!(r304.status(), StatusCode::NOT_MODIFIED, "{path}");
        assert!(r304.bytes().await.unwrap().is_empty());

        let head = client.head(format!("{origin}{path}")).send().await.unwrap();
        assert_eq!(head.status(), StatusCode::OK, "HEAD {path}");
        assert_eq!(
            head.headers()["content-length"].to_str().unwrap(),
            body.len().to_string(),
            "HEAD {path} content-length"
        );
        if path == "/imp/" {
            base_etag = etag;
        }
    }

    // 2. Valid disk `mvp_plugins.json` overrides embedded, escapes `<`, U+2028, and U+2029
    //    against `</script>` / `<!--` breakout, and rotates the `GET /` ETag.
    let ext_hash = "0123456789abcdef";
    let tricky = "</script><script>alert(1)</script><!--x\u{2028}\u{2029}";
    let disk_doc = serde_json::json!({
        "enabled": [{
            "name": "extpkg",
            "sha16": ext_hash,
            "trust": "sandboxed",
            "ring": "ring2",
            "omnibox": { "enabled": false },
            "blocks": [],
            "pages": [{ "id": "ext", "mode": "frame", "title": tricky }]
        }],
        "disabled": [],
        "ui_version": ver,
        "asset_manifest_hash": hash
    });
    std::fs::write(ui_dir.path().join("mvp_plugins.json"), disk_doc.to_string()).unwrap();
    let disk_resp = client
        .get(format!("{origin}/imp/"))
        .header("if-none-match", &base_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(disk_resp.status(), StatusCode::OK);
    let disk_etag = disk_resp.headers()["etag"].to_str().unwrap().to_string();
    assert_ne!(disk_etag, base_etag, "disk manifest change must rotate GET / ETag");
    let disk_body = disk_resp.text().await.unwrap();
    assert!(!disk_body.contains("alert(1)</script>"), "raw </script> must be escaped");
    let disk_inline = extract_inline_mvp_plugins(&disk_body).expect("disk inline JSON");
    assert!(!disk_inline.contains('<'), "inline JSON must escape '<': {disk_inline}");
    assert!(!disk_inline.contains('\u{2028}') && !disk_inline.contains('\u{2029}'));
    let disk_parsed: Value = serde_json::from_str(disk_inline).expect("parse escaped inline JSON");
    assert_eq!(disk_parsed, disk_doc);

    // 3. Invalid disk `mvp_plugins.json` (403 on `/api/mvp/plugins`) fails closed by omitting
    //    `#imp-mvp-plugins` instead of falling back to embedded or returning 403 on `GET /`,
    //    so `shell_boot.js` fetches `/api/mvp/plugins` and renders its 403 failCard.
    let bad_doc = serde_json::json!({
        "enabled": [{
            "name": "rogue",
            "sha16": ext_hash,
            "trust": "first-party",
            "ring": "ring1a"
        }],
        "disabled": []
    });
    std::fs::write(ui_dir.path().join("mvp_plugins.json"), bad_doc.to_string()).unwrap();
    assert_eq!(
        client.get(format!("{origin}/imp/api/mvp/plugins")).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let bad_resp = client
        .get(format!("{origin}/imp/"))
        .header("if-none-match", &disk_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::OK);
    let bad_etag = bad_resp.headers()["etag"].to_str().unwrap().to_string();
    assert_ne!(bad_etag, disk_etag);
    assert_ne!(bad_etag, base_etag);
    let bad_body = bad_resp.text().await.unwrap();
    assert!(
        !bad_body.contains("imp-mvp-plugins"),
        "invalid disk manifest must omit #imp-mvp-plugins: {bad_body}"
    );
    assert!(!bad_body.contains("rogue") && !bad_body.contains("workbench"));

    // 4. Existing `#imp-mvp-plugins` is not double-injected, and non-static custom HTML stays untouched.
    let pre_inlined = canon_shell.replacen(
        "<script type=\"module\"",
        "<script type=\"application/json\" id=\"imp-mvp-plugins\">{\"enabled\":[]}</script>\n<script type=\"module\"",
        1,
    );
    let custom_html = "<!doctype html><html><head><title>Plain</title></head><body><p>ok</p></body></html>";
    let pre_host = seed_ui_css_assets(
        StaticUiHost::builder(StaticUiConfig {
            base_path: "/imp".into(),
            ui_version: ver.clone(),
            asset_manifest_hash: hash.clone(),
            ..StaticUiConfig::default()
        })
        .embedded_asset("index.html", Bytes::from(pre_inlined.clone())),
        &hash,
    )
    .build()
    .expect("build pre-inlined host");
    let pre_srv = spawn_router(pre_host.router()).await;
    let pre_body = client.get(format!("http://{}/imp/", pre_srv.addr)).send().await.unwrap().text().await.unwrap();
    assert_eq!(pre_body.matches("id=\"imp-mvp-plugins\"").count(), 1);
    assert_eq!(extract_inline_mvp_plugins(&pre_body), Some("{\"enabled\":[]}"));

    let plain_host = StaticUiHost::builder(StaticUiConfig::default())
        .embedded_asset("index.html", custom_html)
        .build()
        .expect("build plain host");
    let plain_srv = spawn_router(plain_host.router()).await;
    assert_eq!(
        client.get(format!("http://{}/", plain_srv.addr)).send().await.unwrap().text().await.unwrap(),
        custom_html
    );

    // 5. `IMP_UI_ASSETS_ROOT` overlay updates inline `#imp-mvp-plugins` to match overlaid
    //    `/api/mvp/plugins` and rotates `GET /` ETag while keeping `/shell.html` clean.
    #[cfg(unix)]
    {
        let ov_tmp = tempfile::tempdir().unwrap();
        let ov_link = ov_tmp.path().join("ui-assets");
        let rel1 = ov_tmp.path().join("rel1");
        std::fs::create_dir_all(rel1.join("clients/web/dist")).unwrap();
        std::fs::write(rel1.join("clients/web/dist/theme.css"), ":root { --imp-inline-ov: 1; }\n").unwrap();
        let ov_shell =
            impromptu_ui::static_host::build_static_shell_html(&hash, &ver, true, "");
        let ov_host = seed_ui_css_assets(
            StaticUiHost::builder(StaticUiConfig {
                ui_version: ver,
                asset_manifest_hash: hash.clone(),
                ui_assets_root: Some(ov_link.clone()),
                ..StaticUiConfig::default()
            })
            .embedded_asset("index.html", Bytes::from(ov_shell.clone()))
            .embedded_asset("shell.html", Bytes::from(ov_shell)),
            &hash,
        )
        .build()
        .expect("build overlay host");
        let ov_srv = spawn_router(ov_host.router()).await;
        let ov_origin = format!("http://{}", ov_srv.addr);
        let before_etag = client
            .get(format!("{ov_origin}/"))
            .send()
            .await
            .unwrap()
            .headers()["etag"]
            .to_str()
            .unwrap()
            .to_string();
        std::os::unix::fs::symlink(&rel1, &ov_link).unwrap();
        let ov_api: Value = client
            .get(format!("{ov_origin}/api/mvp/plugins"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let ov_resp = client
            .get(format!("{ov_origin}/"))
            .header("if-none-match", &before_etag)
            .send()
            .await
            .unwrap();
        assert_eq!(ov_resp.status(), StatusCode::OK);
        let ov_body = ov_resp.text().await.unwrap();
        let ov_inline: Value =
            serde_json::from_str(extract_inline_mvp_plugins(&ov_body).expect("overlay inline"))
                .expect("parse overlay inline");
        assert_eq!(ov_inline, ov_api);
        assert_ne!(ov_inline["asset_manifest_hash"], hash);
        let ov_shell_body = client
            .get(format!("{ov_origin}/shell.html"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!ov_shell_body.contains("imp-mvp-plugins"));
    }
}

fn gunzip_bytes(raw: &[u8]) -> Vec<u8> {
    use std::io::Read as _;
    let mut dec = flate2::read::GzDecoder::new(raw);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).expect("valid gzip payload");
    out
}

fn has_vary_token(headers: &HeaderMap, token: &str) -> bool {
    headers.get_all(header::VARY).iter().any(|v| {
        v.to_str()
            .ok()
            .is_some_and(|s| s.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
    })
}

#[tokio::test]
async fn static_host_gzip_negotiation_honors_rfc9110_head_etag_and_vary() {
    let hash = "0123456789abcdef";
    let big_js = format!("export const DATA = {:?};\n", "impromptu-boot-payload-".repeat(200));
    let tiny_js = "export const x = 1;\n";
    let fake_png = vec![0x89u8; 2048];
    let host = StaticUiHost::builder(StaticUiConfig {
        ui_version: hash.into(),
        asset_manifest_hash: hash.into(),
        ..StaticUiConfig::default()
    })
    .embedded_asset(format!("assets/{hash}/ui/big.js"), Bytes::from(big_js.clone()))
    .embedded_asset(format!("assets/{hash}/ui/tiny.js"), Bytes::from_static(tiny_js.as_bytes()))
    .embedded_asset(format!("assets/{hash}/ui/pic.png"), Bytes::from(fake_png.clone()))
    .embedded_asset(
        "mvp_plugins.json",
        Bytes::from(format!(
            "{{\"ui_version\":\"{hash}\",\"asset_manifest_hash\":\"{hash}\",\"enabled\":[],\"disabled\":[],\"ui_assets\":{}}}",
            serde_json::to_string(
                &(0..40).map(|i| format!("/assets/{hash}/ui/mod_{i}.js")).collect::<Vec<_>>()
            )
            .unwrap()
        )),
    )
    .build()
    .expect("build host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();
    let big_url = format!("http://{}/assets/{hash}/ui/big.js", srv.addr);

    // 1. Accept-Encoding: gzip serves compressed bytes, weak ETag, matching Content-Length, Vary.
    let gz_resp = client
        .get(&big_url)
        .header(header::ACCEPT_ENCODING, "br, gzip;q=0.8, deflate")
        .send()
        .await
        .unwrap();
    assert_eq!(gz_resp.status(), StatusCode::OK);
    assert_eq!(
        gz_resp.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    assert!(has_vary_token(gz_resp.headers(), "Accept-Encoding"));
    let etag = gz_resp.headers()[header::ETAG].to_str().unwrap().to_string();
    assert!(etag.starts_with("W/\""), "expected weak ETag: {etag}");
    let gz_cl: usize = gz_resp.headers()[header::CONTENT_LENGTH].to_str().unwrap().parse().unwrap();
    let gz_body = gz_resp.bytes().await.unwrap();
    assert_eq!(gz_body.len(), gz_cl);
    assert!(gz_body.len() < big_js.len() / 4, "expected gzip shrink: {} vs {}", gz_body.len(), big_js.len());
    assert_eq!(gunzip_bytes(&gz_body), big_js.as_bytes());

    // 2. HEAD with gzip reports compressed Content-Length and empty body; 304 keeps ETag + Vary.
    let head_gz = client
        .head(&big_url)
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(head_gz.status(), StatusCode::OK);
    assert_eq!(
        head_gz.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    assert_eq!(head_gz.headers()[header::CONTENT_LENGTH].to_str().unwrap(), gz_cl.to_string());
    assert!(head_gz.bytes().await.unwrap().is_empty());

    let r304 = client
        .get(&big_url)
        .header(header::ACCEPT_ENCODING, "gzip")
        .header(header::IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(r304.status(), StatusCode::NOT_MODIFIED);
    assert!(r304.headers().get(header::CONTENT_ENCODING).is_none());
    assert!(has_vary_token(r304.headers(), "Accept-Encoding"));

    // 3. Omitted, gzip;q=0, and *;q=0 return raw bytes with identical weak ETag and Vary.
    for ae in [None, Some("gzip;q=0, *"), Some("*;q=0"), Some("br")] {
        let mut req = client.get(&big_url);
        if let Some(v) = ae {
            req = req.header(header::ACCEPT_ENCODING, v);
        }
        let r = req.send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers().get(header::CONTENT_ENCODING).is_none(), "ae={ae:?}");
        assert!(has_vary_token(r.headers(), "Accept-Encoding"), "ae={ae:?}");
        assert_eq!(r.headers()[header::ETAG].to_str().unwrap(), etag);
        assert_eq!(r.text().await.unwrap(), big_js);
    }

    // 4. Tiny JS (< 512 B) and binary PNG stay uncompressed.
    let tiny = client
        .get(format!("http://{}/assets/{hash}/ui/tiny.js", srv.addr))
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert!(tiny.headers().get(header::CONTENT_ENCODING).is_none());
    assert_eq!(tiny.text().await.unwrap(), tiny_js);

    let png = client
        .get(format!("http://{}/assets/{hash}/ui/pic.png", srv.addr))
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert!(png.headers().get(header::CONTENT_ENCODING).is_none());
    assert!(!has_vary_token(png.headers(), "Accept-Encoding"));
    assert_eq!(png.bytes().await.unwrap().as_ref(), fake_png.as_slice());

    // 5. /api/mvp/plugins compresses and manifest.webmanifest preserves all Vary tokens.
    let mvp = client
        .get(format!("http://{}/api/mvp/plugins", srv.addr))
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(
        mvp.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    let mvp_json: Value = serde_json::from_slice(&gunzip_bytes(&mvp.bytes().await.unwrap())).unwrap();
    assert_eq!(mvp_json["ui_assets"].as_array().unwrap().len(), 40);

    let fav = client
        .get(format!("http://{}/favicon.svg?v=abcdef-102030-fedcba-r3", srv.addr))
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(fav.status(), StatusCode::OK);
    assert!(has_vary_token(fav.headers(), "Accept-Encoding"));
    let fav_is_gz = fav.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()) == Some("gzip");
    let fav_raw = fav.bytes().await.unwrap();
    let fav_svg = if fav_is_gz { gunzip_bytes(&fav_raw) } else { fav_raw.to_vec() };
    assert!(String::from_utf8(fav_svg).unwrap().contains("#abcdef"));

    let mf = client
        .get(format!("http://{}/manifest.webmanifest", srv.addr))
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(mf.status(), StatusCode::OK);
    assert!(has_vary_token(mf.headers(), "Cookie"));
    assert!(has_vary_token(mf.headers(), "Sec-CH-Prefers-Color-Scheme"));
    assert!(has_vary_token(mf.headers(), "Accept-Encoding"));

    // 6. manifest.webmanifest honors explicit theme/scheme/contrast query params and imp_theme
    //    cookie (query wins over cookie) while keeping WebAPK id="/" and rejecting arbitrary hex.
    for (q, cookie, want) in [
        ("?theme=warm-paper&scheme=light", None, "#f7f3ed"),
        ("?theme=warm-paper&scheme=dark", None, "#17130f"),
        ("?theme=terminal&scheme=light", None, "#f2f5f4"),
        ("?theme=terminal&scheme=dark", None, "#0c1110"),
        ("?theme=terminal-one-dark&scheme=light", None, "#f3f4f6"),
        ("?theme=terminal-one-dark&scheme=dark", None, "#282c34"),
        ("?theme=warm-paper&scheme=light&contrast=more", None, "#ffffff"),
        ("?theme=unknown&scheme=dark", None, "#101012"),
        ("", Some("imp_theme=warm-paper.light.normal.l"), "#f7f3ed"),
        ("?theme=terminal&scheme=dark", Some("imp_theme=warm-paper.light.normal.l"), "#0c1110"),
    ] {
        let mut req = client.get(format!("http://{}/manifest.webmanifest{q}", srv.addr));
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "manifest {q} {cookie:?}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["id"], "/", "manifest id {q}");
        assert_eq!(body["background_color"], want, "manifest bg {q} {cookie:?}");
        assert_eq!(body["theme_color"], want, "manifest theme_color {q} {cookie:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn static_host_packs_ui_and_first_party_plugin_esm_chunks_with_csp_and_frame_isolation() {
    let hash = "abcdef0123456789";
    let shell_html = build_static_shell_html(hash, hash, true, "/imp");
    static DEMO_PACK: &[(&str, &[u8])] = &[
        (
            "plugin.toml",
            b"name = \"demo\"\nversion = \"0.1.0\"\n[ui]\nentry = \"ui/dist/index.js\"\n",
        ),
        ("ui/dist/helper.js", b"export const HELPER_MARK = 'packed-helper-value';\n"),
        (
            "ui/dist/index.js",
            b"import { HELPER_MARK } from './helper.js';\nexport const ENTRY = HELPER_MARK;\nexport const loadLazy = () => import('./lazy.js');\n",
        ),
        (
            "ui/dist/lazy.js",
            b"import { HELPER_MARK } from './helper.js';\nexport const LAZY_MARK = HELPER_MARK + '-lazy';\n",
        ),
    ];
    let host = seed_ui_css_assets(
        StaticUiHost::builder(StaticUiConfig {
            base_path: "/imp".into(),
            ui_version: hash.into(),
            asset_manifest_hash: hash.into(),
            ..StaticUiConfig::default()
        })
        .embedded_asset("index.html", Bytes::from(shell_html))
        .embedded_asset(
            format!("assets/{hash}/ui/core/reactive.js"),
            "export const sig = (v) => v;\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/core/format.js"),
            "export const fmt = (v) => String(v);\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/core/host/client.js"),
            "import { sig } from '../reactive.js';\nexport const mkClient = () => sig('host');\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/core/commands.js"),
            "export const runCmd = () => 'cmd';\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/core/host/store.js"),
            "export const createStoreTransport = () => 'store';\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/components/button.js"),
            "export const defineButton = () => 'btn';\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/components/badge.js"),
            "export const defineBadge = () => 'badge';\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/components/callout.js"),
            "export const defineCallout = () => 'callout';\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/components/confirm_gate.js"),
            "export const defineConfirmGate = () => 'confirm-gate';\n",
        )
        .embedded_asset(
            format!("assets/{hash}/ui/components/confirm_gate.css"),
            ".imp-confirm-gate-extra { display: block; }\n",
        )
        .embedded_plugin_packs([impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "demo",
            assets: DEMO_PACK,
        }]),
        hash,
    )
    .build()
    .expect("build packed host");
    let srv = spawn_router(host.router()).await;
    let client = http_client();
    let origin = format!("http://{}", srv.addr);

    // 1. Canonical importmap is upgraded to map @imp/core/* (incl. host-only client.js) to one
    //    coarse chunk, keeps ui/core/commands.js standalone, and matches CSP SHA-256.
    let resp = client.get(format!("{origin}/imp/")).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let csp = resp.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_string();
    let body = resp.text().await.unwrap();
    let im_json = extract_importmap_json(&body).expect("importmap");
    assert!(csp.contains(&sha256_csp_hash(im_json)), "CSP missing packed importmap hash: {csp}");
    let im: Value = serde_json::from_str(im_json).unwrap();
    let core_chunk = im["imports"]["@imp/core/reactive.js"]
        .as_str()
        .expect("reactive.js mapped to packed chunk");
    assert!(core_chunk.contains("/ui/core/host/chunk-"), "unexpected chunk path: {core_chunk}");
    assert_eq!(im["imports"]["@imp/core/host/client.js"].as_str(), Some(core_chunk));
    assert_eq!(
        im["imports"][format!("/imp/assets/{hash}/ui/core/host/client.js")].as_str(),
        Some(core_chunk)
    );
    assert!(
        im["imports"].get("@imp/core/commands.js").is_none(),
        "ui/core/commands.js must stay standalone outside components-extra"
    );
    assert!(
        im["imports"].get("@imp/core/host/store.js").is_none(),
        "ui/core/host/store.js must stay standalone outside @imp/core"
    );
    let shell_comp_chunk = im["imports"]["@imp/components/button.js"]
        .as_str()
        .expect("button.js mapped to components-shell chunk");
    let extra_comp_chunk = im["imports"]["@imp/components/callout.js"]
        .as_str()
        .expect("callout.js mapped to components-extra chunk");
    assert_ne!(shell_comp_chunk, extra_comp_chunk);
    assert_eq!(
        im["imports"]["@imp/components/confirm_gate.js"].as_str(),
        Some(extra_comp_chunk),
        "ui/components/confirm_gate.js must pack into components-extra"
    );
    let shell_css = client
        .get(format!("{origin}/imp/assets/{hash}/ui/bundle.css"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let extra_css = client
        .get(format!("{origin}/imp/assets/{hash}/ui/components-extra.css"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!shell_css.contains("imp-confirm-gate-extra"), "confirm_gate.css leaked into bundle.css");
    assert!(extra_css.contains("imp-confirm-gate-extra"), "confirm_gate.css missing from components-extra.css");
    let host_store_url = format!("/imp/assets/{hash}/ui/core/host/store.js");
    let hs_resp = client.get(format!("{origin}{host_store_url}")).send().await.unwrap();
    assert_eq!(hs_resp.status(), StatusCode::OK);
    assert!(hs_resp.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    assert_eq!(hs_resp.headers()["cross-origin-resource-policy"], "same-origin");
    let mint_hs = client
        .post(format!("{origin}/imp/api/frame"))
        .header(header::ORIGIN, &origin)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({ "srcUrl": host_store_url }))
        .send()
        .await
        .unwrap();
    assert_eq!(mint_hs.status(), StatusCode::BAD_REQUEST);

    // 2. Packed UI chunk is served immutable, same-origin CORP (no public CORS), and rejected as frame srcUrl.
    let ch_resp = client.get(format!("{origin}{core_chunk}")).send().await.unwrap();
    assert_eq!(ch_resp.status(), StatusCode::OK);
    assert_eq!(ch_resp.headers()[header::CACHE_CONTROL], "public, max-age=31536000, immutable");
    assert!(ch_resp.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    assert_eq!(ch_resp.headers()["cross-origin-resource-policy"], "same-origin");
    let ch_txt = ch_resp.text().await.unwrap();
    assert!(ch_txt.contains("mkClient") && ch_txt.contains("fmt"), "{ch_txt}");

    let raw_reactive = client
        .get(format!("{origin}/imp/assets/{hash}/ui/core/reactive.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(raw_reactive.status(), StatusCode::OK);
    assert_eq!(raw_reactive.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");

    let mint_chunk = client
        .post(format!("{origin}/imp/api/frame"))
        .header(header::ORIGIN, &origin)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({ "srcUrl": core_chunk }))
        .send()
        .await
        .unwrap();
    assert_eq!(mint_chunk.status(), StatusCode::BAD_REQUEST);

    // 3. First-party plugin eager closure is packed into index.js under packed_sha16, lazy.js stays
    //    separate (rewritten off ./helper.js), raw helper.js still serves 200, and frame-scoped
    //    cap reads receive raw (unpacked) index.js.
    let mvp: Value =
        client.get(format!("{origin}/imp/api/mvp/plugins")).send().await.unwrap().json().await.unwrap();
    let inline_mvp: Value = serde_json::from_str(
        extract_inline_mvp_plugins(&body).expect("packed index shell must inline #imp-mvp-plugins"),
    )
    .expect("valid inline #imp-mvp-plugins JSON");
    assert_eq!(inline_mvp, mvp, "inline #imp-mvp-plugins must match /api/mvp/plugins 1:1");
    let demo = mvp["enabled"].as_array().unwrap().iter().find(|p| p["name"] == "demo").unwrap();
    let demo_sha = demo["sha16"].as_str().unwrap();
    let entry_url = demo["entryUrl"].as_str().unwrap();
    let entry_txt = client.get(format!("{origin}{entry_url}")).send().await.unwrap().text().await.unwrap();
    assert!(entry_txt.contains("packed-helper-value"), "helper must be inlined: {entry_txt}");
    assert!(!entry_txt.contains("LAZY_MARK"), "lazy module must not be inlined: {entry_txt}");
    let lazy_txt = client
        .get(format!("{origin}/imp/plugin-assets/demo/{demo_sha}/ui/dist/lazy.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!lazy_txt.contains("./helper.js"), "lazy module should import shared entry: {lazy_txt}");
    let helper_resp = client
        .get(format!("{origin}/imp/plugin-assets/demo/{demo_sha}/ui/dist/helper.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(helper_resp.status(), StatusCode::OK);
    let asset_urls: Vec<&str> = demo["assetUrls"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!asset_urls.iter().any(|u| u.ends_with("/helper.js")), "inlined helper omitted from assetUrls: {asset_urls:?}");
    let mvp_ui_assets: Vec<&str> = mvp["ui_assets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(mvp_ui_assets.contains(&core_chunk), "SW precache ui_assets must include packed chunk: {mvp_ui_assets:?}");
    assert!(
        inline_mvp["ui_assets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u.as_str() == Some(core_chunk)),
        "inline #imp-mvp-plugins ui_assets must include packed chunk: {inline_mvp}"
    );
    assert!(!mvp_ui_assets.iter().any(|u| u.ends_with("/ui/core/reactive.js")), "replaced module omitted from ui_assets: {mvp_ui_assets:?}");
    assert!(mvp_ui_assets.iter().any(|u| u.ends_with("/ui/core/commands.js")), "lazy commands.js retained in ui_assets: {mvp_ui_assets:?}");
    assert!(mvp_ui_assets.iter().any(|u| u.ends_with("/ui/core/host/store.js")), "lazy host/store.js retained in ui_assets: {mvp_ui_assets:?}");
    assert!(mvp_ui_assets.iter().any(|u| u.ends_with("/ui/bundle.css")), "bundle.css included in ui_assets: {mvp_ui_assets:?}");
    assert!(mvp_ui_assets.iter().any(|u| u.ends_with("/ui/components-extra.css")), "components-extra.css included in ui_assets: {mvp_ui_assets:?}");

    let mint_plugin = client
        .post(format!("{origin}/imp/api/frame"))
        .header(header::ORIGIN, &origin)
        .header("sec-fetch-site", "same-origin")
        .json(&serde_json::json!({ "srcUrl": entry_url }))
        .send()
        .await
        .unwrap();
    assert_eq!(mint_plugin.status(), StatusCode::CREATED);
    let p_url = mint_plugin.json::<Value>().await.unwrap()["url"].as_str().unwrap().to_string();
    let p_doc = client
        .get(format!("{origin}{p_url}"))
        .header("sec-fetch-dest", "iframe")
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let marker = format!("/imp/plugin-assets/demo/{demo_sha}/");
    let start = p_doc.find(&marker).expect("scoped plugin URL in frame doc");
    let scoped_entry = &p_doc[start..p_doc[start..].find('"').unwrap() + start];
    let frame_entry = client
        .get(format!("{origin}{scoped_entry}"))
        .header(header::ORIGIN, "null")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        frame_entry.contains("from './helper.js'"),
        "frame_cap read must receive raw unpacked plugin module: {frame_entry}"
    );

    // 4. Overlay swap repacks both UI and first-party plugin ESM chunks and invalidates stale hash.
    let tmp = tempfile::tempdir().unwrap();
    let ov_link = tmp.path().join("ui-assets");
    let ov_host = seed_ui_css_assets(
        StaticUiHost::builder(StaticUiConfig {
            ui_version: hash.into(),
            asset_manifest_hash: hash.into(),
            ui_assets_root: Some(ov_link.clone()),
            ui_assets_plugin_subdirs: vec![std::path::PathBuf::from("packages")],
            ..StaticUiConfig::default()
        })
        .embedded_asset("index.html", Bytes::from(build_static_shell_html(hash, hash, true, "")))
        .embedded_asset(format!("assets/{hash}/ui/core/reactive.js"), "export const sig = (v) => v;\n")
        .embedded_asset(format!("assets/{hash}/ui/core/format.js"), "export const fmt = () => 'v1';\n")
        .embedded_plugin_packs([impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "demo",
            assets: DEMO_PACK,
        }]),
        hash,
    )
    .build()
    .expect("build overlay packed host");
    let ov_srv = spawn_router(ov_host.router()).await;
    let ov_origin = format!("http://{}", ov_srv.addr);
    let _ = client.get(format!("{ov_origin}/")).send().await.unwrap();
    let rel1 = tmp.path().join("rel1");
    std::fs::create_dir_all(rel1.join("clients/web/core/dist")).unwrap();
    std::fs::create_dir_all(rel1.join("packages/demo/ui/dist")).unwrap();
    std::fs::write(rel1.join("clients/web/core/dist/format.js"), "export const fmt = () => 'v2-ov';\n").unwrap();
    std::fs::write(
        rel1.join("packages/demo/ui/dist/helper.js"),
        "export const HELPER_MARK = 'overlaid-helper-v2';\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&rel1, &ov_link).unwrap();
    let ov_html = client.get(format!("{ov_origin}/")).send().await.unwrap();
    let ov_csp = ov_html.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_string();
    let ov_body = ov_html.text().await.unwrap();
    let ov_im_str = extract_importmap_json(&ov_body).expect("overlay importmap");
    assert!(ov_csp.contains(&sha256_csp_hash(ov_im_str)));
    let ov_im: Value = serde_json::from_str(ov_im_str).unwrap();
    let ov_chunk = ov_im["imports"]["@imp/core/format.js"].as_str().expect("ov chunk");
    let ov_chunk_txt = client.get(format!("{ov_origin}{ov_chunk}")).send().await.unwrap().text().await.unwrap();
    assert!(ov_chunk_txt.contains("v2-ov"), "{ov_chunk_txt}");
    let ov_mvp: Value = client.get(format!("{ov_origin}/api/mvp/plugins")).send().await.unwrap().json().await.unwrap();
    let ov_inline_mvp: Value = serde_json::from_str(
        extract_inline_mvp_plugins(&ov_body).expect("overlay index shell must inline #imp-mvp-plugins"),
    )
    .expect("valid overlay inline #imp-mvp-plugins JSON");
    assert_eq!(ov_inline_mvp, ov_mvp, "overlay inline #imp-mvp-plugins must match /api/mvp/plugins");
    let ov_ui_assets: Vec<&str> = ov_mvp["ui_assets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(ov_ui_assets.contains(&ov_chunk), "overlay ui_assets must include repacked chunk: {ov_ui_assets:?}");
    assert!(!ov_ui_assets.iter().any(|u| u.ends_with("/ui/core/format.js")), "overlay replaced module omitted: {ov_ui_assets:?}");
    let ov_entry = ov_mvp["enabled"][0]["entryUrl"].as_str().unwrap();
    let ov_entry_txt = client.get(format!("{ov_origin}{ov_entry}")).send().await.unwrap().text().await.unwrap();
    assert!(ov_entry_txt.contains("overlaid-helper-v2"), "{ov_entry_txt}");
}

#[tokio::test]
async fn static_host_prebuilt_shell_meta_csp_tracks_upgraded_importmap_or_stays_raw() {
    let hash = "fedcba9876543210";
    let prebuilt_im = format!(
        "{{\"imports\":{{\"@imp/theme\":\"./assets/{hash}/ui/theme/index.js\",\"@imp/core/\":\"./assets/{hash}/ui/core/\",\"@imp/components/\":\"./assets/{hash}/ui/components/\"}}}}"
    );
    let old_hash = sha256_csp_hash(&prebuilt_im);
    let other_hash = sha256_csp_hash("console.log('theme')");
    let make_shell = |meta_csp: &str| {
        format!(
            "<!doctype html>\n\
<html lang=\"en\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  {meta_csp}\n\
  <meta name=\"imp-note\" content=\"keep {old_hash}\">\n\
  <meta name=\"imp-asset-manifest\" content=\"{hash}\">\n\
  <meta name=\"imp-static-shell\" content=\"1\">\n\
  <script type=\"importmap\">{prebuilt_im}</script>\n\
  <link rel=\"stylesheet\" href=\"./assets/{hash}/ui/bundle.css\" data-imp-ui-bundle=\"1\">\n\
</head>\n\
<body>\n\
  <div id=\"imp-root\" data-imp-shell=\"mvp\"></div>\n\
  <script type=\"module\" src=\"./assets/{hash}/ui/shell_boot.js\"></script>\n\
</body>\n\
</html>\n"
        )
    };
    let build_host = |shell: String| {
        seed_ui_css_assets(
            StaticUiHost::builder(StaticUiConfig {
                ui_version: hash.into(),
                asset_manifest_hash: hash.into(),
                ..StaticUiConfig::default()
            })
            .embedded_asset("shell.html", Bytes::from(shell.clone()))
            .embedded_asset("index.html", Bytes::from(shell))
            .embedded_asset(
                format!("assets/{hash}/ui/core/reactive.js"),
                "export const sig = (v) => v;\n",
            )
            .embedded_asset(
                format!("assets/{hash}/ui/core/format.js"),
                "export const fmt = (v) => String(v);\n",
            ),
            hash,
        )
        .build()
        .expect("build prebuilt meta-csp host")
    };
    let client = http_client();

    // 1. Prebuilt shell whose `<meta http-equiv="Content-Security-Policy">` (including
    //    case-insensitive `HTTP-EQUIV`) carries `old_hash` upgrades both `<meta>` and HTTP CSP
    //    to `new_hash`, leaving unrelated `<meta>` tags and other hashes untouched.
    for attr in [
        "http-equiv=\"Content-Security-Policy\"",
        "HTTP-EQUIV='content-security-policy'",
    ] {
        let meta_tag = format!(
            "<meta {attr} content=\"default-src 'self'; script-src 'self' {other_hash} {old_hash}; object-src 'none'\">"
        );
        let raw_shell = make_shell(&meta_tag);
        let srv = spawn_router(build_host(raw_shell.clone()).router()).await;
        let resp = client.get(format!("http://{}/shell.html", srv.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let http_csp = resp.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_string();
        let etag = resp.headers()[header::ETAG].to_str().unwrap().to_string();
        let body = resp.text().await.unwrap();
        let new_im = extract_importmap_json(&body).expect("upgraded importmap");
        assert_ne!(new_im, prebuilt_im, "importmap must be upgraded for {attr}");
        let new_hash = sha256_csp_hash(new_im);
        assert!(http_csp.contains(&new_hash), "HTTP CSP missing new hash: {http_csp}");
        assert!(!http_csp.contains(&old_hash), "HTTP CSP retained old hash: {http_csp}");
        let expected_meta = format!(
            "<meta {attr} content=\"default-src 'self'; script-src 'self' {other_hash} {new_hash}; object-src 'none'\">"
        );
        assert!(body.contains(&expected_meta), "meta CSP not upgraded: {body}");
        assert!(
            body.contains(&format!("<meta name=\"imp-note\" content=\"keep {old_hash}\">")),
            "non-CSP meta tag must not be rewritten: {body}"
        );
        let raw_host = seed_ui_css_assets(
            StaticUiHost::builder(StaticUiConfig {
                ui_version: hash.into(),
                asset_manifest_hash: hash.into(),
                ..StaticUiConfig::default()
            })
            .embedded_asset("shell.html", Bytes::from(raw_shell.clone())),
            hash,
        )
        .build()
        .expect("build unpacked prebuilt host");
        let raw_srv = spawn_router(raw_host.router()).await;
        let raw_etag = client
            .get(format!("http://{}/shell.html", raw_srv.addr))
            .send()
            .await
            .unwrap()
            .headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(etag, raw_etag, "upgraded shell must not reuse raw ETag");
        let gz_resp = client
            .get(format!("http://{}/shell.html", srv.addr))
            .header(header::ACCEPT_ENCODING, "gzip")
            .send()
            .await
            .unwrap();
        assert_eq!(gz_resp.headers()[header::ETAG].to_str().unwrap(), etag);
        let gz_bytes = gz_resp.bytes().await.unwrap();
        assert_eq!(String::from_utf8(gunzip_bytes(&gz_bytes)).unwrap(), body);

        // Index shell also gets the upgraded meta CSP plus inline #imp-mvp-plugins with a fresh ETag.
        let idx = client.get(format!("http://{}/", srv.addr)).send().await.unwrap();
        assert_eq!(idx.status(), StatusCode::OK);
        let idx_etag = idx.headers()[header::ETAG].to_str().unwrap().to_string();
        let idx_body = idx.text().await.unwrap();
        assert!(idx_body.contains(&expected_meta), "index meta CSP not upgraded: {idx_body}");
        assert!(extract_inline_mvp_plugins(&idx_body).is_some());
        assert_ne!(idx_etag, etag);
        assert_ne!(idx_etag, raw_etag);
    }

    // 2. Prebuilt shell whose `<meta>` CSP omits `old_hash` (or has a second `<meta>` CSP
    //    omitting it) stays un-upgraded so conjunctive CSP cannot block the importmap.
    for meta_tag in [
        format!("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'self'; script-src 'self' {other_hash}\">"),
        format!(
            "<meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'self' {old_hash}\">\n  \
             <meta http-equiv=\"content-security-policy\" content=\"script-src 'self' {other_hash}\">"
        ),
    ] {
        let raw_shell = make_shell(&meta_tag);
        let srv = spawn_router(build_host(raw_shell.clone()).router()).await;
        let resp = client.get(format!("http://{}/shell.html", srv.addr)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let http_csp = resp.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_string();
        let body = resp.text().await.unwrap();
        assert_eq!(body, raw_shell, "shell lacking old_hash in meta CSP must remain raw");
        assert!(http_csp.contains(&old_hash), "HTTP CSP must keep old hash: {http_csp}");
    }
}

#[tokio::test]
async fn cloud_proxy_pairing_forwarded_proto_and_host_cookie_invariants() {
    use axum::extract::ConnectInfo;
    use impromptu_ui::static_host::TAILSCALE_BRIDGE_TOKEN_HEADER;

    let seen_queries = Arc::new(Mutex::new(Vec::<String>::new()));
    let q_log = Arc::clone(&seen_queries);
    let echo = move |method: Method, OriginalUri(uri): OriginalUri, headers: HeaderMap| {
        let q_log = Arc::clone(&q_log);
        async move {
            let pq = uri.path_and_query().map_or_else(String::new, |v| v.as_str().to_string());
            q_log.lock().unwrap().push(format!("{method} {pq}"));
            let mut map = BTreeMap::new();
            for (k, v) in &headers {
                map.insert(k.as_str().to_string(), v.to_str().unwrap_or("<bin>").to_string());
            }
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))],
                serde_json::json!({ "method": method.as_str(), "pq": pq, "headers": map })
                    .to_string(),
            )
        }
    };
    let host_cookies = || async {
        let mut h = HeaderMap::new();
        for raw in [
            "__Host-imp_ui_session=s1; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=3600",
            "__Host-imp_ui_device=d1; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=86400",
            "__Host-imp_ui_session=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0",
            "__Host-tok=bad; HttpOnly; Secure; Path=/",
            "__Host-imp_ui_other=bad; HttpOnly; Secure; Path=/",
            "__host-imp_ui_session=bad; HttpOnly; Secure; Path=/",
            "__Host-imp_ui_session=nosec; HttpOnly; Path=/",
            "__Host-imp_ui_session=noho; Secure; Path=/",
            "__Host-imp_ui_session=nopath; HttpOnly; Secure",
            "__Host-imp_ui_session=subpath; HttpOnly; Secure; Path=/stores/primary/",
            "__Host-imp_ui_session=duppath; HttpOnly; Secure; Path=/; Path=/",
            "__Host-imp_ui_session=dom; HttpOnly; Secure; Path=/; Domain=example.test",
            "__Host-imp_ui_session=baredom; HttpOnly; Secure; Path=/; Domain",
            "__Host-imp_ui_session=secval; HttpOnly; Secure=1; Path=/",
        ] {
            h.append(header::SET_COOKIE, HeaderValue::from_static(raw));
        }
        (StatusCode::OK, h, "ok")
    };
    let upstream = spawn_router(
        Router::new()
            .route("/cookies", get(host_cookies))
            .fallback(any(echo)),
    )
    .await;
    let up_url = Url::parse(&format!("http://{}", upstream.addr)).unwrap();

    let make_host = |base_path: &str, proxies: &[&str]| {
        let mut cfg = StaticUiConfig {
            base_path: base_path.to_string(),
            default_store: Some("primary".into()),
            trusted_proxies: proxies.iter().map(|s| s.parse::<IpCidr>().unwrap()).collect(),
            ..StaticUiConfig::default()
        };
        cfg.proxy_stores.insert("primary".into(), up_url.clone());
        cfg.proxy_stores.insert("secondary".into(), up_url.clone());
        StaticUiHost::builder(cfg)
            .embedded_asset("index.html", Bytes::from_static(b"<!doctype html>SPA"))
            .build()
            .unwrap()
    };

    let client = http_client();
    let trusted_srv = spawn_router_with_connect_info(make_host("", &["127.0.0.1/32"]).router()).await;

    // Plain GET / serves SPA; GET & HEAD /?pair=<tok> proxy bare `/?pair=` without leaking token.
    let spa = client.get(format!("http://{}/", trusted_srv.addr)).send().await.unwrap();
    assert_eq!(spa.status(), StatusCode::OK);
    assert!(spa.text().await.unwrap().contains("SPA"));

    let secret_tok = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let pair_get: Value = client
        .get(format!("http://{}/?pair={secret_tok}", trusted_srv.addr))
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "cloud.example.test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pair_get["pq"], "/?pair=");
    assert_eq!(pair_get["headers"]["x-forwarded-proto"], "https");
    assert_eq!(pair_get["headers"]["x-forwarded-host"], "cloud.example.test");
    let pair_head = client
        .head(format!("http://{}/?pair={secret_tok}", trusted_srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(pair_head.status(), StatusCode::OK);
    assert!(
        seen_queries.lock().unwrap().iter().all(|q| !q.contains(secret_tok)),
        "raw pair token leaked to upstream: {:?}",
        *seen_queries.lock().unwrap()
    );

    // Root POST /api/auth/pair/web proxies to primary store, forwards trusted loopback
    // X-Forwarded-{Proto,Host,For}, and strips identity/bridge headers over TCP.
    let post_echo: Value = client
        .post(format!("http://{}/api/auth/pair/web", trusted_srv.addr))
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "cloud.example.test")
        .header("x-forwarded-for", "198.51.100.7, 127.0.0.1")
        .header("x-forwarded-email", "spoof@example.test")
        .header("tailscale-user-login", "spoof@example.test")
        .header("tailscale-headers-info", "spoof")
        .header(TAILSCALE_BRIDGE_TOKEN_HEADER, "spoof-bridge-token")
        .body("{}")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(post_echo["method"], "POST");
    assert_eq!(post_echo["pq"], "/api/auth/pair/web");
    let hdrs = post_echo["headers"].as_object().unwrap();
    assert_eq!(hdrs["x-forwarded-proto"], "https");
    assert_eq!(hdrs["x-forwarded-host"], "cloud.example.test");
    assert_eq!(hdrs["x-forwarded-for"], "198.51.100.7");
    for forbidden in [
        "x-forwarded-email",
        "tailscale-user-login",
        "tailscale-headers-info",
        TAILSCALE_BRIDGE_TOKEN_HEADER,
    ] {
        assert!(!hdrs.contains_key(forbidden), "TCP leaked {forbidden}");
    }

    // Multi-value and duplicate X-Forwarded-Proto are stripped even from trusted loopback.
    let multi: Value = client
        .get(format!("http://{}/stores/primary/echo", trusted_srv.addr))
        .header("x-forwarded-proto", "https, http")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!multi["headers"].as_object().unwrap().contains_key("x-forwarded-proto"));
    let mut dup_hdrs = reqwest::header::HeaderMap::new();
    dup_hdrs.append("x-forwarded-proto", "https".parse().unwrap());
    dup_hdrs.append("x-forwarded-proto", "http".parse().unwrap());
    let dup: Value = client
        .get(format!("http://{}/stores/primary/echo", trusted_srv.addr))
        .headers(dup_hdrs)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!dup["headers"].as_object().unwrap().contains_key("x-forwarded-proto"));

    // Untrusted (empty config), missing ConnectInfo, and non-loopback peer all strip X-Forwarded-*.
    let no_cfg = spawn_router_with_connect_info(make_host("", &[]).router()).await;
    let no_ci = spawn_router(make_host("", &["127.0.0.1/32"]).router()).await;
    let non_lo_router = make_host("", &["10.0.0.0/8"]).router().layer(axum::Extension(
        ConnectInfo("10.0.0.5:43210".parse::<SocketAddr>().unwrap()),
    ));
    let non_lo = spawn_router(non_lo_router).await;
    for (label, addr) in [("no_cfg", no_cfg.addr), ("no_ci", no_ci.addr), ("non_lo", non_lo.addr)] {
        let got: Value = client
            .post(format!("http://{addr}/api/auth/pair/web"))
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-host", "cloud.example.test")
            .header("x-forwarded-for", "198.51.100.7")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let h = got["headers"].as_object().unwrap();
        for k in ["x-forwarded-proto", "x-forwarded-host", "x-forwarded-for"] {
            assert!(!h.contains_key(k), "{label} leaked {k}");
        }
    }

    // RFC 6265bis __Host-imp_ui_{session,device} validation + primary-store/root-mount isolation.
    let collect_ck = |resp: &reqwest::Response| -> Vec<String> {
        resp.headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect()
    };
    let prim_ck = client
        .get(format!("http://{}/stores/primary/cookies", trusted_srv.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(
        collect_ck(&prim_ck),
        vec![
            "__Host-imp_ui_session=s1; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=3600",
            "__Host-imp_ui_device=d1; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=86400",
            "__Host-imp_ui_session=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0",
        ]
    );
    let sec_ck = client
        .get(format!("http://{}/stores/secondary/cookies", trusted_srv.addr))
        .send()
        .await
        .unwrap();
    assert!(collect_ck(&sec_ck).is_empty(), "secondary store must not set __Host-imp_ui_*");
    let sub_srv = spawn_router_with_connect_info(make_host("/imp", &["127.0.0.1/32"]).router()).await;
    let sub_ck = client
        .get(format!("http://{}/imp/stores/primary/cookies", sub_srv.addr))
        .send()
        .await
        .unwrap();
    assert!(collect_ck(&sub_ck).is_empty(), "non-root base_path must not set __Host-imp_ui_*");

    // Inbound __Host-imp_ui_* cookies stay on root primary and are stripped from secondary / subpaths.
    let mixed_cookie = "__Host-imp_ui_session=s; other=1; __Host-imp_ui_device=d; keep=2";
    let prim_in: Value = client
        .get(format!("http://{}/stores/primary/api/v1/echo", trusted_srv.addr))
        .header(header::COOKIE, mixed_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prim_in["headers"]["cookie"], mixed_cookie);
    for url in [
        format!("http://{}/stores/secondary/api/v1/echo", trusted_srv.addr),
        format!("http://{}/imp/stores/primary/api/v1/echo", sub_srv.addr),
    ] {
        let stripped: Value = client
            .get(&url)
            .header(header::COOKIE, mixed_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stripped["headers"]["cookie"], "other=1; keep=2", "{url}");
        let only_host: Value = client
            .get(&url)
            .header(header::COOKIE, "__Host-imp_ui_session=s; __Host-imp_ui_device=d")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!only_host["headers"].as_object().unwrap().contains_key("cookie"), "{url}");
    }

    // Comma-separated X-Forwarded-Host is dropped rather than taking the first entry.
    let multi_xfh: Value = client
        .post(format!("http://{}/api/auth/pair/web", trusted_srv.addr))
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "evil.example, cloud.example.test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!multi_xfh["headers"].as_object().unwrap().contains_key("x-forwarded-host"));
}

#[cfg(unix)]
#[tokio::test]
async fn tailscale_unix_upstream_routes_only_verified_unix_peer() {
    use impromptu_ui::static_host::{VerifiedTailscaleUnixPeer, TAILSCALE_BRIDGE_TOKEN_HEADER};

    let tmp = tempfile::Builder::new().prefix("impui-ts-").tempdir_in("/tmp").unwrap();
    let bridge_sock = tmp.path().join("store.sock");
    let ui_sock = tmp.path().join("ui.sock");
    let bridge_tok = "b".repeat(64);

    let make_echo = |tag: &'static str| {
        Router::new().fallback(any(move |headers: HeaderMap| async move {
            let mut map = BTreeMap::new();
            for (k, v) in &headers {
                map.insert(k.as_str().to_string(), v.to_str().unwrap_or("<bin>").to_string());
            }
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))],
                serde_json::json!({ "via": tag, "headers": map }).to_string(),
            )
        }))
    };
    let tcp_up = spawn_router(make_echo("tcp")).await;
    let unix_up_listener = tokio::net::UnixListener::bind(&bridge_sock).unwrap();
    let unix_up_task = tokio::spawn(async move {
        let _ = axum::serve(unix_up_listener, make_echo("unix")).await;
    });

    let mut cfg = StaticUiConfig {
        default_store: Some("primary".into()),
        trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
        ..StaticUiConfig::default()
    };
    cfg.proxy_stores
        .insert("primary".into(), Url::parse(&format!("http://{}", tcp_up.addr)).unwrap());
    let host = StaticUiHost::builder(cfg)
        .embedded_asset("index.html", Bytes::from_static(b"<!doctype html>WORKBENCH"))
        .tailscale_unix_upstream("primary", &bridge_sock, &bridge_tok)
        .build()
        .unwrap();

    let tcp_ui = spawn_router_with_connect_info(host.router()).await;
    let unix_ui_listener = tokio::net::UnixListener::bind(&ui_sock).unwrap();
    let unix_ui_router = host
        .router()
        .layer(axum::Extension(VerifiedTailscaleUnixPeer { uid: 0 }));
    let unix_ui_task = tokio::spawn(async move {
        let _ = axum::serve(unix_ui_listener, unix_ui_router).await;
    });

    let unix_client = Client::builder()
        .redirect(Policy::none())
        .unix_socket(ui_sock.as_path())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let ok: Value = unix_client
        .get("http://imp.tail1234.ts.net/stores/primary/api/auth/status")
        .header("x-forwarded-for", "100.64.0.5")
        .header("tailscale-user-login", "alice@example.com")
        .header(TAILSCALE_BRIDGE_TOKEN_HEADER, "client-forged")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["via"], "unix");
    assert_eq!(ok["headers"][TAILSCALE_BRIDGE_TOKEN_HEADER], bridge_tok);
    assert_eq!(ok["headers"]["x-forwarded-proto"], "https");
    assert_eq!(ok["headers"]["x-forwarded-host"], "imp.tail1234.ts.net");
    assert_eq!(ok["headers"]["x-forwarded-for"], "100.64.0.5");
    assert_eq!(ok["headers"]["tailscale-user-login"], "alice@example.com");

    // Multi-IP X-Forwarded-For is dropped so upstream whois fails closed; Funnel is 403.
    let multi_xff: Value = unix_client
        .get("http://imp.tail1234.ts.net/stores/primary/api/auth/status")
        .header("x-forwarded-for", "100.64.0.5, 100.64.0.6")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!multi_xff["headers"].as_object().unwrap().contains_key("x-forwarded-for"));
    let funnel = unix_client
        .get("http://imp.tail1234.ts.net/stores/primary/api/auth/status")
        .header("tailscale-funnel-request", "?1")
        .send()
        .await
        .unwrap();
    assert_eq!(funnel.status(), StatusCode::FORBIDDEN);
    for bad_proto in ["http", "https, http"] {
        let bad_get = unix_client
            .get("http://imp.tail1234.ts.net/stores/primary/api/auth/status")
            .header("x-forwarded-proto", bad_proto)
            .header("x-forwarded-for", "100.64.0.5")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_get.status(), StatusCode::FORBIDDEN, "GET {bad_proto}");
        let bad_post = unix_client
            .post("http://imp.tail1234.ts.net/stores/primary/api/v1/read")
            .header("x-forwarded-proto", bad_proto)
            .header("authorization", "Bearer tok")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_post.status(), StatusCode::FORBIDDEN, "POST {bad_proto}");
    }

    // TCP never uses the Unix bridge and never forwards Tailscale-User-* or bridge token.
    let tcp_got: Value = http_client()
        .get(format!("http://{}/stores/primary/api/auth/status", tcp_ui.addr))
        .header("tailscale-user-login", "alice@example.com")
        .header(TAILSCALE_BRIDGE_TOKEN_HEADER, &bridge_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tcp_got["via"], "tcp");
    let th = tcp_got["headers"].as_object().unwrap();
    assert!(!th.contains_key("tailscale-user-login"));
    assert!(!th.contains_key(TAILSCALE_BRIDGE_TOKEN_HEADER));

    unix_ui_task.abort();
    unix_up_task.abort();
}

#[tokio::test]
async fn static_host_live_reload_streams_settled_overlay_builds_only_when_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let css = tmp.path().join("clients/web/dist/theme.css");
    std::fs::create_dir_all(css.parent().unwrap()).unwrap();
    std::fs::write(&css, ":root { --v: 1; }\n").unwrap();
    let build = |live: bool, root: Option<std::path::PathBuf>| {
        StaticUiHost::builder(StaticUiConfig {
            ui_assets_root: root,
            live_reload: live,
            ui_version: "base000000000001".into(),
            asset_manifest_hash: "0123456789abcdef".into(),
            ..StaticUiConfig::default()
        })
        .embedded_asset(
            "index.html",
            "<!doctype html><html><head><meta name=\"imp-static-shell\" content=\"1\"></head><body></body></html>",
        )
        .embedded_asset("assets/0123456789abcdef/ui/theme.css", ":root { --v: 0; }\n")
        .build()
        .unwrap()
        .router()
    };
    let get = |addr: SocketAddr, path: &'static str| async move {
        reqwest::get(format!("http://{addr}{path}")).await.unwrap()
    };
    let shell_is_live = |addr: SocketAddr| async move {
        get(addr, "/").await.text().await.unwrap().contains("name=\"imp-live-reload\"")
    };

    // Off without the flag, and off without a source overlay even with it.
    for app in [build(false, Some(tmp.path().into())), build(true, None)] {
        let srv = spawn_router(app).await;
        assert_eq!(get(srv.addr, "/api/ui/events").await.status(), StatusCode::NOT_FOUND);
        assert!(!shell_is_live(srv.addr).await);
    }

    let srv = spawn_router(build(true, Some(tmp.path().into()))).await;
    assert!(shell_is_live(srv.addr).await);
    let mut resp = get(srv.addr, "/api/ui/events").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut next = async || {
        let chunk = tokio::time::timeout(Duration::from_secs(10), resp.chunk());
        String::from_utf8(chunk.await.unwrap().unwrap().unwrap().to_vec()).unwrap()
    };
    let first = next().await;
    assert!(first.contains("event: frontend_reload") && first.contains("ui_version"), "{first}");
    std::fs::write(&css, ":root { --v: 22; }\n").unwrap();
    let second = next().await;
    assert!(second.contains("event: frontend_reload"), "{second}");
    assert_ne!(first, second);
}
