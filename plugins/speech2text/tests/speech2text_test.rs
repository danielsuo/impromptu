use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use impromptu_core::{Context, Plugin};
use impromptu_core::plugin::{
    CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_speech2text::{
    extract_gemini_transcript, normalize_transcript, run_plugin_io, validate_model_segment,
    AudioPayload, OssTranscribeBackend, Speech2Text, Speech2TextConfig, Speech2TextRuntime,
    Speech2TextService, TranscribeError, TranscriptionProvider, EMBEDDED_UI_ASSETS,
    MAX_AUDIO_BYTES, MAX_CONCURRENT_TRANSCRIBES, MAX_TRANSCRIBES_PER_MINUTE, MAX_TRANSCRIPT_CHARS,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;
use tokio::net::TcpListener;

#[derive(Clone)]
struct RecordedRequest {
    kind: String,
    meta: String,
    body: Vec<u8>,
}

#[derive(Clone, Default)]
struct CapturedUpstream {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
}

async fn spawn_mock_server() -> (String, CapturedUpstream) {
    let cap = CapturedUpstream::default();
    let cap_clone = cap.clone();
    let app = Router::new()
        .route(
            "/gemini",
            post(
                |State(c): State<CapturedUpstream>, headers: HeaderMap, body: Bytes| async move {
                    let key = headers
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    c.requests.lock().unwrap().push(RecordedRequest {
                        kind: "gemini".into(),
                        meta: key,
                        body: body.to_vec(),
                    });
                    Json(json!({
                        "candidates": [{
                            "content": { "parts": [{ "text": "hello from gemini" }] }
                        }]
                    }))
                },
            ),
        )
        .route(
            "/openai",
            post(
                |State(c): State<CapturedUpstream>, headers: HeaderMap, body: Bytes| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    c.requests.lock().unwrap().push(RecordedRequest {
                        kind: "openai".into(),
                        meta: auth,
                        body: body.to_vec(),
                    });
                    Json(json!({ "text": "hello from openai" }))
                },
            ),
        )
        .route(
            "/server",
            post(
                |State(c): State<CapturedUpstream>, headers: HeaderMap, body: Bytes| async move {
                    let lang = headers
                        .get("x-speech-language")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    c.requests.lock().unwrap().push(RecordedRequest {
                        kind: "server".into(),
                        meta: lang,
                        body: body.to_vec(),
                    });
                    (
                        StatusCode::OK,
                        Json(json!({ "text": "hello from custom server" })),
                    )
                },
            ),
        )
        .with_state(cap_clone);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), cap)
}

#[test]
fn embedded_ui_assets_contain_compiled_entry_and_css() {
    let keys: Vec<&str> = EMBEDDED_UI_ASSETS.iter().map(|(k, _)| *k).collect();
    assert!(keys.contains(&"ui/dist/index.js"));
    assert!(keys.contains(&"ui/dist/dictation.js"));
    assert!(keys.contains(&"ui/speech2text.css"));
    for (k, bytes) in EMBEDDED_UI_ASSETS {
        assert!(!bytes.is_empty(), "empty embedded asset {k}");
    }
}

#[test]
fn config_validation_and_secret_redaction() {
    let mut bad_dur = Speech2TextConfig {
        max_duration_secs: 2,
        ..Default::default()
    };
    assert!(bad_dur.validate().is_err());

    let mut bad_http = Speech2TextConfig {
        endpoint: Some("http://example.com/transcribe".into()),
        ..Default::default()
    };
    assert!(bad_http.validate().is_err());

    let mut bad_creds = Speech2TextConfig {
        endpoint: Some("https://user:pass@example.com/transcribe".into()),
        ..Default::default()
    };
    assert!(bad_creds.validate().is_err());

    let mut ok = Speech2TextConfig {
        endpoint: Some("http://127.0.0.1:9000/transcribe".into()),
        api_key: Some("secret-token-123".into()),
        ..Default::default()
    };
    assert!(ok.validate().is_ok());
    let dbg = format!("{ok:?}");
    assert!(!dbg.contains("secret-token-123"));
    assert!(dbg.contains("[REDACTED]"));

    let mut ctx = Context::default();
    Speech2Text::new(ok.clone())
        .unwrap()
        .register(&mut ctx)
        .unwrap();
    assert_eq!(
        ctx.extensions.get::<Speech2TextConfig>().as_deref(),
        Some(&ok)
    );
}

