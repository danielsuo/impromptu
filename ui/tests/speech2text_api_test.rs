//! `StaticUiHost` integration test for the unbundled `speech2text` Ring 1a UI pack.

use agent_test_common::http::raw_http;
use serde_json::json;

const SPEECH2TEXT_UI_ASSETS: &[(&str, &[u8])] =
    match impromptu_ui_assets::lookup_plugin_pack("speech2text") {
        Some(assets) => assets,
        None => panic!("missing embedded speech2text plugin UI pack in impromptu_ui_assets"),
    };

const COMPUTER_UI_ASSETS: &[(&str, &[u8])] =
    match impromptu_ui_assets::lookup_plugin_pack("computer") {
        Some(assets) => assets,
        None => panic!("missing embedded computer plugin UI pack in impromptu_ui_assets"),
    };


#[tokio::test]
async fn static_ui_host_serves_real_speech2text_ring1a_pack_and_reverts_mic_when_disabled() {
    use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
    use tokio::net::TcpListener;

    async fn start_static(disabled: &[&str]) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        impromptu_ui::register_ui_assets!(impromptu_ui_assets);
        let s2t_pack = impromptu_ui::EmbeddedPluginAssetPack::lookup_registered("speech2text")
            .expect("registered speech2text plugin pack");
        let computer_pack = impromptu_ui::EmbeddedPluginAssetPack::lookup_registered("computer")
            .expect("registered computer plugin pack");
        assert_eq!(s2t_pack.assets, SPEECH2TEXT_UI_ASSETS);
        assert_eq!(computer_pack.assets, COMPUTER_UI_ASSETS);
        assert_eq!(impromptu_ui::EmbeddedPluginAssetPack::lookup_registered("unknown"), None);
        let host = StaticUiHost::builder(StaticUiConfig {
            ui_version: "0.1.0-test".into(),
            asset_manifest_hash: "abcdef0123456789".into(),
            ..StaticUiConfig::default()
        })
        .embedded_asset("index.html", "<!doctype html><title>Impromptu</title>")
        .embedded_asset("shell.html", "<!doctype html><title>Impromptu</title>")
        .embedded_plugin_packs([s2t_pack, computer_pack])
        .disabled_plugins(disabled.iter().copied())
        .build()
        .expect("build StaticUiHost with real speech2text pack");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                host.router().into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });
        (addr, task)
    }

    let (addr_on, task_on) = start_static(&[]).await;
    let root_on = raw_http(addr_on, "GET", "/", &[], None).await;
    assert_eq!(root_on.status, 200);
    assert!(
        root_on.headers.to_ascii_lowercase().contains("microphone=(self)"),
        "expected microphone=(self) on StaticUiHost /, got {:?}",
        root_on.headers
    );
    let frame_on =
        raw_http(addr_on, "GET", "/imp-frame.html", &[("sec-fetch-site", "same-origin")], None)
            .await;
    assert_eq!(frame_on.status, 200);
    assert!(
        frame_on.headers.to_ascii_lowercase().contains("microphone=()"),
        "<imp-frame> must keep microphone=(), got {:?}",
        frame_on.headers
    );

    let mvp_res = raw_http(addr_on, "GET", "/api/mvp/plugins", &[], None).await;
    assert_eq!(mvp_res.status, 200);
    let mvp: serde_json::Value = serde_json::from_str(mvp_res.body()).unwrap();
    let s2t = mvp["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "speech2text")
        .expect("speech2text in StaticUiHost /api/mvp/plugins");
    assert_eq!(s2t["trust"], "first-party");
    assert_eq!(s2t["ring"], "ring1a");
    assert_eq!(s2t["omnibox"], json!({ "enabled": true }));
    assert!(s2t["capabilities"].as_array().unwrap().iter().any(|c| c == "microphone"));
    let entry_url = s2t["entryUrl"].as_str().expect("entryUrl");
    assert!(entry_url.ends_with("/ui/dist/index.js"), "entryUrl={entry_url}");
    let prefix = entry_url.strip_suffix("ui/dist/index.js").unwrap();
    for rel in [
        "ui/dist/dictation.js",
        "ui/dist/index.js",
        "ui/dist/service.js",
        "ui/speech2text.css",
    ] {
        let r = raw_http(addr_on, "GET", &format!("{prefix}{rel}"), &[], None).await;
        assert_eq!(r.status, 200, "expected 200 for {prefix}{rel}");
        assert!(!r.bytes.is_empty(), "empty body for {rel}");
    }
    assert_eq!(raw_http(addr_on, "GET", &format!("{prefix}plugin.toml"), &[], None).await.status, 404);
    assert_eq!(raw_http(addr_on, "POST", "/api/speech2text/transcribe", &[], Some("{}")).await.status, 404);
    assert!(
        !mvp["enabled"].as_array().unwrap().iter().any(|p| p["name"] == "computer"),
        "default_enabled = false computer pack must stay disabled on StaticUiHost: {mvp}"
    );
    assert_eq!(mvp["disabled"], json!(["computer"]));
    task_on.abort();

    let (addr_off, task_off) = start_static(&["speech2text"]).await;
    let root_off = raw_http(addr_off, "GET", "/", &[], None).await;
    assert_eq!(root_off.status, 200);
    assert!(
        root_off.headers.to_ascii_lowercase().contains("microphone=()"),
        "expected microphone=() on StaticUiHost / when disabled, got {:?}",
        root_off.headers
    );
    let mvp_off: serde_json::Value =
        serde_json::from_str(raw_http(addr_off, "GET", "/api/mvp/plugins", &[], None).await.body())
            .unwrap();
    assert!(!mvp_off["enabled"].as_array().unwrap().iter().any(|p| p["name"] == "speech2text"));
    assert_eq!(mvp_off["disabled"], json!(["computer", "speech2text"]));
    assert_eq!(raw_http(addr_off, "GET", entry_url, &[], None).await.status, 403);
    task_off.abort();
}
