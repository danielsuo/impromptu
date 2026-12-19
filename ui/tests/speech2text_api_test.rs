#[allow(dead_code)]
mod common;

use agent_test_common::http::raw_http;
use axum::body::Bytes;
use axum::routing::post;
use axum::{Json, Router};
use common::Ui;
use serde_json::json;
use tokio::net::TcpListener;

async fn spawn_mock_transcribe_server() -> String {
    let app = Router::new().route(
        "/transcribe",
        post(|body: Bytes| async move { Json(json!({ "text": format!("bytes:{}", body.len()) })) }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/transcribe")
}

#[tokio::test]
async fn speech2text_mvp_plugin_routes_and_transcribe_api_work_and_respect_config() {
    let upstream = spawn_mock_transcribe_server().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let builtin_dir = tmp.path().join("builtins/speech2text");
    std::fs::create_dir_all(&builtin_dir).unwrap();
    std::fs::write(
        builtin_dir.join("plugin.toml"),
        include_str!("../../plugins/speech2text/plugin.toml"),
    )
    .unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[plugins.speech2text]
enabled = true
provider = "server"
endpoint = "{upstream}"
language = "en-US"
max_duration_secs = 45
"#
        ),
    )
    .unwrap();

    let (ui, _, _) = Ui::start_seeded(
        "speech2text_api",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.with_builtin_plugin_roots([builtin_dir.clone()])
                .with_embedded_plugin_assets(vec![impromptu_ui::EmbeddedPluginAssetPack {
                    plugin: "speech2text",
                    assets: impromptu_speech2text::EMBEDDED_UI_ASSETS,
                }])
        },
    )
    .await;

    // 0. GET / sets Permissions-Policy: microphone=(self) when speech2text is enabled
    let root_on = raw_http(ui.addr, "GET", "/", &[], None).await;
    assert_eq!(root_on.status, 200);
    let pp_on = root_on.headers.to_ascii_lowercase();
    assert!(
        pp_on.contains("microphone=(self)"),
        "expected microphone=(self) on / when speech2text enabled, got {pp_on:?}"
    );

    // 1. /api/mvp/plugins includes speech2text with compiled entry & stylesheet
    let mvp = ui.req("GET", "/api/mvp/plugins", None, 200).await;
    let plugins = mvp["enabled"].as_array().expect("enabled plugins array");
    let s2t = plugins
        .iter()
        .find(|p| p["name"] == "speech2text")
        .expect("speech2text present in /api/mvp/plugins");
    let entry_url = s2t["entryUrl"].as_str().expect("entryUrl");
    let style_url = s2t["styleUrls"][0].as_str().expect("styleUrl");
    assert!(entry_url.starts_with("/plugin-assets/speech2text/"));
    assert!(entry_url.ends_with("/ui/dist/index.js"));
    assert!(style_url.ends_with("/ui/speech2text.css"));

    let entry_res = raw_http(ui.addr, "GET", entry_url, &[], None).await;
    assert_eq!(entry_res.status, 200);
    assert!(entry_res.body().contains("registerWorkbenchPlugin"));

    let dict_url = entry_url.replace("ui/dist/index.js", "ui/dist/dictation.js");
    let dict_res = raw_http(ui.addr, "GET", &dict_url, &[], None).await;
    assert_eq!(dict_res.status, 200);

    let css_res = raw_http(ui.addr, "GET", style_url, &[], None).await;
    assert_eq!(css_res.status, 200);
    assert!(css_res.body().contains("imp-s2t-mic"));

    // 2. /api/transcribe/status reports enabled server provider
    let st = ui.req("GET", "/api/transcribe/status", None, 200).await;
    assert_eq!(st["enabled"], true);
    assert_eq!(st["provider"], "server");
    assert_eq!(st["max_duration_secs"], 45);

    // 3. POST /api/transcribe proxies valid audio and validates errors
    let ok = raw_http(
        ui.addr,
        "POST",
        "/api/transcribe",
        &[("content-type", "audio/webm")],
        Some("12345"),
    )
    .await;
    assert_eq!(ok.status, 200, "body: {}", ok.body());
    let ok_json: serde_json::Value = serde_json::from_str(&ok.body()).unwrap();
    assert_eq!(ok_json["text"], "bytes:5");

    let bad_mime = raw_http(
        ui.addr,
        "POST",
        "/api/transcribe",
        &[("content-type", "text/plain")],
        Some("123"),
    )
    .await;
    assert_eq!(bad_mime.status, 415);

    let missing_mime = raw_http(ui.addr, "POST", "/api/transcribe", &[], Some("123")).await;
    assert_eq!(missing_mime.status, 415);

    let empty = raw_http(
        ui.addr,
        "POST",
        "/api/transcribe",
        &[("content-type", "audio/webm")],
        Some(""),
    )
    .await;
    assert_eq!(empty.status, 400);

    // Exhaust remaining per-minute rate budget (1 ok already ran, 5 more ok, 7th returns 429).
    for _ in 1..impromptu_speech2text::MAX_TRANSCRIBES_PER_MINUTE {
        let r = raw_http(
            ui.addr,
            "POST",
            "/api/transcribe",
            &[("content-type", "audio/webm")],
            Some("12345"),
        )
        .await;
        assert_eq!(r.status, 200, "body: {}", r.body());
    }
    let rate_limited = raw_http(
        ui.addr,
        "POST",
        "/api/transcribe",
        &[("content-type", "audio/webm")],
        Some("12345"),
    )
    .await;
    assert_eq!(rate_limited.status, 429, "body: {}", rate_limited.body());

    // 4. PATCH /api/settings rejects invalid [plugins.speech2text] without mutating runtime config
    let snap = ui.req("GET", "/api/settings", None, 200).await;
    let base_hash = snap["file"]["baseHash"].as_str().expect("baseHash");
    let bad_patch = json!({
        "clientOpId": "op-s2t-bad-endpoint",
        "baseHash": base_hash,
        "ops": [{ "op": "set", "path": "plugins.speech2text.endpoint", "value": "http://insecure.example/t" }]
    })
    .to_string();
    let bad_res = raw_http(
        ui.addr,
        "PATCH",
        "/api/settings",
        &[("content-type", "application/json")],
        Some(&bad_patch),
    )
    .await;
    assert_ne!(
        bad_res.status,
        200,
        "insecure speech2text endpoint must be rejected: {}",
        bad_res.body()
    );
    let st_still = ui.req("GET", "/api/transcribe/status", None, 200).await;
    assert_eq!(st_still["enabled"], true);

    // 4b. Toggle via /api/plugins/groups/speech2text/toggle updates state.transcribe immediately
    let grp_off = ui
        .req(
            "POST",
            "/api/plugins/groups/speech2text/toggle",
            Some(r#"{"enabled":false}"#),
            200,
        )
        .await;
    assert_eq!(grp_off["enabled"], false);
    assert_eq!(
        ui.req("GET", "/api/transcribe/status", None, 200).await["enabled"],
        false
    );
    let grp_on = ui
        .req(
            "POST",
            "/api/plugins/groups/speech2text/toggle",
            Some(r#"{"enabled":true}"#),
            200,
        )
        .await;
    assert_eq!(grp_on["enabled"], true);
    assert_eq!(
        ui.req("GET", "/api/transcribe/status", None, 200).await["enabled"],
        true
    );

    // 4c. Hot-disable via GET /api/settings + PATCH /api/settings hides plugin & disables endpoint
    let snap2 = ui.req("GET", "/api/settings", None, 200).await;
    let base_hash2 = snap2["file"]["baseHash"].as_str().expect("baseHash");
    let patch_body = json!({
        "clientOpId": "op-s2t-disable",
        "baseHash": base_hash2,
        "ops": [{ "op": "set", "path": "plugins.speech2text.enabled", "value": false }]
    })
    .to_string();
    let patch_res = ui
        .req("PATCH", "/api/settings", Some(patch_body.as_str()), 200)
        .await;
    assert_eq!(patch_res["wrote"], true);

    let st_after = ui.req("GET", "/api/transcribe/status", None, 200).await;
    assert_eq!(st_after["enabled"], false);

    let mvp_after = ui.req("GET", "/api/mvp/plugins", None, 200).await;
    let has_s2t = mvp_after["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "speech2text");
    assert!(
        !has_s2t,
        "disabled speech2text must be omitted from /api/mvp/plugins"
    );
    assert!(
        mvp_after["disabled"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "speech2text"),
        "disabled list should include speech2text"
    );

    let disabled_post = raw_http(
        ui.addr,
        "POST",
        "/api/transcribe",
        &[("content-type", "audio/webm")],
        Some("123"),
    )
    .await;
    assert_eq!(disabled_post.status, 503);

    // 5. GET / restores Permissions-Policy: microphone=() when speech2text is disabled
    let root_off = raw_http(ui.addr, "GET", "/", &[], None).await;
    assert_eq!(root_off.status, 200);
    let pp_off = root_off.headers.to_ascii_lowercase();
    assert!(
        pp_off.contains("microphone=()"),
        "expected microphone=() on / when speech2text disabled, got {pp_off:?}"
    );
}