#[test]
fn load_from_path_reads_plugins_speech2text_and_top_level_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.speech2text]
enabled = true
provider = "openai"
language = "en-US"
model = "whisper-1"
max_duration_secs = 90
"#,
    )
    .unwrap();
    let cfg = Speech2TextConfig::load_from_path(Some(&cfg_path)).unwrap();
    assert_eq!(cfg.provider, TranscriptionProvider::Openai);
    assert_eq!(cfg.language, "en-US");
    assert_eq!(cfg.model.as_deref(), Some("whisper-1"));
    assert_eq!(cfg.max_duration_secs, 90);

    let fallback_path = dir.path().join("fallback.toml");
    std::fs::write(
        &fallback_path,
        r#"
[speech2text]
provider = "gemini"
continuous = false
interim_results = false
"#,
    )
    .unwrap();
    let fb = Speech2TextConfig::load_from_path(Some(&fallback_path)).unwrap();
    assert_eq!(fb.provider, TranscriptionProvider::Gemini);
    assert!(!fb.continuous);
    assert!(!fb.interim_results);
}

#[test]
fn audio_payload_validates_size_empty_and_mime() {
    assert!(matches!(
        AudioPayload::validate(Some("audio/webm"), Vec::new()),
        Err(TranscribeError::BadRequest(_))
    ));
    assert!(matches!(
        AudioPayload::validate(Some("audio/webm"), vec![0u8; MAX_AUDIO_BYTES + 1]),
        Err(TranscribeError::PayloadTooLarge(_))
    ));
    assert!(matches!(
        AudioPayload::validate(Some("text/plain"), vec![1, 2, 3]),
        Err(TranscribeError::UnsupportedMediaType(_))
    ));
    assert!(matches!(
        AudioPayload::validate(None, vec![1, 2, 3]),
        Err(TranscribeError::UnsupportedMediaType(_))
    ));
    assert!(matches!(
        AudioPayload::validate(Some("audio/x-custom-bad"), vec![1, 2, 3]),
        Err(TranscribeError::UnsupportedMediaType(_))
    ));
    let ok = AudioPayload::validate(Some("audio/webm; codecs=opus"), vec![1, 2, 3, 4]).unwrap();
    assert_eq!(ok.mime_type, "audio/webm");
    let mp4 = AudioPayload::validate(Some("audio/mp4"), vec![1, 2, 3]).unwrap();
    assert_eq!(mp4.mime_type, "audio/mp4");
}

#[tokio::test]
async fn oss_backend_routes_gemini_openai_and_server_and_respects_disabled() {
    let (base, cap) = spawn_mock_server().await;

    let svc = Speech2TextService::new(
        Speech2TextConfig {
            enabled: true,
            provider: TranscriptionProvider::Gemini,
            endpoint: Some(format!("{base}/gemini")),
            api_key: Some("gem-key".into()),
            language: "en-US".into(),
            ..Default::default()
        },
        Arc::new(OssTranscribeBackend),
    );
    let st = svc.status().await;
    assert!(st.enabled);
    assert_eq!(st.provider, "gemini");
    let res = svc
        .transcribe(Some("audio/webm"), vec![9, 8, 7])
        .await
        .unwrap();
    assert_eq!(res.text, "hello from gemini");

    svc.update_config(Speech2TextConfig {
        enabled: true,
        provider: TranscriptionProvider::Openai,
        endpoint: Some(format!("{base}/openai")),
        api_key: Some("oai-key".into()),
        language: "en".into(),
        ..Default::default()
    });
    let res = svc
        .transcribe(Some("audio/wav"), vec![1, 2, 3])
        .await
        .unwrap();
    assert_eq!(res.text, "hello from openai");

    svc.update_config(Speech2TextConfig {
        enabled: true,
        provider: TranscriptionProvider::Server,
        endpoint: Some(format!("{base}/server")),
        language: "fr-FR".into(),
        model: Some("custom-1".into()),
        ..Default::default()
    });
    let res = svc
        .transcribe(Some("audio/ogg"), vec![4, 5, 6])
        .await
        .unwrap();
    assert_eq!(res.text, "hello from custom server");

    svc.update_config(Speech2TextConfig {
        enabled: false,
        ..Default::default()
    });
    assert!(!svc.status().await.enabled);
    assert!(matches!(
        svc.transcribe(Some("audio/webm"), vec![1]).await,
        Err(TranscribeError::Disabled)
    ));

    let reqs = cap.requests.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].kind, "gemini");
    assert_eq!(reqs[0].meta, "gem-key");
    assert_eq!(reqs[1].kind, "openai");
    assert_eq!(reqs[1].meta, "Bearer oai-key");
    assert_eq!(reqs[2].kind, "server");
    assert_eq!(reqs[2].meta, "fr-FR");
    assert_eq!(reqs[2].body, vec![4, 5, 6]);
}

