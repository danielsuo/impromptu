//! Standalone OOP `impromptu-models` refresh integration test.

#[allow(dead_code)]
mod common;

use common::Ui;
use serde_json::json;

#[tokio::test]
async fn standalone_ui_models_refresh_wakes_builtin_models_plugin_with_store_target() {
    use axum::routing::get;
    use axum::{Json, Router};
    use impromptu_models::{
        list_active_models, QUOTA_REFRESH_FAILED_EVENT, QUOTA_REFRESH_STARTED_EVENT,
        QUOTA_UPDATED_EVENT,
    };

    let models_dir = impromptu_host::plugin::find_builtin_plugin_dir("models")
        .expect("locate builtin plugins/models manifest");
    assert!(
        impromptu_host::plugin::resolve_bare_plugin_exe("impromptu-models").is_some(),
        "impromptu-models binary must be resolvable for standalone UI OOP dispatch"
    );

    // 1. Configured `[gemini]` endpoint: `POST /api/models/refresh` on standalone `ServerConfig`
    //    wakes builtin OOP `impromptu-models` (with `HostContext.store_target`), emitting
    //    `quota.refresh.started(request_seq)` -> Store upsert -> `quota.updated(request_seq)`.
    let mock_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_app = Router::new().route(
        "/v1beta/models",
        get(|| async {
            Json(json!({
                "models": [{
                    "name": "models/gemini-2.5-flash",
                    "displayName": "Gemini 2.5 Flash",
                    "inputTokenLimit": 1_048_576,
                    "outputTokenLimit": 65_536,
                    "supportedGenerationMethods": ["generateContent"]
                }]
            }))
        }),
    );
    let mock_srv = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    let cfg_tmp = tempfile::tempdir().unwrap();
    let cfg_path = cfg_tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!("[gemini]\nbase_url = \"http://{mock_addr}\"\nallow_unauthenticated = true\n"),
    )
    .unwrap();
    let (u, _, st) = Ui::start_seeded("standalone_models_refresh.db", |_, _| {}, |mut c| {
        c.config_path = Some(cfg_path.clone());
        c.builtin_plugin_roots = vec![models_dir.clone()];
        c.poll_ms = 25;
        c
    })
    .await;

    let resp = u.req("POST", "/api/models/refresh?force=1", Some("{}"), 202).await;
    let req_seq = resp["event"]["seq"].as_u64().expect("models.refresh event seq");
    let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let evs = st.events_since(req_seq, Some(50)).unwrap();
        if let Some(updated) = evs.iter().find(|e| e.kind == QUOTA_UPDATED_EVENT) {
            assert!(
                evs.iter().any(|e| e.kind == QUOTA_REFRESH_STARTED_EVENT
                    && e.payload["request_seq"] == json!(req_seq)),
                "expected quota.refresh.started for req_seq={req_seq}: {evs:?}"
            );
            assert_eq!(updated.payload["request_seq"], json!(req_seq));
            break;
        }
        assert!(
            tokio::time::Instant::now() < dl,
            "timed out waiting for builtin models plugin quota.updated; events={:?}, plugins={}",
            evs,
            u.req("GET", "/api/plugins", None, 200).await
        );
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    assert!(
        list_active_models(&st, 10)
            .unwrap()
            .iter()
            .any(|m| m.record.id.contains("gemini-2.5-flash")),
        "discovered model must be persisted in primary store.db"
    );
    u.end().await;
    mock_srv.abort();

    // 2. Unconfigured default-enabled `[gemini]` (no API key): `POST /api/models/refresh` emits
    //    neither `quota.refresh.started` nor `quota.refresh.failed`.
    let uncfg_path = cfg_tmp.path().join("unconfigured.toml");
    std::fs::write(
        &uncfg_path,
        "[gemini]\napi_key_env = \"IMP_TEST_UNSET_STANDALONE_UI_KEY_6203\"\n",
    )
    .unwrap();
    let (u2, _, st2) = Ui::start_seeded("standalone_models_unconfigured.db", |_, _| {}, |mut c| {
        c.config_path = Some(uncfg_path.clone());
        c.builtin_plugin_roots = vec![models_dir.clone()];
        c.poll_ms = 25;
        c
    })
    .await;
    let resp2 = u2.req("POST", "/api/models/refresh?force=1", Some("{}"), 202).await;
    let req_seq2 = resp2["event"]["seq"].as_u64().expect("models.refresh seq");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let evs2 = st2.events_since(req_seq2, Some(50)).unwrap();
    assert!(
        !evs2.iter().any(|e| matches!(
            e.kind.as_str(),
            QUOTA_REFRESH_STARTED_EVENT | QUOTA_REFRESH_FAILED_EVENT | QUOTA_UPDATED_EVENT
        )),
        "unconfigured builtin gemini must stay silent on wildcard refresh: {evs2:?}"
    );
    u2.end().await;
}
