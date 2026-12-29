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
    Speech2TextService, TranscribeError, TranscriptionProvider, MAX_AUDIO_BYTES,
    MAX_CONCURRENT_TRANSCRIBES, MAX_TRANSCRIBES_PER_MINUTE, MAX_TRANSCRIPT_CHARS,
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

fn locate_speech2text_pkg_root() -> std::path::PathBuf {
    if let Some(dir) = option_env!("CARGO_MANIFEST_DIR").map(std::path::PathBuf::from) {
        if dir.join("plugin.toml").is_file() {
            return dir;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent.join("plugin.toml").is_file() {
                return parent.to_path_buf();
            }
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let ws = std::env::var("TEST_WORKSPACE").unwrap_or_else(|_| "_main".into());
        let mut stack = vec![std::path::Path::new(&srcdir).join(ws)];
        while let Some(dir) = stack.pop() {
            let cand = dir.join("packages/speech2text");
            if cand.join("plugin.toml").is_file() {
                return cand;
            }
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for entry in rd.flatten() {
                    if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                        stack.push(entry.path());
                    }
                }
            }
        }
    }
    panic!("could not locate packages/speech2text package root");
}

#[test]
fn on_disk_ui_bundle_contains_manifest_compiled_entry_and_css() {
    let root = locate_speech2text_pkg_root();
    for rel in [
        "plugin.toml",
        "ui/dist/dictation.js",
        "ui/dist/index.js",
        "ui/dist/service.js",
        "ui/speech2text.css",
    ] {
        let bytes = std::fs::read(root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert!(!bytes.is_empty(), "empty speech2text bundle file {rel}");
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

#[test]
fn service_descriptor_schema_generation_and_validation() {
    use impromptu_speech2text::{
        speech2text_service_descriptor, speech2text_service_descriptor_commit_op,
        speech2text_service_descriptor_node, ServiceAuthMode, ServiceExposure,
        SPEECH_SERVICE_CAPABILITY, SPEECH_SERVICE_ID, SPEECH_SERVICE_SLUG,
    };

    let cfg = Speech2TextConfig {
        enabled: true,
        provider: TranscriptionProvider::Server,
        max_duration_secs: 90,
        api_key: Some("super-secret-must-not-leak".into()),
        ..Default::default()
    };

    let desc = speech2text_service_descriptor(
        "https://speech.example.com",
        &cfg,
        ServiceExposure::ClientAccessible,
        ServiceAuthMode::StoreTokenExchange,
    )
    .unwrap();
    assert_eq!(desc.slug, SPEECH_SERVICE_SLUG);
    assert_eq!(desc.capability, SPEECH_SERVICE_CAPABILITY);
    assert_eq!(desc.protocol, "https-json");
    assert_eq!(desc.endpoint_url, "https://speech.example.com/v1");
    assert_eq!(desc.health_url, "https://speech.example.com/healthz");
    assert_eq!(desc.audience, SPEECH_SERVICE_ID);
    assert_eq!(desc.exposure, ServiceExposure::ClientAccessible);
    assert_eq!(desc.auth_mode, ServiceAuthMode::StoreTokenExchange);
    assert_eq!(desc.required_scopes, vec!["speech:transcribe"]);
    assert!(desc.visibility_channels.is_empty());
    assert_eq!(desc.metadata["max_audio_bytes"], MAX_AUDIO_BYTES);
    assert_eq!(desc.metadata["max_duration_secs"], 90);

    let node = speech2text_service_descriptor_node(&desc).unwrap();
    assert_eq!(node["id"], SPEECH_SERVICE_ID);
    assert_eq!(node["tags"], json!(["service_descriptor"]));
    assert_eq!(node["body"]["endpoint_url"], "https://speech.example.com/v1");
    let serialized = serde_json::to_string(&node).unwrap();
    assert!(!serialized.contains("super-secret-must-not-leak"));

    let op = speech2text_service_descriptor_commit_op(&desc).unwrap();
    assert_eq!(op["PutNode"]["id"], SPEECH_SERVICE_ID);
    assert_eq!(op["PutNode"]["tags"], json!(["service_descriptor"]));

    // Trailing /v1 on base URL is normalized without doubling.
    let v1_desc = speech2text_service_descriptor(
        "http://127.0.0.1:7730/v1/",
        &cfg,
        ServiceExposure::AgentOnly,
        ServiceAuthMode::Bearer,
    )
    .unwrap();
    assert_eq!(v1_desc.protocol, "http-json");
    assert_eq!(v1_desc.endpoint_url, "http://127.0.0.1:7730/v1");
    assert_eq!(v1_desc.health_url, "http://127.0.0.1:7730/healthz");

    // Non-loopback http:// and embedded credentials are rejected fail-closed.
    assert!(speech2text_service_descriptor(
        "http://speech.example.com",
        &cfg,
        ServiceExposure::ClientAccessible,
        ServiceAuthMode::StoreTokenExchange,
    )
    .is_err());
    assert!(speech2text_service_descriptor(
        "https://user:pass@speech.example.com",
        &cfg,
        ServiceExposure::ClientAccessible,
        ServiceAuthMode::StoreTokenExchange,
    )
    .is_err());
}

#[tokio::test]
async fn capability_server_enforces_health_ready_auth_payload_bounds_and_cors() {
    use impromptu_speech2text::server::{
        constant_time_eq, parse_cli_args, validate_bind_addr, validate_cors_origin,
        validate_env_var_name, Speech2TextCliCommand, Speech2TextServer,
        Speech2TextServerConfig,
    };

    // Fail-closed CLI / config invariants: non-loopback bind without allow_remote, raw secret in
    // --auth-token-env, missing auth, and wildcard CORS are all rejected.
    assert!(validate_bind_addr("0.0.0.0:7730", false).is_err());
    assert!(validate_bind_addr("0.0.0.0:7730", true).is_ok());
    assert!(validate_bind_addr("127.0.0.1:7730", false).is_ok());
    assert!(validate_env_var_name("--auth-token-env", "sk-raw-secret-token").is_err());
    assert!(validate_env_var_name("--auth-token-env", "IMP_S2T_TEST_TOKEN").is_ok());
    assert!(validate_cors_origin("*").is_err());
    assert!(validate_cors_origin("https://ui.example.com/path").is_err());
    assert_eq!(
        validate_cors_origin("https://ui.example.com:8443/").unwrap(),
        "https://ui.example.com:8443"
    );
    assert!(parse_cli_args([
        "impromptu-speech2text".into(),
        "serve".into(),
    ])
    .is_err());
    assert!(parse_cli_args([
        "impromptu-speech2text".into(),
        "serve".into(),
        "--auth-token".into(),
        "raw-secret".into(),
    ])
    .is_err());
    assert!(matches!(
        parse_cli_args([
            "impromptu-speech2text".into(),
            "serve".into(),
            "--auth-token-env".into(),
            "IMP_S2T_TOKEN".into(),
        ])
        .unwrap(),
        Speech2TextCliCommand::Serve { .. }
    ));

    // Constant-time comparison check.
    assert!(constant_time_eq(b"tok-alpha-123", b"tok-alpha-123"));
    assert!(!constant_time_eq(b"tok-alpha-123", b"tok-alpha-124"));
    assert!(!constant_time_eq(b"tok-alpha-123", b"tok-alpha"));

    // Server refuses to build without auth.
    let disabled_svc = Speech2TextService::new(
        Speech2TextConfig {
            enabled: false,
            ..Default::default()
        },
        Arc::new(OssTranscribeBackend),
    );
    assert!(Speech2TextServer::builder(disabled_svc.clone())
        .bind_addr("127.0.0.1:0")
        .build()
        .is_err());

    // Disabled / unconfigured service reports 503 on /readyz and 200 on /healthz.
    let unready_srv = Speech2TextServer::builder(disabled_svc)
        .bind_addr("127.0.0.1:0")
        .auth_token("tok-unready-123")
        .build()
        .unwrap();
    let unready_listener = unready_srv.bind_listener().await.unwrap();
    let unready_handle = unready_srv.spawn(unready_listener).unwrap();
    let unready_base = unready_handle.base_url();
    let client = reqwest::Client::new();
    let hz = client.get(format!("{unready_base}/healthz")).send().await.unwrap();
    assert_eq!(hz.status(), reqwest::StatusCode::OK);
    let rz_off = client.get(format!("{unready_base}/readyz")).send().await.unwrap();
    assert_eq!(rz_off.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let rz_off_json: Value = rz_off.json().await.unwrap();
    assert_eq!(rz_off_json["ok"], false);
    unready_handle.shutdown().await.unwrap();

    // Ready service wired to mock upstream + env-var Bearer token + explicit CORS origin.
    let (mock_base, _cap) = spawn_mock_server().await;
    let env_name = "IMP_S2T_TEST_SERVER_TOKEN_7057";
    let secret_tok = "s2t-cap-secret-token-7057";
    std::env::set_var(env_name, secret_tok);
    let ready_svc = Speech2TextService::new(
        Speech2TextConfig {
            enabled: true,
            provider: TranscriptionProvider::Server,
            endpoint: Some(format!("{mock_base}/server")),
            language: "en-US".into(),
            ..Default::default()
        },
        Arc::new(OssTranscribeBackend),
    );
    let srv_cfg = Speech2TextServerConfig {
        bind_addr: "127.0.0.1:0".into(),
        allow_remote: false,
        auth_token_env: Some(env_name.into()),
        cors_origins: vec!["https://ui.example.com".into()],
        public_url: Some("https://speech.example.com".into()),
    };
    let srv_dbg = format!("{srv_cfg:?}");
    assert!(!srv_dbg.contains(secret_tok), "Debug leaked token: {srv_dbg}");
    assert!(srv_dbg.contains(env_name));

    let srv = Speech2TextServer::builder(ready_svc)
        .config(srv_cfg)
        .build()
        .unwrap();
    std::env::remove_var(env_name);
    let listener = srv.bind_listener().await.unwrap();
    let handle = srv.spawn(listener).unwrap();
    let base = handle.base_url();

    // /healthz and /readyz return 200 OK with no-store & nosniff headers.
    let hz_ok = client.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(hz_ok.status(), reqwest::StatusCode::OK);
    assert_eq!(hz_ok.headers().get("cache-control").unwrap(), "no-store");
    assert_eq!(hz_ok.headers().get("x-content-type-options").unwrap(), "nosniff");
    let rz_ok = client.get(format!("{base}/readyz")).send().await.unwrap();
    assert_eq!(rz_ok.status(), reqwest::StatusCode::OK);
    let rz_json: Value = rz_ok.json().await.unwrap();
    assert_eq!(rz_json["ok"], true);
    assert_eq!(rz_json["ready"], true);

    // Fail-closed 401 when unauthenticated, wrong token, or query-string token.
    assert_eq!(
        client
            .get(format!("{base}/v1/transcribe/status"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(format!("{base}/v1/transcribe"))
            .header("content-type", "audio/webm")
            .body(vec![1u8, 2, 3])
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(format!("{base}/v1/transcribe"))
            .header("authorization", "Bearer wrong-token")
            .header("content-type", "audio/webm")
            .body(vec![1u8, 2, 3])
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{base}/v1/transcribe/status?token={secret_tok}"))
            .header("authorization", format!("Bearer {secret_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    // Authenticated GET /v1/transcribe/status succeeds.
    let st = client
        .get(format!("{base}/v1/transcribe/status"))
        .header("authorization", format!("Bearer {secret_tok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(st.status(), reqwest::StatusCode::OK);
    let st_json: Value = st.json().await.unwrap();
    assert_eq!(st_json["enabled"], true);
    assert_eq!(st_json["max_bytes"], MAX_AUDIO_BYTES);

    // Fail-closed Content-Type (415) and oversized upload (413).
    assert_eq!(
        client
            .post(format!("{base}/v1/transcribe"))
            .header("authorization", format!("Bearer {secret_tok}"))
            .header("content-type", "text/plain")
            .body(vec![1u8, 2, 3])
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        client
            .post(format!("{base}/v1/transcribe"))
            .header("authorization", format!("Bearer {secret_tok}"))
            .header("content-type", "audio/webm")
            .body(vec![0u8; MAX_AUDIO_BYTES + 1])
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::PAYLOAD_TOO_LARGE
    );

    // Valid authenticated audio upload returns transcript.
    let ok_resp = client
        .post(format!("{base}/v1/transcribe"))
        .header("authorization", format!("Bearer {secret_tok}"))
        .header("content-type", "audio/webm;codecs=opus")
        .body(vec![9u8, 8, 7])
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);
    let ok_json: Value = ok_resp.json().await.unwrap();
    assert_eq!(ok_json["text"], "hello from custom server");
    assert_eq!(ok_json["provider"], "server");

    // Strict Bearer-only CORS: allowed origin passes preflight without credentials; unknown fails.
    let preflight_ok = client
        .request(reqwest::Method::OPTIONS, format!("{base}/v1/transcribe"))
        .header("origin", "https://ui.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight_ok.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(
        preflight_ok
            .headers()
            .get("access-control-allow-origin")
            .unwrap(),
        "https://ui.example.com"
    );
    assert!(preflight_ok
        .headers()
        .get("access-control-allow-credentials")
        .is_none());

    let preflight_bad = client
        .request(reqwest::Method::OPTIONS, format!("{base}/v1/transcribe"))
        .header("origin", "https://evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight_bad.status(), reqwest::StatusCode::FORBIDDEN);

    handle.shutdown().await.unwrap();
}