#[tokio::test]
async fn rpc_runtime_hello_and_hot_reload_update_effective_config() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let (cr, cw) = tokio::io::split(client_io);

    let rt = Speech2TextRuntime::default();
    let rt_check = rt.clone();
    let srv = tokio::spawn(async move { run_plugin_io(sr, sw, rt).await });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let timeout = Some(Duration::from_secs(5));

    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": CORE_PLUGIN_RPC_VERSION,
                "agent_id": "worker-s2t-test",
                "config": {
                    "enabled": true,
                    "provider": "web_speech",
                    "language": "ja-JP",
                    "max_duration_secs": 45
                },
                "group_configs": {}
            }),
            timeout,
            None,
        )
        .await
        .unwrap();
    assert!(rt_check.is_enabled());
    assert_eq!(rt_check.effective_config().language, "ja-JP");
    assert_eq!(rt_check.effective_config().max_duration_secs, 45);

    let out: Value = peer
        .call(
            METHOD_CONFIG_RELOAD,
            json!({
                "config": {
                    "enabled": false,
                    "provider": "auto",
                    "language": "en-US",
                    "max_duration_secs": 120
                },
                "group_configs": {}
            }),
            timeout,
            None,
        )
        .await
        .unwrap();
    assert_eq!(out["ok"], json!(true));
    assert!(!rt_check.is_enabled());
    assert_eq!(rt_check.effective_config().max_duration_secs, 120);

    let _ = peer
        .call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None)
        .await;
    peer.close();
    let _ = srv.await.unwrap();
}

#[test]
fn model_validation_config_controls_and_transcript_normalization() {
    assert!(validate_model_segment("gemini-2.5-flash").is_ok());
    assert!(validate_model_segment("models/gemini-2.5-flash-lite").is_ok());
    for bad in [
        "",
        "../secret",
        "gemini-2.5-flash?key=123",
        "bad/model",
        "bad#frag",
    ] {
        assert!(
            matches!(
                validate_model_segment(bad),
                Err(TranscribeError::BadRequest(_))
            ),
            "expected BadRequest for {bad}"
        );
    }

    let mut bad_model_cfg = Speech2TextConfig {
        model: Some("whisper-1\r\nInjected: bad".into()),
        ..Default::default()
    };
    assert!(bad_model_cfg.validate().is_err());

    let thought_resp = json!({
        "candidates": [{
            "content": {
                "parts": [
                    { "thought": true, "text": "internal reasoning" },
                    { "text": "actual transcript" }
                ]
            }
        }]
    });
    assert_eq!(
        extract_gemini_transcript(&thought_resp),
        "actual transcript"
    );

    let no_speech = json!({
        "candidates": [{
            "content": { "parts": [{ "text": "  [NO SPEECH]  " }] }
        }]
    });
    assert_eq!(extract_gemini_transcript(&no_speech), "");

    let huge = "a".repeat(MAX_TRANSCRIPT_CHARS + 500);
    assert_eq!(
        normalize_transcript(&huge).chars().count(),
        MAX_TRANSCRIPT_CHARS
    );
}

#[tokio::test]
async fn malformed_config_fails_closed_for_service_and_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let bad_path = dir.path().join("bad.toml");
    std::fs::write(&bad_path, "[plugins.speech2text\nnot valid toml = = =").unwrap();

    let svc = Speech2TextService::from_config_path(Some(&bad_path), Arc::new(OssTranscribeBackend));
    assert!(!svc.current_config().enabled);
    assert!(!svc.status().await.enabled);
    assert!(matches!(
        svc.transcribe(Some("audio/webm"), vec![1, 2, 3]).await,
        Err(TranscribeError::Disabled)
    ));

    let rt = Speech2TextRuntime::from_config_path(Some(&bad_path));
    assert!(!rt.is_enabled());
    assert!(!rt.effective_config().enabled);
}

