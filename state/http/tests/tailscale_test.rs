//! End-to-end tests for opt-in Tailscale remote-access probing,
//! `Tailscale-Funnel-Request` fail-closed guards, `trusted_proxies` header
//! sanitization, and `Tailscale-User-Login` recording.

use axum::http::header;
use impromptu_store::{MemoryBackend, StoreBackend};
use impromptu_store_http::{
    classify_running_with_serve, validate_funnel_allow_path, AuthScope, DeviceAuthStore,
    DeviceSummary, DigestTokenAuthBackend, IpCidr, Principal, RemoteAccessProbeOptions,
    RemoteAccessState, RemoteAccessStatus, StoreHttpConfig, StoreHttpHandle, StoreHttpServer,
    TokenGrant, TokenPairOutput,
};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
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

#[cfg(unix)]
fn write_fake_tailscale(dir: &Path, status_json: &str, serve_json: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("tailscale");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"status\" ]; then\n  cat <<'EOF'\n{status_json}\nEOF\n  exit 0\nfi\nif [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n  cat <<'EOF'\n{serve_json}\nEOF\n  exit 0\nfi\nexit 2\n"
    );
    std::fs::write(&bin, script).expect("write fake tailscale");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod 755");
    bin
}

fn setup_backends() -> (TempDir, Arc<DigestTokenAuthBackend>, DeviceAuthStore) {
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

#[tokio::test]
async fn remote_access_probe_disabled_by_default_and_owner_only() {
    let (_dir, op, _dev) = setup_backends();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let server = StoreHttpServer::builder(backend)
        .auth_backend(op)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Unauthenticated -> 401.
    assert_eq!(
        http.get(format!("{base}/api/auth/remote-access"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    // Non-owner -> 403.
    for tok in ["peer-tok", "agent-tok"] {
        assert_eq!(
            http.get(format!("{base}/api/auth/remote-access"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    // Owner when enable_tailscale_probe is false (default) -> 404.
    assert_eq!(
        http.get(format!("{base}/api/auth/remote-access"))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    handle.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn remote_access_probe_opt_in_with_fake_tailscale_binary() {
    let (dir, op, dev) = setup_backends();
    let cfg = StoreHttpConfig {
        enable_tailscale_probe: true,
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
        public_url: "https://node.tailnet.ts.net".into(),
        ..Default::default()
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let fake_bin = write_fake_tailscale(
        dir.path(),
        r#"{"BackendState":"Running","Self":{"DNSName":"node.tailnet.ts.net."},"CurrentTailnet":{"Name":"example.ts.net","MagicDNSEnabled":true},"CertDomains":["node.tailnet.ts.net"]}"#,
        &format!(
            r#"{{"TCP":{{"443":{{"HTTPS":true}}}},"Web":{{"node.tailnet.ts.net:443":{{"Handlers":{{"/":{{"Proxy":"http://127.0.0.1:{port}"}}}}}}}}}}"#
        ),
    );

    let server = StoreHttpServer::builder({ let b = Arc::new(MemoryBackend::new()); impromptu_store::seed_store_owner(b.as_ref(), "human:owner").unwrap(); b })
        .config(cfg)
        .auth_backend(op)
        .device_auth(dev)
        .tailscale_bin(fake_bin)
        .build()
        .unwrap();
    let handle = server.spawn(listener).unwrap();
    let base = handle.base_url();
    let http = client();

    let resp = http
        .get(format!("{base}/api/auth/remote-access"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        resp.headers()
            .get(header::VARY)
            .and_then(|v| v.to_str().ok()),
        Some("Cookie, Authorization, Origin")
    );
    let status: RemoteAccessStatus = resp.json().await.unwrap();
    assert_eq!(status.state, RemoteAccessState::Active);
    assert_eq!(status.tailnet_name.as_deref(), Some("example.ts.net"));
    assert_eq!(status.dns_name.as_deref(), Some("node.tailnet.ts.net"));
    assert_eq!(
        status.https_url.as_deref(),
        Some("https://node.tailnet.ts.net")
    );
    assert!(status.device_auth);
    assert!(status.trusted_proxies_configured);
    assert!(!status.funnel_active);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn funnel_guard_and_trusted_proxy_header_sanitization() {
    let (_dir, op, dev) = setup_backends();
    let mut cfg = StoreHttpConfig {
        allow_remote: true,
        allow_funnel: true,
        funnel_allow_paths: vec!["/api/hello".into(), "/healthz".into()],
        ..Default::default()
    };
    // Initially NO trusted proxies configured -> Tailscale-User-Login & XFF stripped!
    let srv_untrusted = StoreHttpServer::builder({ let b = Arc::new(MemoryBackend::new()); impromptu_store::seed_store_owner(b.as_ref(), "human:owner").unwrap(); b })
        .config(cfg.clone())
        .auth_backend(Arc::clone(&op) as Arc<dyn impromptu_store_http::AuthBackend>)
        .device_auth(dev.clone())
        .build()
        .unwrap();
    let h_untrusted = spawn(srv_untrusted).await;
    let base_u = h_untrusted.base_url();
    let http = client();

    // Funnel request to allowlisted /api/hello succeeds, while non-allowlisted /api/v1/commit is 403!
    assert_eq!(
        http.get(format!("{base_u}/api/hello"))
            .header("tailscale-funnel-request", "1")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{base_u}/api/v1/commit"))
            .header("tailscale-funnel-request", "1")
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Pair a device and send forged Tailscale-User-Login from an UNTRUSTED peer -> stripped!
    let offer: Value = http
        .post(format!("{base_u}/api/auth/pair/start"))
        .bearer_auth("owner-tok")
        .json(&json!({ "scope": "owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pair: TokenPairOutput = http
        .post(format!("{base_u}/api/auth/pair/exchange"))
        .header("tailscale-user-login", "forged@evil.ts.net")
        .json(&json!({ "code": offer["qr_code"].as_str().unwrap() }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let list_u: Value = http
        .get(format!("{base_u}/api/auth/devices"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let devs_u: Vec<DeviceSummary> = serde_json::from_value(list_u["devices"].clone()).unwrap();
    assert_eq!(devs_u[0].tailscale_login, None);
    h_untrusted.shutdown().await.unwrap();

    // Now trust 127.0.0.1/32 -> Tailscale-User-Login is recorded on non-Funnel requests,
    // and stripped on Funnel requests.
    cfg.trusted_proxies = vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()];
    let srv_trusted = StoreHttpServer::builder({ let b = Arc::new(MemoryBackend::new()); impromptu_store::seed_store_owner(b.as_ref(), "human:owner").unwrap(); b })
        .config(cfg)
        .auth_backend(op)
        .device_auth(dev)
        .build()
        .unwrap();
    let h_trusted = spawn(srv_trusted).await;
    let base_t = h_trusted.base_url();

    assert_eq!(
        http.get(format!("{base_t}/api/auth/status"))
            .bearer_auth(&pair.access_token)
            .header("tailscale-user-login", "Alice@Example.COM")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let list_t: Value = http
        .get(format!("{base_t}/api/auth/devices"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let devs_t: Vec<DeviceSummary> = serde_json::from_value(list_t["devices"].clone()).unwrap();
    assert_eq!(
        devs_t[0].tailscale_login.as_deref(),
        Some("Alice@Example.COM")
    );
    h_trusted.shutdown().await.unwrap();
}

#[test]
fn funnel_allow_path_validation_and_serve_classification() {
    assert_eq!(validate_funnel_allow_path("/api/hello").unwrap(), "/api/hello");
    assert_eq!(validate_funnel_allow_path("/healthz/").unwrap(), "/healthz");
    assert!(validate_funnel_allow_path("/api/auth/pair/web").is_err());
    assert!(validate_funnel_allow_path("").is_err());
    assert!(validate_funnel_allow_path("/").is_err());
    assert!(validate_funnel_allow_path("api/hello").is_err());
    assert!(validate_funnel_allow_path("/api/../secret").is_err());
    assert!(validate_funnel_allow_path("/api/hello?x=1").is_err());

    let opts = RemoteAccessProbeOptions {
        tailscale_bin: None,
        listen_port: 7710,
        base_path: String::new(),
        public_url: Some("https://demo.ts.net".into()),
        device_auth: true,
        auth_configured: true,
        trusted_proxies_configured: true,
        allow_funnel: false,
        funnel_allow_paths: Vec::new(),
        timeout: Duration::from_secs(1),
    };
    let status_json = br#"{"BackendState":"Running","Self":{"DNSName":"demo.ts.net."},"CurrentTailnet":{"Name":"demo-net","MagicDNSEnabled":true},"CertDomains":["demo.ts.net"]}"#;
    let serve_fg = br#"{"Foreground":{"pid123":{"TCP":{"443":{"HTTPS":true}},"Web":{"demo.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:7710"}}}}}}}"#;
    let res = classify_running_with_serve(&opts, status_json, serve_fg, 1_000);
    assert_eq!(res.state, RemoteAccessState::Active);
    assert_eq!(res.https_url.as_deref(), Some("https://demo.ts.net"));
    assert!(!res.funnel_active);
}

#[tokio::test]
async fn funnel_guard_with_non_empty_base_path() {
    let (_dir, op, dev) = setup_backends();
    let cfg = StoreHttpConfig {
        base_path: "/sub".into(),
        allow_funnel: true,
        funnel_allow_paths: vec!["/api/hello".into()],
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
    assert!(base.ends_with("/sub"));
    let http = client();

    // Allowlisted path under base_path succeeds with Tailscale-Funnel-Request.
    assert_eq!(
        http.get(format!("{base}/api/hello"))
            .header("tailscale-funnel-request", "1")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    // Non-allowlisted and /api/auth/* paths under base_path are rejected with 403.
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .header("tailscale-funnel-request", "1")
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/auth/pair/exchange"))
            .header("tailscale-funnel-request", "1")
            .json(&json!({ "code": "ABCD-EFGH" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    handle.shutdown().await.unwrap();
}
