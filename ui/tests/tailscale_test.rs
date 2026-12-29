//! Offline Tailscale pairing/QR helpers and `StaticUiHost` `/pair` page tests.
//! Live `/api/auth/pair/*`, funnel middleware, and `Tailscale-User-*` header tests live in
//! `packages/store_http/tests/tailscale_test.rs`.

use agent_test_common::http::raw_http;
use impromptu_ui::device_auth::DeviceScope;
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
use std::net::SocketAddr;
use std::path::PathBuf;
use tempfile::TempDir;
use tokio::net::TcpListener;

fn header_val<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
    raw_headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn setup_dirs() -> (TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::create_dir_all(&auth_dir).unwrap();
    (tmp, store_dir.join("store.db"), auth_dir)
}

#[tokio::test]
async fn static_host_pair_page_enforces_csp_and_rejects_query_codes() {
    let host = StaticUiHost::builder(StaticUiConfig {
        base_path: "/imp".into(),
        ..StaticUiConfig::default()
    })
    .build()
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            host.router().into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let ok = raw_http(addr, "GET", "/imp/pair?mode=pwa", &[], None).await;
    assert_eq!(ok.status, 200);
    assert_eq!(header_val(&ok.headers, "cache-control"), Some("no-store"));
    assert_eq!(header_val(&ok.headers, "referrer-policy"), Some("no-referrer"));
    assert_eq!(header_val(&ok.headers, "x-frame-options"), Some("DENY"));
    let csp = header_val(&ok.headers, "content-security-policy").expect("CSP");
    assert!(csp.contains("default-src 'none'") && csp.contains("'nonce-"), "csp={csp}");

    for bad in ["/imp/pair?code=abc", "/imp/pair?token=xyz", "/imp/pair?a=1&%2563ode=abc"] {
        let r = raw_http(addr, "GET", bad, &[], None).await;
        assert_eq!(r.status, 400, "{bad} must be rejected with 400");
        assert!(r.body().contains("Pairing codes in the URL query string are rejected."));
    }
    task.abort();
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