#[tokio::test]
async fn service_enforces_rate_limit_and_concurrency_cap_and_openai_boundary_safety() {
    let (base, cap) = spawn_mock_server().await;
    let svc = Speech2TextService::new(
        Speech2TextConfig {
            enabled: true,
            provider: TranscriptionProvider::Openai,
            endpoint: Some(format!("{base}/openai")),
            api_key: Some("oai-key".into()),
            language: "en-US".into(),
            ..Default::default()
        },
        Arc::new(OssTranscribeBackend),
    );

    // Payload containing candidate boundary prefixes must still parse cleanly with a non-colliding boundary.
    let mut adversarial_bytes = Vec::new();
    for n in 0..32u64 {
        adversarial_bytes
            .extend_from_slice(format!("----ImpromptuS2TBoundary{n:08x}\r\n").as_bytes());
    }
    adversarial_bytes.extend_from_slice(&[1, 2, 3, 4]);
    let ok = svc
        .transcribe(Some("audio/webm"), adversarial_bytes.clone())
        .await
        .unwrap();
    assert_eq!(ok.text, "hello from openai");

    // Verify OpenAI multipart selected a boundary absent from adversarial_bytes and normalized BCP-47 language ("en-US" -> "en").
    {
        let reqs = cap.requests.lock().unwrap();
        let body_str = String::from_utf8_lossy(&reqs[0].body);
        let first_line = body_str.split("\r\n").next().unwrap_or("");
        let boundary = first_line
            .strip_prefix("--")
            .expect("multipart body must start with --<boundary>");
        assert!(
            boundary.starts_with("----ImpromptuS2TBoundary"),
            "unexpected multipart boundary: {boundary}"
        );
        assert!(
            !adversarial_bytes
                .windows(boundary.len())
                .any(|w| w == boundary.as_bytes()),
            "multipart boundary {boundary} collided with adversarial payload"
        );
        assert!(body_str.ends_with(&format!("--{boundary}--\r\n")));
        assert!(body_str.contains("name=\"language\"\r\n\r\nen\r\n"));
        assert!(!body_str.contains("name=\"language\"\r\n\r\nen-US\r\n"));
    }

    // Remaining 5 calls succeed up to MAX_TRANSCRIBES_PER_MINUTE (6), then 7th fails with RateLimited.
    for _ in 1..MAX_TRANSCRIBES_PER_MINUTE {
        svc.transcribe(Some("audio/webm"), vec![7, 8, 9])
            .await
            .unwrap();
    }
    let limited = svc.transcribe(Some("audio/webm"), vec![7, 8, 9]).await;
    assert!(
        matches!(limited, Err(TranscribeError::RateLimited(_))),
        "expected RateLimited after {MAX_TRANSCRIBES_PER_MINUTE} calls, got {limited:?}"
    );

    // Concurrency cap: slow backend holds MAX_CONCURRENT_TRANSCRIBES (2) permits, 3rd returns RateLimited.
    #[derive(Clone)]
    struct SlowBackend(tokio::sync::watch::Receiver<bool>, Arc<tokio::sync::Barrier>);
    #[async_trait::async_trait]
    impl impromptu_speech2text::TranscribeBackend for SlowBackend {
        async fn status(&self, cfg: &Speech2TextConfig) -> impromptu_speech2text::TranscribeStatus {
            OssTranscribeBackend.status(cfg).await
        }
        async fn transcribe(
            &self,
            _cfg: &Speech2TextConfig,
            _audio: AudioPayload,
        ) -> Result<impromptu_speech2text::TranscribeResponse, TranscribeError> {
            let mut rx = self.0.clone();
            self.1.wait().await;
            let _ = rx.wait_for(|v| *v).await;
            Ok(impromptu_speech2text::TranscribeResponse {
                text: "slow".into(),
                provider: "server".into(),
                model: None,
            })
        }
    }

    let (tx, rx) = tokio::sync::watch::channel(false);
    let barrier = Arc::new(tokio::sync::Barrier::new(MAX_CONCURRENT_TRANSCRIBES + 1));
    let slow_svc = Arc::new(Speech2TextService::new(
        Speech2TextConfig {
            enabled: true,
            ..Default::default()
        },
        Arc::new(SlowBackend(rx, Arc::clone(&barrier))),
    ));
    let mut handles = Vec::new();
    for _ in 0..MAX_CONCURRENT_TRANSCRIBES {
        let s = Arc::clone(&slow_svc);
        handles.push(tokio::spawn(async move {
            s.transcribe(Some("audio/webm"), vec![1]).await
        }));
    }
    barrier.wait().await;
    let third = slow_svc.transcribe(Some("audio/webm"), vec![1]).await;
    assert!(
        matches!(third, Err(TranscribeError::RateLimited(_))),
        "expected RateLimited on 3rd concurrent transcribe, got {third:?}"
    );
    let _ = tx.send(true);
    for h in handles {
        h.await.unwrap().unwrap();
    }
}
