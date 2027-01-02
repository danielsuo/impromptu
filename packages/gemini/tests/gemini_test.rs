//! Behavioral tests for `impromptu_gemini` (`impromptu-gemini`, `GeminiModel`, discovery & probing).

mod fake_gemini_server;

use agent_test_common::http::{LoopbackServer, Resp};
use agent_test_common::{env_lock, find_runfile, EnvRestore};
use impromptu_core::agent::{
    Message, Model, ModelCompleteParams, ModelCompleteResult, Part, StreamChunk, ToolCall,
    ToolResult, METHOD_MODEL_COMPLETE,
};
use impromptu_core::plugin::{
    EmitMsg, EventParams, HelloParams, HelloReply, ShutdownParams, ToolCallParams, ToolCallResult,
    CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_EMIT, METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
};
use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_gemini::{
    discover_gemini_models, load_gemini_config_from_path, GeminiConfig, GeminiError, GeminiModel,
    GeminiRuntime,
};
use impromptu_gemini::run_gemini_plugin_io_with_runtime as run_plugin_io;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::BufReader;

fn load_plugins_from_config(
    cfg_path: Option<&std::path::Path>,
) -> Result<Vec<impromptu_core::plugin::PluginSpec>, String> {
    use impromptu_core::pkg::runtime::{
        lookup_config_value, parse_config_str, reject_legacy_plugin_config_keys, ConfigFormat,
    };
    use impromptu_core::plugin::{
        is_spec_enabled_in_config, merge_scoped_plugin_config_stripping_enabled,
        parse_plugin_manifest_str, resolve_spec_group_configs, HostContext, PluginManifest,
        PluginsConfig,
    };
    let Some(cfg) = cfg_path.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let raw = std::fs::read_to_string(cfg)
        .map_err(|e| format!("failed to read {}: {e}", cfg.display()))?;
    let root_val = if raw.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        let fmt = ConfigFormat::from_path(cfg);
        parse_config_str(Some(fmt.as_str()), &raw)
            .map_err(|e| format!("{}: {e}", cfg.display()))?
    };
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        reject_legacy_plugin_config_keys(obj, Some(cfg))?;
    }
    let section: PluginsConfig = match lookup_config_value(&root_val, "plugins") {
        None => PluginsConfig::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] in {}: {e}", cfg.display()))?,
    };
    let policies = section.parse_policies()?;
    let cfg_dir = cfg.parent();
    let host = HostContext {
        config_path: Some(cfg.to_path_buf()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for raw_path in &section.paths {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = std::path::PathBuf::from(trimmed);
        let entry = match cfg_dir {
            Some(base) if p.is_relative() => base.join(p),
            _ => p,
        };
        let (root_dir, manifest_path) = if entry.is_dir() {
            (entry.clone(), entry.join("plugin.toml"))
        } else {
            let dir = entry.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
            (dir, entry)
        };
        let manifest_raw = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
        let fallback = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin");
        let parsed_manifest: PluginManifest =
            impromptu_core::pkg::runtime::parse_toml_str(&manifest_raw)?;
        let policy_key = parsed_manifest.name.as_deref().unwrap_or(fallback);
        let (mut spec, _) = parse_plugin_manifest_str(
            fallback,
            &root_dir,
            &manifest_raw,
            policies.get(policy_key),
        )?;
        if !spec.is_agent_oop_eligible() {
            continue;
        }
        spec.host = host.clone();
        let scope = spec.effective_scope();
        let mut merged = if scope.eq_ignore_ascii_case("store") {
            Value::Null
        } else {
            root_obj.and_then(|r| r.get(&spec.name)).cloned().unwrap_or(Value::Null)
        };
        merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            root_obj,
            scope,
            &spec.name,
            host.role.as_deref(),
            None,
        );
        spec.config = merged;
        spec.group_configs = resolve_spec_group_configs(
            &spec,
            root_obj,
            host.role.as_deref(),
            None,
            &std::collections::BTreeMap::new(),
        )?;
        spec.group_config_error = None;
        if !is_spec_enabled_in_config(&spec, root_obj, None, None) {
            continue;
        }
        if !seen.insert(spec.name.clone()) {
            return Err(format!("duplicate plugin name '{}'", spec.name));
        }
        out.push(spec);
    }
    Ok(out)
}

/// Async/OOP event-poll deadline covering the 15s plugin `handshake_timeout_ms`
/// plus a 5s margin for lazy store open, refresh, and event writes under contended I/O.
const ASYNC_EVENT_POLL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

fn observed_event_summary(
    evs: &[impromptu_core::state::StoreEvent],
) -> Vec<(u64, &str, Option<u64>)> {
    evs.iter().map(|e| (e.seq, e.kind.as_str(), e.payload["request_seq"].as_u64())).collect()
}

fn find_models_bin() -> PathBuf {
    let raw = option_env!("CARGO_BIN_EXE_impromptu-gemini")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .unwrap_or_else(|| find_runfile("impromptu-gemini"));
    if raw.is_absolute() {
        raw
    } else {
        std::env::current_dir().unwrap().join(raw)
    }
}

fn jr(status: u16, body: &str) -> Resp {
    Resp::raw(status, "application/json", body)
}

#[tokio::test] // allow_core_test
async fn gemini_unary_and_sse_streaming_with_thinking_and_tools() {
    let unary_json = json!({
        "candidates": [{
            "finishReason": "STOP",
            "content": {
                "parts": [
                    {"text": "Plan step", "thought": true},
                    {"text": "Final answer"},
                    {"functionCall": {"id": "call_1", "name": "read_file", "args": {"path": "README.md"}}, "thoughtSignature": "sig-fc"}
                ]
            }
        }],
        "usageMetadata": {
            "promptTokenCount": 14,
            "toolUsePromptTokenCount": 5,
            "candidatesTokenCount": 9,
            "thoughtsTokenCount": 4,
            "cachedContentTokenCount": 2
        }
    })
    .to_string();
    let srv_unary = LoopbackServer::start(vec![jr(200, &unary_json)]).await;
    let cfg_unary = GeminiConfig {
        default_model: Some("gemini-2.5-flash".into()),
        base_url: Some(srv_unary.base_url.clone()),
        api_key: Some("AIzaTestSecretKey1234567890".into()),
        stream: Some(false),
        max_tokens: Some(512),
        temperature: Some(0.2),
        thinking_budget: Some(1024),
        thinking_level: Some("MEDIUM".into()),
        include_thoughts: Some(true),
        google_search: true,
        url_context: true,
        ..Default::default()
    };
    let model = GeminiModel::new(cfg_unary).unwrap();
    let sys =
        Message { role: "system".into(), content: "You are concise.".into(), ..Default::default() };
    let mut user = Message::user("Read README");
    user.parts = vec![
        Part::Text { text: "Read README".into() },
        Part::InlineData { mime_type: "image/png".into(), data_base64: "AAAA".into() },
    ];
    let prev = Message {
        role: "model".into(),
        calls: vec![ToolCall {
            id: "c0".into(),
            name: "glob".into(),
            args: json!({"pattern": "*.md"}),
            signature: Some("sig-prev".into()),
        }],
        ..Default::default()
    };
    let mut tres = Message::user("");
    tres.results = vec![ToolResult {
        id: "c0".into(),
        name: "glob".into(),
        output: Ok("README.md".into()),
        parts: vec![],
    }];
    let tools = vec![json!({
        "name": "read_file",
        "description": "Read a file",
        "parameters": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "additionalProperties": false,
            "type": "object",
            "properties": {
                "path": {"type": ["string", "null"]},
                "mode": {"anyOf": [{"type": "string"}, {"type": "null"}], "enum": ["text", null]}
            }
        }
    })];
    let mut chunks = Vec::new();
    let rep =
        model.complete(&[sys, user, prev, tres], &tools, &mut |c| chunks.push(c)).await.unwrap();
    assert_eq!(rep.thought, "Plan step");
    assert_eq!(rep.text, "Final answer");
    assert_eq!(rep.calls.len(), 1);
    assert_eq!(rep.calls[0].name, "read_file");
    assert_eq!(rep.calls[0].signature.as_deref(), Some("sig-fc"));
    let mu = |k: &str| rep.meta.get(k).and_then(Value::as_u64).unwrap_or(0);
    assert_eq!(
        (
            mu("tokens_in"),
            mu("tokens_out"),
            mu("tokens_thought"),
            mu("tokens_cached"),
            mu("tokens_tool_use")
        ),
        (19, 9, 4, 2, 5)
    );
    assert!(rep.meta.get("cost_usd").and_then(Value::as_f64).is_some_and(|c| c > 0.0));
    assert!(chunks.iter().any(|c| matches!(c, StreamChunk::Thought(t) if t == "Plan step")));
    assert!(chunks.iter().any(|c| matches!(c, StreamChunk::Text(t) if t == "Final answer")));

    let rec = &srv_unary.recorded()[0];
    assert_eq!(rec.path, "/v1beta/models/gemini-2.5-flash:generateContent");
    assert_eq!(
        rec.headers.get("x-goog-api-key").map(String::as_str),
        Some("AIzaTestSecretKey1234567890")
    );
    assert_eq!(rec.body["systemInstruction"]["parts"][0]["text"], json!("You are concise."));
    assert_eq!(rec.body["generationConfig"]["thinkingConfig"]["thinkingBudget"], json!(1024));
    assert_eq!(rec.body["generationConfig"]["thinkingConfig"]["thinkingLevel"], json!("MEDIUM"));
    assert_eq!(rec.body["generationConfig"]["thinkingConfig"]["includeThoughts"], json!(true));
    assert_eq!(rec.body["tools"][1], json!({"googleSearch": {}}));
    assert_eq!(rec.body["tools"][2], json!({"urlContext": {}}));
    let props = &rec.body["tools"][0]["functionDeclarations"][0]["parameters"]["properties"];
    assert_eq!(props["path"], json!({"type": "string"}));
    assert_eq!(props["mode"], json!({"type": "string", "enum": ["text"]}));

    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Think\",\"thought\":true}]}}]}\n\n",
        "data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[{\"text\":\"Hello\"},{\"text\":\" world\"}]}}],\"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":3,\"thoughtsTokenCount\":1}}\n\n",
        "data: [DONE]\n\n"
    );
    let srv_sse = LoopbackServer::start(vec![Resp::sse(sse)]).await;
    let cfg_sse = GeminiConfig {
        base_url: Some(format!("{}/v1alpha", srv_sse.base_url)),
        api_key: Some("k-sse".into()),
        stream: Some(true),
        ..Default::default()
    };
    let model_sse = GeminiModel::new(cfg_sse).unwrap();
    let mut sse_chunks = Vec::new();
    let rep_sse = model_sse
        .complete_model("gemini/gemini-2.5-pro", &[Message::user("hi")], &[], &mut |c| {
            sse_chunks.push(c)
        })
        .await
        .unwrap();
    assert_eq!(rep_sse.thought, "Think");
    assert_eq!(rep_sse.text, "Hello world");
    assert!(rep_sse.ttft_ms.is_some());
    assert_eq!(
        srv_sse.recorded()[0].path,
        "/v1alpha/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
}

#[test] // allow_core_test
fn gemini_auth_env_fallback_config_merge_and_error_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[models.gemini]
base_url = "https://example.com"
api_key = "test-models-gemini-key"
max_tokens = 2048

[gemini]
default_model = "gemini-2.5-flash"
thinking_budget = 512
"#,
    )
    .unwrap();
    let loaded = load_gemini_config_from_path(Some(&cfg_path)).unwrap();
    assert_eq!(loaded.effective_default_model().as_deref(), Some("gemini/gemini-2.5-flash"));
    assert_eq!(loaded.base_url.as_deref(), Some("https://example.com"));
    assert_eq!(loaded.max_tokens, Some(2048));
    assert_eq!(loaded.thinking_budget, Some(512));

    let bad_url =
        GeminiConfig { base_url: Some("http://remote.example.com".into()), ..Default::default() };
    assert!(matches!(GeminiModel::new(bad_url), Err(GeminiError::InsecureTransport(_))));

    let rt = tokio::runtime::Runtime::new().unwrap();
    let secret_body = format!("invalid key AIza{}", "VerySecretKey987654321000000000000000");
    let srv = rt.block_on(LoopbackServer::start(vec![jr(401, &secret_body)]));
    {
        let _g = env_lock();
        let _e1 = EnvRestore::capture("GEMINI_API_KEY");
        let _e2 = EnvRestore::capture("GOOGLE_API_KEY");
        std::env::remove_var("GEMINI_API_KEY");
        std::env::set_var("GOOGLE_API_KEY", "test-google-fallback-key");
        let m = GeminiModel::new(GeminiConfig {
            default_model: Some("gemini-2.5-flash".into()),
            base_url: Some(srv.base_url.clone()),
            stream: Some(false),
            ..Default::default()
        })
        .unwrap();
        let err = rt.block_on(m.complete(&[Message::user("hi")], &[], &mut |_| {})).unwrap_err();
        assert!(err.contains("HTTP 401"));
        assert!(!err.contains("VerySecretKey"));
    }
    assert_eq!(
        srv.recorded()[0].headers.get("x-goog-api-key").map(String::as_str),
        Some("test-google-fallback-key")
    );
}

#[tokio::test] // allow_core_test
async fn gemini_catalog_discovery_probe_and_plugin_tool() {
    let page1 = json!({
        "models": [
            {
                "name": "models/gemini-2.5-flash",
                "displayName": "Gemini 2.5 Flash",
                "supportedGenerationMethods": ["generateContent", "countTokens"],
                "inputTokenLimit": 1000000,
                "outputTokenLimit": 65536,
                "thinking": true
            },
            {
                "name": "models/text-embedding-004",
                "supportedGenerationMethods": ["embedContent"]
            }
        ],
        "nextPageToken": "p2"
    })
    .to_string();
    let page2 = json!({
        "models": [
            {
                "name": "models/gemini-2.5-pro",
                "displayName": "Gemini 2.5 Pro",
                "supportedGenerationMethods": ["generateContent"]
            },
            {
                "name": "models/gemini-retired",
                "supportedGenerationMethods": ["generateContent"]
            }
        ]
    })
    .to_string();
    let srv = LoopbackServer::start(vec![jr(200, &page1), jr(200, &page2)]).await;
    let cfg = GeminiConfig {
        default_model: Some("gemini-2.5-flash".into()),
        base_url: Some(srv.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        ..Default::default()
    };
    let report = discover_gemini_models(&cfg).await.unwrap();
    assert_eq!(report.models.len(), 3);
    let by_id: std::collections::BTreeMap<_, _> =
        report.models.iter().map(|m| (m.bare_id.as_str(), m)).collect();
    assert_eq!(by_id["gemini-2.5-flash"].id, "gemini/gemini-2.5-flash");
    assert!(by_id["gemini-2.5-flash"].thinking_supported);

    // NDJSON plugin protocol: ToolCall(gemini_discover) + ModelComplete streaming + _plugin_usage.
    let srv_tool = LoopbackServer::start(vec![
        jr(200, &page2),
        Resp::sse(concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"stream-\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[{\"text\":\"done\"}]}}],\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":2}}\n\n",
            "data: [DONE]\n\n"
        )),
        Resp::sse(concat!(
            "data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[{\"text\":\"bare-ok\",\"thoughtSignature\":\"c2lnLWdlbQ==\"}]}}]}\n\n",
            "data: [DONE]\n\n"
        )),
    ])
    .await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_c = seen.clone();
    let rt_cfg = GeminiConfig {
        default_model: Some("gemini-2.5-pro".into()),
        base_url: Some(srv_tool.base_url.clone()),
        allow_unauthenticated: true,
        ..Default::default()
    };
    let runtime = GeminiRuntime::from_config(rt_cfg).with_store_sink(Arc::new(move |models| {
        let mut g = seen_c.lock().unwrap();
        g.extend(models.iter().map(|m| m.id.clone()));
        Ok(models.len())
    }));

    let (w, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let io_task = tokio::spawn(run_plugin_io(server_in, server_out, runtime));

    let got_emit = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let got_emit_c = got_emit.clone();
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let got_emit_c = got_emit_c.clone();
            async move {
                if msg.kind == "gemini.discovered" {
                    got_emit_c.store(true, std::sync::atomic::Ordering::Release);
                }
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(client_out), w, host_reg);

    let reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test".into(),
                runtime_id: 1,
                granted: vec!["models".into(), "tools".into(), "events.emit".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(reg.models.iter().any(|m| m.name == "gemini"));

    let tc_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "gemini_discover".into(),
                args: json!({"write_store": true}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(got_emit.load(std::sync::atomic::Ordering::Acquire));
    let parsed: Value = serde_json::from_str(tc_res.text.as_deref().unwrap()).unwrap();
    assert_eq!(parsed["count"], json!(2));
    assert_eq!(parsed["persisted"], json!(2));
    assert_eq!(seen.lock().unwrap().len(), 2);

    let streamed = Arc::new(std::sync::Mutex::new(String::new()));
    let streamed_c = streamed.clone();
    let mc_res: ModelCompleteResult = peer
        .stream_typed(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini/gemini-2.5-pro".into(),
                messages: vec![Message::user("hi")],
                tool_specs: Vec::new(),
                stream: true,
                effort: None,
            },
            None,
            None,
            move |chunk: StreamChunk| {
                if let StreamChunk::Text(t) = chunk {
                    streamed_c.lock().unwrap().push_str(&t);
                }
                Ok(())
            },
        )
        .await
        .unwrap();
    assert_eq!(*streamed.lock().unwrap(), "stream-done");
    assert_eq!(mc_res.reply.text, "stream-done");
    assert!(mc_res.reply.meta.contains_key("catalog_delta"));
    assert_eq!(
        mc_res.reply.meta.get("canonical_model"),
        Some(&json!("gemini/gemini-2.5-pro"))
    );

    // Bare model slugs also return a provider-qualified canonical_model matching
    // build_generate_payload's signature domain (without adding a bare meta["model"]).
    let bare_res: ModelCompleteResult = peer
        .stream_typed(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini-2.5-pro".into(),
                messages: vec![Message::user("hi again")],
                tool_specs: Vec::new(),
                stream: true,
                effort: None,
            },
            None,
            None,
            |_: StreamChunk| Ok(()),
        )
        .await
        .unwrap();
    assert_eq!(bare_res.reply.text, "bare-ok");
    assert_eq!(bare_res.reply.meta.get("model"), None);
    let bare_canon = bare_res
        .reply
        .meta
        .get("canonical_model")
        .and_then(Value::as_str)
        .expect("canonical_model stamped for bare slug");
    assert_eq!(bare_canon, "gemini/gemini-2.5-pro");
    let roundtrip = impromptu_gemini::wire::build_gemini_request_body(
        &[
            Message::user("hi again"),
            Message {
                role: "model".into(),
                content: bare_res.reply.text,
                signature: bare_res.reply.signature,
                model: Some(bare_canon.to_string()),
                ..Default::default()
            },
            Message::user("next"),
        ],
        &[],
        &impromptu_gemini::wire::GeminiRequestOpts {
            target_model: impromptu_gemini::canonical_provider_model_id(
                "gemini",
                None,
                "gemini-2.5-pro",
            )
            .as_deref(),
            ..Default::default()
        },
    );
    assert_eq!(
        roundtrip["contents"][1]["parts"][0]["thoughtSignature"],
        json!("c2lnLWdlbQ==")
    );

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    io_task.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn gemini_usage_cost_and_429_quota_metadata_hooks() {
    use impromptu_gemini::{GeminiModelPricing, GeminiUsageEvent};
    let ok_with_hdrs = Resp::raw(
        200,
        "application/json\r\nx-ratelimit-limit-tokens: 10000\r\nx-ratelimit-remaining-tokens: 6000\r\nx-ratelimit-reset-tokens: 1m\r\nx-ratelimit-bucket: tpm-paid",
        json!({
            "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": "ok"}]}}],
            "usageMetadata": {
                "promptTokenCount": 1000,
                "candidatesTokenCount": 500,
                "thoughtsTokenCount": 100,
                "cachedContentTokenCount": 200
            }
        })
        .to_string(),
    );
    let err_429 = Resp::raw(
        429,
        "application/json\r\nretry-after: 12",
        json!({
            "error": {
                "code": 429,
                "status": "RESOURCE_EXHAUSTED",
                "details": [
                    {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "30s"},
                    {"@type": "type.googleapis.com/google.rpc.QuotaFailure", "violations": [
                        {"quotaId": "GenerateRequestsPerMinutePerProject", "quotaMetric": "requests"}
                    ]}
                ]
            }
        })
        .to_string(),
    );
    let srv = LoopbackServer::start(vec![ok_with_hdrs, err_429.clone()]).await;
    let events = Arc::new(std::sync::Mutex::new(Vec::<GeminiUsageEvent>::new()));
    let events_c = events.clone();
    let mut pricing = std::collections::BTreeMap::new();
    pricing.insert(
        "custom-gem".into(),
        GeminiModelPricing {
            input_per_1m: 2.0,
            cached_input_per_1m: Some(0.5),
            output_per_1m: 4.0,
        },
    );
    let model = GeminiModel::new(GeminiConfig {
        base_url: Some(srv.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        tier: Some("paid".into()),
        pricing,
        ..Default::default()
    })
    .unwrap()
    .with_usage_sink(Arc::new(move |ev| {
        let events_c = events_c.clone();
        Box::pin(async move {
            events_c.lock().unwrap().push(ev);
            Ok(())
        })
    }));

    let rep = model
        .complete_model("gemini/custom-gem", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .unwrap();
    // (800*2.0 + 200*0.5 + 600*4.0) / 1e6 = 0.0041
    let cost = rep.meta.get("cost_usd").and_then(Value::as_f64).unwrap();
    assert!((cost - 0.0041).abs() < 1e-9, "cost={cost}");

    let err = model
        .complete_model("gemini/custom-gem", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, GeminiError::HttpStatus { status: 429, .. }));

    {
        let evs = events.lock().unwrap();
        assert_eq!(evs.len(), 2);
        let q0 = evs[0].quota.as_ref().unwrap();
        assert_eq!(q0.bucket_id, "tpm-paid");
        assert_eq!(q0.capacity_unit.as_deref(), Some("tokens"));
        assert_eq!(q0.remaining_fraction, Some(0.6));
        assert_eq!(q0.reset_after_ms, Some(60_000));

        assert!(evs[1].is_429);
        let q1 = evs[1].quota.as_ref().unwrap();
        assert_eq!(q1.bucket_id, "GenerateRequestsPerMinutePerProject");
        assert_eq!(q1.remaining_fraction, Some(0.0));
        assert_eq!(q1.reset_after_ms, Some(30_000));
    }

    // Free tier sets cost_usd = Some(0.0).
    let srv_free = LoopbackServer::start(vec![jr(
        200,
        &json!({
            "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": "ok"}]}}],
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 50}
        })
        .to_string(),
    )])
    .await;
    let free_cfg = GeminiConfig {
        base_url: Some(srv_free.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        tier: Some("free".into()),
        ..Default::default()
    };
    let free_rep = GeminiModel::new(free_cfg)
        .unwrap()
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .unwrap();
    assert_eq!(free_rep.meta.get("cost_usd").and_then(Value::as_f64), Some(0.0));
}

#[tokio::test] // allow_core_test
async fn gemini_config_redacts_debug_serialize_and_blocks_path_injection() {
    let mut hdrs = std::collections::BTreeMap::new();
    hdrs.insert("authorization".into(), "Bearer super-secret-hdr-value".into());
    let cfg = GeminiConfig {
        default_model: Some("gemini-2.5-flash".into()),
        api_key: Some("super-secret-api-key-value".into()),
        headers: hdrs,
        allow_unauthenticated: true,
        ..Default::default()
    };
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains("super-secret-api-key-value"), "leaked api_key in Debug: {dbg}");
    assert!(!dbg.contains("super-secret-hdr-value"), "leaked header in Debug: {dbg}");
    let ser = serde_json::to_string(&cfg).unwrap();
    assert!(!ser.contains("super-secret-api-key-value"), "leaked api_key in Serialize: {ser}");

    let model = GeminiModel::new(cfg.clone()).unwrap();
    let mdbg = format!("{model:?}");
    assert!(!mdbg.contains("super-secret-api-key-value"), "leaked api_key in Model Debug: {mdbg}");

    let srv = LoopbackServer::start(vec![]).await;
    let inj_cfg = GeminiConfig {
        base_url: Some(srv.base_url.clone()),
        allow_unauthenticated: true,
        ..Default::default()
    };
    let err = GeminiModel::new(inj_cfg)
        .unwrap()
        .complete_model("../../etc/passwd?foo=bar", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, GeminiError::InvalidModelSpec(_)), "unexpected err: {err}");
    assert!(srv.recorded().is_empty(), "path injection should not send HTTP request");
}

#[tokio::test] // allow_core_test
async fn gemini_store_event_kind_refresh_probe_seq_dedup_and_longest_prefix_pricing() {
    use impromptu_gemini::{GeminiModelPricing, GeminiUsageEvent};
    let catalog = json!({
        "models": [{
            "name": "models/gemini-2.5-flash-lite-001",
            "displayName": "Flash Lite",
            "supportedGenerationMethods": ["generateContent"]
        }]
    })
    .to_string();
    let probe_ok = json!({
        "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": "ok"}]}}],
        "usageMetadata": {"promptTokenCount": 1_000_000, "candidatesTokenCount": 0}
    })
    .to_string();
    let srv = LoopbackServer::start(vec![jr(200, &probe_ok)]).await;
    let discovered_counts = Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
    let dc_c = discovered_counts.clone();
    let usage_events = Arc::new(std::sync::Mutex::new(Vec::<GeminiUsageEvent>::new()));
    let ue_c = usage_events.clone();
    let mut pricing = std::collections::BTreeMap::new();
    pricing.insert(
        "gemini-2.5-flash".into(),
        GeminiModelPricing { input_per_1m: 10.0, cached_input_per_1m: None, output_per_1m: 10.0 },
    );
    pricing.insert(
        "gemini-2.5-flash-lite".into(),
        GeminiModelPricing { input_per_1m: 1.0, cached_input_per_1m: None, output_per_1m: 1.0 },
    );
    let cfg = GeminiConfig {
        base_url: Some(srv.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        pricing,
        ..Default::default()
    };

    // Verify longest-prefix pricing matches "gemini-2.5-flash-lite" ($1.0) over "gemini-2.5-flash" ($10.0).
    let model = GeminiModel::new(cfg.clone()).unwrap();
    let rep = model
        .complete_model(
            "gemini/gemini-2.5-flash-lite-001",
            &[Message::user("hi")],
            &[],
            &mut |_| {},
        )
        .await
        .unwrap();
    let cost = rep.meta.get("cost_usd").and_then(Value::as_f64);
    assert!((cost.unwrap() - 1.0).abs() < 1e-6, "got {cost:?}");

    // core::rpc store.event tests (seq dedup + models.refresh; models.probe ignored).
    let srv_ev = LoopbackServer::start(vec![jr(200, &catalog)]).await;
    let cfg_ev = GeminiConfig {
        base_url: Some(srv_ev.base_url.clone()),
        allow_unauthenticated: true,
        ..Default::default()
    };
    let runtime = GeminiRuntime::from_config(cfg_ev)
        .with_store_sink(Arc::new(move |models| {
            dc_c.lock().unwrap().push(models.len());
            Ok(models.len())
        }))
        .with_usage_sink(Arc::new(move |ev| {
            let ue_c = ue_c.clone();
            Box::pin(async move {
                ue_c.lock().unwrap().push(ev);
                Ok(())
            })
        }));

    let (w, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let io_task = tokio::spawn(run_plugin_io(server_in, server_out, runtime));

    let saw = Arc::new(std::sync::Mutex::new((false, false)));
    let saw_c = saw.clone();
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let saw_c = saw_c.clone();
            async move {
                let mut g = saw_c.lock().unwrap();
                if msg.kind == "gemini.discovered" {
                    g.0 = true;
                } else if msg.kind == "gemini.usage" {
                    g.1 = true;
                }
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(client_out), w, host_reg);

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test".into(),
                runtime_id: 1,
                granted: vec!["events.observe".into(), "events.emit".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let ev1 = serde_json::to_value(EventParams {
        kind: "store.event".into(),
        turn: 1,
        payload: json!({"seq": 1, "kind": "models.refresh", "target": "gemini"}),
        state: None,
        ..Default::default()
    })
    .unwrap();
    peer.notify(METHOD_EVENT_OBSERVE, ev1.clone()).await.unwrap();
    peer.notify(METHOD_EVENT_OBSERVE, ev1).await.unwrap();
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: "store.event".into(),
            turn: 2,
            payload: json!({"seq": 2, "kind": "models.probe", "target": "gemini/gemini-2.5-flash"}),
            state: None,
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();

    let deadline = tokio::time::Instant::now() + ASYNC_EVENT_POLL_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        let done = {
            let g = saw.lock().unwrap();
            assert!(!g.1, "models.probe must not emit gemini.usage");
            g.0
        };
        if done {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(*saw.lock().unwrap(), (true, false));
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    io_task.await.unwrap().unwrap();

    assert_eq!(*discovered_counts.lock().unwrap(), vec![1]);
    assert!(usage_events.lock().unwrap().is_empty());
}

#[tokio::test] // allow_core_test
async fn gemini_plugin_toml_exec_plugins_e2e_and_cancel() {
    let srv = LoopbackServer::start(vec![
        jr(
            200,
            &json!({
                "models": [{"name": "models/gemini-2.5-flash", "supportedGenerationMethods": ["generateContent"]}]
            })
            .to_string(),
        ),
        Resp::sse(concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"oop-\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[{\"text\":\"ok\"}]}}],\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":2}}\n\n",
            "data: [DONE]\n\n"
        )),
    ])
    .await;

    let dir = tempfile::tempdir().unwrap();
    let pdir = dir.path().join("gemini_plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let bin = find_models_bin();
    let manifest_raw = include_str!("../plugin.toml").replace(
        "cmd = [\"impromptu-gemini\"]",
        &format!("cmd = [{:?}]", bin.display().to_string()),
    );
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();

    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [{:?}]\n\n[plugins.gemini]\nenabled = true\nallow = [\"models\", \"tools\", \"events.observe\", \"events.emit\"]\nemit_allow = [\"catalog.delta\", \"gemini.discovered\", \"gemini.usage\"]\n\n[gemini]\nbase_url = {:?}\nallow_unauthenticated = true\nstream = true\n",
            pdir.display().to_string(),
            srv.base_url
        ),
    )
    .unwrap();

    let specs = load_plugins_from_config(Some(&cfg)).unwrap();
    assert_eq!(specs.len(), 1, "expected exactly one enabled gemini spec");
    let spec = &specs[0];
    let mut child = tokio::process::Command::new(&spec.cmd[0])
        .args(&spec.cmd[1..])
        .env("IMP_CONFIG_PATH", &cfg)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-gemini");
    let oop_peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let hello: HelloReply = oop_peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "oop-test".into(),
                runtime_id: 0,
                granted: spec.allowed.as_strings(),
                host: spec.host.clone(),
                config: spec.config.clone(),
                group_configs: spec.group_configs.clone(),
                auth_token: None,
            },
            Some(std::time::Duration::from_secs(30)),
            None,
        )
        .await
        .expect("plugin/hello");
    assert_eq!(hello.models, vec![impromptu_gemini::gemini_model_decl()]);
    assert!(hello.tools.iter().any(|t| t.name == "gemini_discover"));

    // 1) gemini_discover tool over OOP NDJSON
    let tool_out: ToolCallResult = oop_peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "gemini_discover".into(),
                args: json!({"write_store": false}),
                turn: 0,
            },
            Some(std::time::Duration::from_secs(30)),
            None,
        )
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(tool_out.text.as_deref().unwrap()).unwrap();
    assert_eq!(parsed["count"], json!(1));

    // 2) OOP model/complete streaming completion
    let mut chunks = Vec::new();
    let rep = oop_peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini/gemini-2.5-flash".into(),
                messages: vec![Message::user("hi")],
                tool_specs: Vec::new(),
                stream: true,
                effort: None,
            },
            Some(std::time::Duration::from_secs(30)),
            None,
            |c| {
                chunks.push(c);
                Ok(())
            },
        )
        .await
        .unwrap()
        .reply;
    assert_eq!(rep.text, "oop-ok");
    assert!(!chunks.is_empty());
    oop_peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams::default()).unwrap(),
        )
        .await
        .unwrap();
    oop_peer.close();
    assert!(child.wait().await.unwrap().success());

    // 3) Cancel frame aborts in-flight ModelComplete promptly
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stall_addr = listener.local_addr().unwrap();
    let _stall_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            held.push(sock);
        }
    });
    let slow_rt = GeminiRuntime::from_config(GeminiConfig {
        base_url: Some(format!("http://{stall_addr}")),
        allow_unauthenticated: true,
        timeout_secs: Some(30),
        ..Default::default()
    });
    let (w, server_in) = tokio::io::duplex(16 * 1024);
    let (server_out, client_out) = tokio::io::duplex(16 * 1024);
    let io_task = tokio::spawn(run_plugin_io(server_in, server_out, slow_rt));
    let peer = RpcPeer::spawn(BufReader::new(client_out), w, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "c".into(),
                runtime_id: 1,
                granted: vec!["models".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let tok = tokio_util::sync::CancellationToken::new();
    let tok_c = tok.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        tok_c.cancel();
    });
    let err = peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini/gemini-2.5-flash".into(),
                messages: vec![Message::user("hi")],
                tool_specs: Vec::new(),
                stream: false,
                effort: None,
            },
            None,
            Some(tok),
            |_| Ok(()),
        )
        .await
        .unwrap_err();
    assert!(
        err.code == RpcErrorCode::Cancelled.code() || err.message.contains("cancelled"),
        "unexpected cancel err: {err:?}"
    );
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    io_task.await.unwrap().unwrap();
}

#[test]
fn gemini_retry_after_parsing_and_bounded_jitter() {
    use impromptu_gemini::{
        compute_retry_delay, parse_http_date_epoch_secs, parse_retry_after_ms, GeminiRetryConfig,
    };
    use reqwest::header::{HeaderMap, HeaderValue};

    let base_epoch = parse_http_date_epoch_secs("Wed, 09 Dec 2026 14:40:00 GMT").unwrap();
    let target_epoch = parse_http_date_epoch_secs("Wed, 09 Dec 2026 14:40:05 GMT").unwrap();
    assert_eq!(target_epoch - base_epoch, 5);
    assert!(parse_http_date_epoch_secs("Sat, 31 Feb 2026 00:00:00 GMT").is_none());
    assert!(parse_http_date_epoch_secs("Thu, 29 Feb 2024 00:00:00 GMT").is_some());
    assert!(parse_http_date_epoch_secs("Thu, 29 Feb 2025 00:00:00 GMT").is_none());

    let mut hdrs = HeaderMap::new();
    hdrs.insert("retry-after", HeaderValue::from_static("Wed, 09 Dec 2026 14:40:05 GMT"));
    assert_eq!(parse_retry_after_ms(&hdrs, None, base_epoch), Some(5_000));
    assert_eq!(parse_retry_after_ms(&hdrs, None, target_epoch + 10), Some(0));

    hdrs.insert("retry-after", HeaderValue::from_static("3"));
    assert_eq!(parse_retry_after_ms(&hdrs, None, base_epoch), Some(3_000));
    hdrs.insert("retry-after-ms", HeaderValue::from_static("4200"));
    assert_eq!(parse_retry_after_ms(&hdrs, None, base_epoch), Some(4_200));

    let cfg = GeminiRetryConfig {
        max_retries: 2,
        base_delay_ms: 100,
        max_delay_ms: 1_000,
        max_retry_after_ms: 10_000,
        jitter_ratio: 0.25,
        retry_invalid_function_call: true,
    };
    for seed in [0u64, 1, 7, 42, 9999] {
        let d = compute_retry_delay(0, Some(2_000), &cfg, seed).unwrap();
        assert!(
            (2_000..=2_500).contains(&(d.as_millis() as u64)),
            "delay out of jitter bounds: {:?}",
            d
        );
    }
    // Server delay exceeding max_retry_after_ms short-circuits for immediate router failover.
    assert!(compute_retry_delay(0, Some(15_000), &cfg, 1).is_none());
}

#[tokio::test]
async fn gemini_retries_429_and_503_with_retry_after_and_propagates_rpc_retry_after_ms() {
    use impromptu_core::agent::ModelRpcError;

    let r_429 = Resp::raw(
        429,
        "application/json\r\nretry-after-ms: 15",
        json!({"error": {"code": 429, "message": "slow down"}}).to_string(),
    );
    let r_503 = Resp::raw(
        503,
        "application/json\r\nretry-after-ms: 10",
        json!({"error": {"code": 503, "message": "unavailable"}}).to_string(),
    );
    let r_ok = jr(
        200,
        &json!({
            "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": "recovered"}]}}]
        })
        .to_string(),
    );
    // Pure single-attempt default: `GeminiConfig::default()` makes 1 HTTP request and returns
    // structured `model.error` metadata (`status`, `retry_after_ms`, `error_kind`) so decoupled
    // `TurnRetry` / `QuotaGuard` policies drive retries and cooldowns.
    let single_srv = LoopbackServer::start(vec![Resp::raw(
        429,
        "application/json\r\nretry-after-ms: 15",
        json!({"error": {"code": 429, "message": "slow down"}}).to_string(),
    )])
    .await;
    let single_model = GeminiModel::new(GeminiConfig {
        base_url: Some(single_srv.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        ..Default::default()
    })
    .unwrap();
    let single_err = single_model
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect_err("pure Gemini must not inline-retry by default");
    assert_eq!(single_srv.requests.lock().unwrap().len(), 1);
    let me_pl = single_err.model_error_payload();
    assert_eq!(me_pl["status"], json!(429));
    assert_eq!(me_pl["retry_after_ms"], json!(15));
    assert_eq!(me_pl["error_kind"], json!("rate_limit"));
    assert_eq!(me_pl["retryable"], json!(true));

    // Explicit opt-in `GeminiRetryConfig` exercises `Retry-After` pacing across 429 + 503 -> 200.
    let srv = LoopbackServer::start(vec![r_429, r_503, r_ok]).await;
    let model = GeminiModel::new(GeminiConfig {
        base_url: Some(srv.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        retry: impromptu_gemini::GeminiRetryConfig { max_retries: 2, ..Default::default() },
        ..Default::default()
    })
    .unwrap();
    let rep = model
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .unwrap();
    assert_eq!(rep.text, "recovered");
    assert_eq!(srv.requests.lock().unwrap().len(), 3);

    // Over-cap Retry-After fails fast and propagates retry_after_ms via ModelRpcError.
    let srv_cap = LoopbackServer::start(vec![Resp::raw(
        429,
        "application/json\r\nretry-after: 12",
        json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED"}}).to_string(),
    )])
    .await;
    let rt = GeminiRuntime::from_config(GeminiConfig {
        base_url: Some(srv_cap.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        ..Default::default()
    });
    let (w, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let io_task = tokio::spawn(run_plugin_io(server_in, server_out, rt));
    let peer = RpcPeer::spawn(BufReader::new(client_out), w, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "t".into(),
                runtime_id: 1,
                granted: vec!["models".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let rpc_err = peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini/gemini-2.5-flash".into(),
                messages: vec![Message::user("hi")],
                tool_specs: Vec::new(),
                stream: false,
                effort: None,
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .unwrap_err();
    let model_err = ModelRpcError::from_rpc_error(rpc_err);
    assert_eq!(model_err.retry_after_ms, Some(12_000));
    assert_eq!(model_err.http_status, Some(429));
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    io_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn gemini_retries_invalid_function_call_with_corrective_prompt_and_guards_streamed_text() {
    // 1. SSE MALFORMED_FUNCTION_CALL triggers corrective user note and recovers on attempt 2.
    let sse_malformed = Resp::raw(
        200,
        "text/event-stream",
        format!(
            "data: {}\n\n",
            json!({
                "candidates": [{
                    "finishReason": "MALFORMED_FUNCTION_CALL",
                    "finishMessage": "unexpected trailing comma in args",
                    "content": {"parts": [{"text": "thinking...", "thought": true}]}
                }]
            })
        ),
    );
    let sse_ok = Resp::raw(
        200,
        "text/event-stream",
        format!(
            "data: {}\n\n",
            json!({
                "candidates": [{
                    "finishReason": "STOP",
                    "content": {"parts": [{"functionCall": {"name": "read_file", "args": {"path": "a.rs"}}}]}
                }]
            })
        ),
    );
    let srv = LoopbackServer::start(vec![sse_malformed, sse_ok]).await;
    let model = GeminiModel::new(GeminiConfig {
        base_url: Some(srv.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(true),
        retry: impromptu_gemini::GeminiRetryConfig {
            max_retries: 2,
            retry_invalid_function_call: true,
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap();
    let mut chunks = Vec::new();
    let rep = model
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("read a.rs")], &[], &mut |c| {
            chunks.push(c)
        })
        .await
        .unwrap();
    assert_eq!(rep.calls.len(), 1);
    assert_eq!(rep.calls[0].name, "read_file");
    {
        let reqs = srv.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let b = reqs[1].body.to_string();
        assert!(
            b.contains("Retry correction") && b.contains("MALFORMED_FUNCTION_CALL"),
            "expected corrective prompt in retry body: {b}"
        );
    }

    // 2. Partial streamed text before a retryable InvalidFunctionCall must NOT retry and duplicate streamed text.
    let sse_partial_then_malformed = Resp::raw(
        200,
        "text/event-stream",
        format!(
            "data: {}\n\n",
            json!({
                "candidates": [{
                    "finishReason": "MALFORMED_FUNCTION_CALL",
                    "finishMessage": "broken call after preamble",
                    "content": {"parts": [{"text": "partial "}]}
                }]
            })
        ),
    );
    let srv_partial = LoopbackServer::start(vec![sse_partial_then_malformed]).await;
    let model_partial = GeminiModel::new(GeminiConfig {
        base_url: Some(srv_partial.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(true),
        ..Default::default()
    })
    .unwrap();
    let err = model_partial
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(err, GeminiError::InvalidFunctionCall { .. }), "err={err}");
    assert_eq!(srv_partial.requests.lock().unwrap().len(), 1);

    // 3. Stringified non-object JSON args (e.g. "[1, 2]") are rejected as InvalidFunctionCall and retried cleanly.
    let unary_bad_args = jr(
        200,
        &json!({
            "candidates": [{
                "finishReason": "STOP",
                "content": {"parts": [{"functionCall": {"name": "read_file", "args": "[1, 2]"}}]}
            }]
        })
        .to_string(),
    );
    let unary_ok_args = jr(
        200,
        &json!({
            "candidates": [{
                "finishReason": "STOP",
                "content": {"parts": [{"functionCall": {"name": "read_file", "args": {"path": "ok.rs"}}}]}
            }]
        })
        .to_string(),
    );
    let srv_args = LoopbackServer::start(vec![unary_bad_args, unary_ok_args]).await;
    let model_args = GeminiModel::new(GeminiConfig {
        base_url: Some(srv_args.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        retry: impromptu_gemini::GeminiRetryConfig {
            max_retries: 1,
            retry_invalid_function_call: true,
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap();
    let rep_args = model_args
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("read ok.rs")], &[], &mut |_| {})
        .await
        .unwrap();
    assert_eq!(rep_args.calls[0].args, json!({"path": "ok.rs"}));
    assert_eq!(srv_args.requests.lock().unwrap().len(), 2);
}

#[test]
fn gemini_request_body_sanitizes_system_to_model_function_call_and_poison_errors() {
    use impromptu_gemini::wire::{build_gemini_request_body, GeminiRequestOpts};
    use impromptu_core::agent::ToolResult;

    let mut poison =
        Message::user("[model error: cloud_a/model-alpha-high HTTP 400: INVALID_ARGUMENT]");
    poison.role = "model".into();

    let msgs = vec![
        Message { role: "system".into(), content: "system prompt".into(), ..Default::default() },
        Message {
            role: "model".into(),
            calls: vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                args: json!({"path": "a.rs"}),
                signature: None,
            }],
            ..Default::default()
        },
        Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: "c1".into(),
                name: "read_file".into(),
                output: Ok("ok".into()),
                parts: vec![],
            }],
            ..Default::default()
        },
        poison,
        Message::user("wake after error"),
    ];

    let body = build_gemini_request_body(&msgs, &[], &GeminiRequestOpts::default());
    let contents = body["contents"].as_array().expect("contents array");
    assert_eq!(contents[0]["role"], "user", "contents[0] must be user, got {contents:?}");
    assert_eq!(contents[1]["role"], "model");
    assert!(contents[1]["parts"][0]["functionCall"].is_object());
    assert!(
        !serde_json::to_string(&contents).unwrap().contains("[model error:"),
        "poison model error turn leaked into wire contents: {contents:?}"
    );
}

#[test]
fn gemini_sanitize_repairs_mid_stream_model_to_model_function_call() {
    use impromptu_gemini::wire::{
        build_gemini_request_body, sanitize_gemini_contents_json, GeminiRequestOpts,
    };

    // 1. Direct mid-stream `model(text) -> model(functionCall)` via `build_gemini_request_body`.
    let msgs = vec![
        Message::user("a"),
        Message { role: "model".into(), content: "thinking out loud".into(), ..Default::default() },
        Message {
            role: "model".into(),
            calls: vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                args: json!({"path": "a.rs"}),
                signature: None,
            }],
            ..Default::default()
        },
    ];
    let body = build_gemini_request_body(&msgs, &[], &GeminiRequestOpts::default());
    let contents = body["contents"].as_array().expect("contents array");
    assert_eq!(contents.len(), 4, "expected user anchor before model(functionCall): {contents:?}");
    assert_eq!(contents[0]["role"], "user");
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(contents[2]["role"], "user");
    assert_eq!(contents[3]["role"], "model");
    assert!(contents[3]["parts"][0]["functionCall"].is_object());

    // 2. Intervening empty `user` turn (dropped by retain) followed by `model(functionCall)`.
    let mut raw_contents = vec![
        json!({"role": "user", "parts": [{"text": "a"}]}),
        json!({"role": "model", "parts": [{"text": "t"}]}),
        json!({"role": "user", "parts": []}),
        json!({"role": "model", "parts": [{"functionCall": {"name": "read_file", "id": "c2", "args": {}}}]}),
    ];
    sanitize_gemini_contents_json(&mut raw_contents);
    assert_eq!(
        raw_contents.len(),
        4,
        "expected synthetic user anchor after empty user turn dropped: {raw_contents:?}"
    );
    assert_eq!(raw_contents[2]["role"], "user");
    assert_eq!(raw_contents[3]["role"], "model");
    assert!(raw_contents[3]["parts"][0]["functionCall"].is_object());
}

#[test]
fn cross_model_thought_signature_sanitization_domain_normalization_and_legacy_none_compat() {
    use impromptu_gemini::wire::{build_gemini_request_body, GeminiRequestOpts};
    use impromptu_core::agent::ToolCall;
    use impromptu_core::agent::ToolResult;

    let msgs = vec![
        Message::user("inspect repo"),
        // Turn 1: signed thought + functionCall produced by `gemini/gemini-2.5-pro`.
        Message {
            role: "model".into(),
            thought: "planning read".into(),
            signature: Some("opaque-sig-pro-1".into()),
            calls: vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                args: json!({"path": "lib.rs"}),
                signature: Some("opaque-fc-sig-pro-1".into()),
            }],
            model: Some("gemini/gemini-2.5-pro".into()),
            ..Default::default()
        },
        Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: "c1".into(),
                name: "read_file".into(),
                output: Ok("pub fn ok() {}".into()),
                parts: vec![],
            }],
            ..Default::default()
        },
        // Turn 2: signed reply produced by `gemini/gemini-2.5-pro`.
        Message {
            role: "model".into(),
            thought: "summarizing".into(),
            content: "looks good".into(),
            signature: Some("opaque-sig-pro-2".into()),
            model: Some("gemini/gemini-2.5-pro".into()),
            ..Default::default()
        },
        Message::user("now continue"),
        // Turn 3: legacy `model: None` signed assistant message (backward-compat).
        Message {
            role: "model".into(),
            content: "legacy turn".into(),
            signature: Some("legacy-unattributed-sig".into()),
            model: None,
            ..Default::default()
        },
        Message::user("final prompt"),
    ];

    // 1. Same model + same provider (`gemini/gemini-2.5-pro`, `gemini:models/gemini-2.5-pro`,
    //    `gemini:prod/gemini-2.5-pro`): verbatim signatures preserved.
    for same_target in [
        "gemini/gemini-2.5-pro",
        "gemini:models/gemini-2.5-pro",
        "gemini:prod/gemini-2.5-pro",
        "gemini/publishers/acme/models/gemini-2.5-pro",
    ] {
        let same = build_gemini_request_body(
            &msgs,
            &[],
            &GeminiRequestOpts { target_model: Some(same_target), ..Default::default() },
        );
        let sc = same["contents"].as_array().unwrap();
        assert_eq!(
            sc[1]["parts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p.get("functionCall").is_some())
                .unwrap()["thoughtSignature"],
            json!("opaque-fc-sig-pro-1"),
            "same target {same_target} must preserve FC signature"
        );
        assert_eq!(
            sc[3]["parts"].as_array().unwrap().iter().find_map(|p| p["thoughtSignature"].as_str()),
            Some("opaque-sig-pro-2"),
            "same target {same_target} must preserve thought signature"
        );
    }

    // 2. Cross model (`gemini/gemini-2.5-flash`), cross provider (`vertex/gemini-2.5-pro` or
    //    unschemed `gemini-2.5-pro`), or cross environment (`gemini:staging/gemini-2.5-pro`):
    //    foreign functionCall gets `skip_thought_signature_validator`, foreign non-FC signature
    //    is stripped (no 400 INVALID_ARGUMENT), and legacy `model: None` is preserved.
    for cross_target in [
        "gemini/gemini-2.5-flash",
        "vertex/gemini-2.5-pro",
        "gemini-2.5-pro",
        "gemini:staging/gemini-2.5-pro",
    ] {
        let cross = build_gemini_request_body(
            &msgs,
            &[],
            &GeminiRequestOpts { target_model: Some(cross_target), ..Default::default() },
        );
        let bc = cross["contents"].as_array().unwrap();
        assert!(
            bc[1]["parts"].as_array().unwrap().iter().all(|p| p.get("thought").is_none()),
            "foreign thought part stripped for {cross_target}: {bc:?}"
        );
        let fc_part = bc[1]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p.get("functionCall").is_some())
            .unwrap();
        assert_eq!(
            fc_part["thoughtSignature"],
            json!("c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I="),
            "foreign FC gets skip sentinel for {cross_target}"
        );
        assert!(
            bc[3]["parts"].as_array().unwrap().iter().all(|p| p.get("thoughtSignature").is_none()),
            "foreign non-FC signature stripped for {cross_target}: {bc:?}"
        );
        assert_eq!(
            bc[5]["parts"].as_array().unwrap().iter().find_map(|p| p["thoughtSignature"].as_str()),
            Some("legacy-unattributed-sig"),
            "legacy model=None turn stays backward-compatible for {cross_target}"
        );
    }

    // 3. Canonical provider model ID & `GeminiModel::model_id()` strip duplicate provider and
    //    REST resource prefixes without introducing `gemini/gemini/...`.
    use impromptu_gemini::{canonical_provider_model_id, models_share_signature_domain};
    use impromptu_core::agent::Model;
    for raw in [
        "gemini-2.5-pro",
        "models/gemini-2.5-pro",
        "gemini/gemini-2.5-pro",
        "gemini:gemini-2.5-pro",
        "gemini/models/gemini-2.5-pro",
        "gemini/publishers/acme/models/gemini-2.5-pro",
    ] {
        let gm = GeminiModel::new(GeminiConfig {
            default_model: Some(raw.into()),
            api_key: Some("test-key".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(gm.model_id().as_deref(), Some("gemini/gemini-2.5-pro"), "raw={raw}");
    }
    assert_eq!(
        canonical_provider_model_id("acme", None, "acme:prod/models/alpha-1").as_deref(),
        Some("acme/alpha-1")
    );
    assert_eq!(
        canonical_provider_model_id("acme", None, "acme:staging/models/alpha-1").as_deref(),
        Some("acme:staging/alpha-1")
    );
    assert!(models_share_signature_domain("acme:prod/alpha-1", "acme/alpha-1"));
    assert!(models_share_signature_domain("acme/acme:alpha-1", "acme/models/alpha-1"));
    assert!(models_share_signature_domain("acme:staging/alpha-1", "acme/alpha-1@staging"));
    assert!(!models_share_signature_domain("acme:staging/alpha-1", "acme/alpha-1"));
    assert!(!models_share_signature_domain("acme:staging/alpha-1", "acme:prod/alpha-1"));
    assert!(!models_share_signature_domain("acme:staging/alpha-1", "acme:canary/alpha-1"));
    assert!(!models_share_signature_domain("vertex/gemini-2.5-pro", "gemini-2.5-pro"));
    assert!(!models_share_signature_domain("vertex/gemini-2.5-pro", "gemini/gemini-2.5-pro"));
}

#[tokio::test] // allow_core_test
async fn gemini_models_refresh_emits_store_quota_lifecycle_and_preserves_models_on_failure() {
    use impromptu_core::agent::models_wire::{
        MODELS_REFRESH_EVENT, QUOTA_REFRESH_FAILED_EVENT, QUOTA_REFRESH_STARTED_EVENT,
        QUOTA_UPDATED_EVENT, TABLE_MODELS,
    };
    use impromptu_core::state::{SqlVal, TableQuery};

    let list_ok = json!({
        "models": [{
            "name": "models/gemini-2.5-flash",
            "displayName": "Gemini 2.5 Flash",
            "inputTokenLimit": 1_048_576,
            "outputTokenLimit": 65_536,
            "supportedGenerationMethods": ["generateContent"]
        }]
    })
    .to_string();
    let srv = LoopbackServer::start(vec![
        jr(200, &list_ok),
        jr(503, r#"{"error":{"message":"upstream down Authorization: Bearer secret-api-tok"}}"#),
    ])
    .await;

    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store.db");
    let store =
        impromptu_store::open_store_target(&store_path.display().to_string(), None).unwrap();

    let runtime = GeminiRuntime::from_config(GeminiConfig {
        default_model: Some("gemini-2.5-flash".into()),
        base_url: Some(srv.base_url.clone()),
        allow_unauthenticated: true,
        ..Default::default()
    });
    let (w, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);
    let io_task = tokio::spawn(run_plugin_io(server_in, server_out, runtime));

    let mut host_reg = RpcRegistry::new();
    host_reg.register_notify(METHOD_EVENT_EMIT, |_msg: EmitMsg| async move { Ok(()) }).unwrap();
    impromptu_store::register_store_bridge_rpcs(&mut host_reg, store.clone(), "gemini").unwrap();
    let peer = RpcPeer::spawn(BufReader::new(client_out), w, host_reg);
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test".into(),
                runtime_id: 1,
                granted: vec![
                    "models".into(),
                    "tools".into(),
                    "events.emit".into(),
                    "tables".into(),
                ],
                host: impromptu_core::plugin::HostContext {
                    store_target: Some(store_path.display().to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 1. Healthy `models.refresh` emits `quota.refresh.started` -> `quota.updated` with request_seq.
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: MODELS_REFRESH_EVENT.into(),
            turn: 0,
            payload: json!({ "request_seq": 17, "force": true }),
            state: None,
            state_meta: None,
        })
        .unwrap(),
    )
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + ASYNC_EVENT_POLL_TIMEOUT;
    loop {
        let evs = store.events_since(0, Some(50)).unwrap();
        if evs.iter().any(|e| e.kind == QUOTA_UPDATED_EVENT) {
            let started = evs
                .iter()
                .find(|e| e.kind == QUOTA_REFRESH_STARTED_EVENT)
                .expect("quota.refresh.started emitted");
            let updated =
                evs.iter().find(|e| e.kind == QUOTA_UPDATED_EVENT).expect("quota.updated emitted");
            assert!(started.seq < updated.seq);
            assert_eq!(started.payload["request_seq"], json!(17));
            assert_eq!(updated.payload["request_seq"], json!(17));
            assert_eq!(updated.payload["models"], json!(1));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for quota.updated; observed={:?}",
            observed_event_summary(&evs)
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let rows = store.raw_table_query(TABLE_MODELS, TableQuery::new()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].columns.get("id"), Some(&SqlVal::Text("gemini/gemini-2.5-flash".into())));
    assert_eq!(rows[0].columns.get("provider"), Some(&SqlVal::Text("gemini".into())));
    assert_eq!(rows[0].columns.get("display_name"), Some(&SqlVal::Text("Gemini 2.5 Flash".into())));
    assert_eq!(rows[0].get_bool_lenient("available"), Ok(true));
    assert_eq!(rows[0].columns.get("max_tokens"), Some(&SqlVal::Int(1_048_576)));
    assert_eq!(rows[0].columns.get("max_output_tokens"), Some(&SqlVal::Int(65_536)));

    // 2. Failing 429 `model/complete` with `store_target` persists cooldown + `schema:telemetry.quota@1`
    //    profile/snapshot in sibling `telemetry.db`, and explicit failing `models.refresh` emits
    //    `quota.refresh.started` -> `quota.refresh.failed` (redacted) while preserving catalog rows.
    let err_429 = Resp::raw(
        429,
        "application/json\r\nRetry-After: 45\r\nx-ratelimit-limit-requests: 60\r\nx-ratelimit-remaining-requests: 0\r\nx-ratelimit-reset-requests: 45s",
        r#"{"error":{"code":429,"message":"rate limited","status":"RESOURCE_EXHAUSTED"}}"#,
    );
    let srv_429 = LoopbackServer::start(vec![err_429]).await;
    let rt_429 = GeminiRuntime::from_config(GeminiConfig {
        default_model: Some("gemini-2.5-flash".into()),
        base_url: Some(srv_429.base_url.clone()),
        allow_unauthenticated: true,
        stream: Some(false),
        retry: impromptu_gemini::GeminiRetryConfig { max_retries: 0, ..Default::default() },
        ..Default::default()
    });
    let (w4, srv_in4) = tokio::io::duplex(64 * 1024);
    let (srv_out4, cli_out4) = tokio::io::duplex(64 * 1024);
    let io4 = tokio::spawn(run_plugin_io(srv_in4, srv_out4, rt_429));
    let mut host_reg4 = RpcRegistry::new();
    host_reg4.register_notify(METHOD_EVENT_EMIT, |_msg: EmitMsg| async move { Ok(()) }).unwrap();
    impromptu_store::register_store_bridge_rpcs(&mut host_reg4, store.clone(), "gemini").unwrap();
    let peer4 = RpcPeer::spawn(BufReader::new(cli_out4), w4, host_reg4);
    let _: HelloReply = peer4
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-429".into(),
                runtime_id: 4,
                granted: vec!["models".into(), "events.emit".into(), "tables".into()],
                host: impromptu_core::plugin::HostContext {
                    store_target: Some(store_path.display().to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let _ = peer4
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini/gemini-2.5-flash".into(),
                messages: vec![Message::user("hi")],
                tool_specs: Vec::new(),
                stream: false,
                effort: None,
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .expect_err("429 should return RPC error");
    let rows_after_429 = store.raw_table_query(TABLE_MODELS, TableQuery::new()).unwrap();
    assert_eq!(rows_after_429.len(), 1);
    assert_eq!(
        rows_after_429[0].columns.get("status"),
        Some(&SqlVal::Text("429_exhausted".into()))
    );
    assert_eq!(rows_after_429[0].get_bool_lenient("available"), Ok(false));
    let tel = store.open_sibling("telemetry.db").unwrap().expect("sibling telemetry.db");
    let q_profiles = tel.raw_table_query("quota_profiles", TableQuery::new()).unwrap();
    assert_eq!(q_profiles.len(), 1);
    assert_eq!(q_profiles[0].columns.get("provider"), Some(&SqlVal::Text("gemini".into())));
    assert_eq!(q_profiles[0].get_bool_lenient("errors_429_tracked"), Ok(true));
    assert!(q_profiles[0].columns.get("circuit_open_until_ms").and_then(SqlVal::as_i64).is_some());
    let q_snaps = tel.raw_table_query("quota_snapshots", TableQuery::new()).unwrap();
    assert_eq!(q_snaps.len(), 1);
    assert_eq!(q_snaps[0].columns.get("errors_429"), Some(&SqlVal::Int(1)));
    peer4
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await
        .unwrap();
    drop(peer4);
    let _ = io4.await.unwrap();

    let mid_seq = store.head_seq().unwrap();
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: MODELS_REFRESH_EVENT.into(),
            turn: 0,
            payload: json!({ "request_seq": 29, "force": true }),
            state: None,
            state_meta: None,
        })
        .unwrap(),
    )
    .await
    .unwrap();
    let deadline2 = tokio::time::Instant::now() + ASYNC_EVENT_POLL_TIMEOUT;
    loop {
        let evs = store.events_since(mid_seq, Some(50)).unwrap();
        if let Some(failed) = evs.iter().find(|e| e.kind == QUOTA_REFRESH_FAILED_EVENT) {
            assert!(evs.iter().any(|e| e.kind == QUOTA_REFRESH_STARTED_EVENT));
            assert_eq!(failed.payload["request_seq"], json!(29));
            let err_str = failed.payload["error"].as_str().unwrap_or("");
            assert!(!err_str.contains("secret-api-tok"), "secret leaked: {err_str}");
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline2,
            "timed out waiting for quota.refresh.failed; observed={:?}",
            observed_event_summary(&evs)
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(
        store.raw_table_query(TABLE_MODELS, TableQuery::new()).unwrap().len(),
        1,
        "failed refresh must preserve existing catalog rows"
    );

    // 3. Unconfigured default-enabled `gemini` (missing API key, `allow_unauthenticated = false`)
    //    must stay silent on wildcard `models.refresh` (`target: "*"`) so other collectors or the
    //    `no_collector` notice are never preempted, while explicit `target: "gemini"` still emits
    //    `quota.refresh.started` -> `quota.refresh.failed`.
    let tmp2 = tempfile::tempdir().unwrap();
    let uncfg_store_path = tmp2.path().join("uncfg.db");
    let uncfg_store =
        impromptu_store::open_store_target(&uncfg_store_path.display().to_string(), None).unwrap();
    let uncfg_rt = GeminiRuntime::from_config(GeminiConfig {
        api_key_env: Some("IMP_TEST_DEFINITELY_UNSET_GEMINI_KEY_6203".into()),
        allow_unauthenticated: false,
        ..Default::default()
    });
    let (w2, srv_in2) = tokio::io::duplex(64 * 1024);
    let (srv_out2, cli_out2) = tokio::io::duplex(64 * 1024);
    let io2 = tokio::spawn(run_plugin_io(srv_in2, srv_out2, uncfg_rt));
    let mut host_reg2 = RpcRegistry::new();
    host_reg2.register_notify(METHOD_EVENT_EMIT, |_msg: EmitMsg| async move { Ok(()) }).unwrap();
    impromptu_store::register_store_bridge_rpcs(&mut host_reg2, uncfg_store.clone(), "gemini")
        .unwrap();
    let peer2 = RpcPeer::spawn(BufReader::new(cli_out2), w2, host_reg2);
    let _: HelloReply = peer2
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-uncfg".into(),
                runtime_id: 2,
                granted: vec![
                    "models".into(),
                    "tools".into(),
                    "events.emit".into(),
                    "tables".into(),
                ],
                host: impromptu_core::plugin::HostContext {
                    store_target: Some(uncfg_store_path.display().to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let base_uncfg_seq = uncfg_store.head_seq().unwrap();
    peer2
        .notify(
            METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: MODELS_REFRESH_EVENT.into(),
                turn: 0,
                payload: json!({ "seq": 1, "request_seq": 1, "target": "*", "force": true }),
                state: None,
                state_meta: None,
            })
            .unwrap(),
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let wildcard_evs = uncfg_store.events_since(base_uncfg_seq, Some(50)).unwrap();
    assert!(
        wildcard_evs.is_empty(),
        "unconfigured wildcard models.refresh must emit 0 status events, got: {wildcard_evs:?}"
    );

    peer2
        .notify(
            METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: MODELS_REFRESH_EVENT.into(),
                turn: 0,
                payload: json!({ "seq": 2, "request_seq": 2, "target": "gemini", "force": true }),
                state: None,
                state_meta: None,
            })
            .unwrap(),
        )
        .await
        .unwrap();
    let dl3 = tokio::time::Instant::now() + ASYNC_EVENT_POLL_TIMEOUT;
    loop {
        let evs = uncfg_store.events_since(base_uncfg_seq, Some(50)).unwrap();
        if let Some(failed) = evs.iter().find(|e| e.kind == QUOTA_REFRESH_FAILED_EVENT) {
            assert!(evs.iter().any(|e| e.kind == QUOTA_REFRESH_STARTED_EVENT));
            assert_eq!(failed.payload["request_seq"], json!(2));
            assert!(
                failed.payload["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("IMP_TEST_DEFINITELY_UNSET_GEMINI_KEY_6203"),
                "got {failed:?}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < dl3,
            "explicit target=gemini must emit quota.refresh.failed; observed={:?}",
            observed_event_summary(&evs)
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    peer2
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await
        .unwrap();
    drop(peer2);
    let _ = io2.await.unwrap();

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    let _ = io_task.await.unwrap();
}

#[tokio::test]
async fn gemini_safety_block_bounded_retry_and_malformed_400_fast_fail() {
    use impromptu_gemini::GeminiRetryConfig;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let make_model = |base_url: &str| {
        GeminiModel::new(GeminiConfig {
            base_url: Some(base_url.into()),
            api_key: Some("k".into()),
            default_model: Some("gemini-2.5-flash".into()),
            stream: Some(true),
            retry: GeminiRetryConfig {
                max_retries: 4,
                base_delay_ms: 1,
                max_delay_ms: 5,
                jitter_ratio: 0.0,
                retry_invalid_function_call: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap()
    };

    // 1. 1st attempt HTTP 400 safety block -> 1 bounded retry succeeds.
    let h1 = Arc::new(AtomicUsize::new(0));
    let h1c = Arc::clone(&h1);
    let s1 = LoopbackServer::start_handler(move |_| {
        if h1c.fetch_add(1, Ordering::SeqCst) == 0 {
            Resp::raw(
                400,
                "application/json",
                serde_json::json!({"error":{"code":400,"message":"The response was blocked by content safety filters."}}).to_string(),
            )
        } else {
            Resp::sse(format!(
                "data: {}\n\n",
                serde_json::json!({"candidates":[{"content":{"parts":[{"text":"gem-ok"}]},"finishReason":"STOP"}]})
            ))
        }
    })
    .await;
    let m1 = make_model(&s1.base_url);
    assert_eq!(m1.complete(&[Message::user("hi")], &[], &mut |_| {}).await.unwrap().text, "gem-ok");
    assert_eq!(h1.load(Ordering::SeqCst), 2);

    // 2. Persistent finishReason=SAFETY stops after 2 hits (1 bounded retry) even when max_retries=4.
    let h2 = Arc::new(AtomicUsize::new(0));
    let h2c = Arc::clone(&h2);
    let s2 = LoopbackServer::start_handler(move |_| {
        h2c.fetch_add(1, Ordering::SeqCst);
        Resp::sse(format!(
            "data: {}\n\n",
            serde_json::json!({"candidates":[{"finishReason":"SAFETY"}]})
        ))
    })
    .await;
    let m2 = make_model(&s2.base_url);
    let err2 = m2.complete(&[Message::user("hi")], &[], &mut |_| {}).await.unwrap_err();
    assert!(err2.contains("finishReason=SAFETY"), "{err2}");
    assert_eq!(h2.load(Ordering::SeqCst), 2);

    // 3. Malformed 400 fails fast in 1 hit (0 retries).
    let h3 = Arc::new(AtomicUsize::new(0));
    let h3c = Arc::clone(&h3);
    let s3 = LoopbackServer::start_handler(move |_| {
        h3c.fetch_add(1, Ordering::SeqCst);
        Resp::raw(
            400,
            "application/json",
            serde_json::json!({"error":{"code":400,"message":"INVALID_ARGUMENT: bad tool schema"}})
                .to_string(),
        )
    })
    .await;
    let m3 = make_model(&s3.base_url);
    assert!(m3.complete(&[Message::user("hi")], &[], &mut |_| {}).await.is_err());
    assert_eq!(h3.load(Ordering::SeqCst), 1);
}

#[tokio::test] // allow_core_test
async fn gemini_effort_maps_model_family_thinking_config_inproc_and_oop() {
    use impromptu_core::agent::ReasoningEffort;
    use tokio_util::sync::CancellationToken;

    let ok_json = json!({
        "candidates": [{"finishReason": "STOP", "content": {"parts": [{"text": "ok"}]}}],
        "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 2}
    })
    .to_string();

    // 1. In-process `GeminiModel::complete_with_effort` across newer thinking, 2.5, and 2.0.
    for (model_id, expected) in [
        (
            "gemini-thinking-test",
            vec![
                (ReasoningEffort::Low, Some("LOW"), None),
                (ReasoningEffort::Medium, Some("MEDIUM"), None),
                (ReasoningEffort::High, Some("HIGH"), None),
            ],
        ),
        (
            "gemini-2.5-flash",
            vec![
                (ReasoningEffort::Low, None, Some(1024)),
                (ReasoningEffort::Medium, None, Some(4096)),
                (ReasoningEffort::High, None, Some(16384)),
            ],
        ),
        (
            "gemini-2.0-flash",
            vec![(ReasoningEffort::Low, None, None), (ReasoningEffort::High, None, None)],
        ),
    ] {
        for (effort, exp_level, exp_budget) in expected {
            let srv = LoopbackServer::start(vec![jr(200, &ok_json)]).await;
            let gm = GeminiModel::new(GeminiConfig {
                base_url: Some(srv.base_url.clone()),
                api_key: Some("k".into()),
                default_model: Some(model_id.into()),
                stream: Some(false),
                // Seed conflicting config knob to confirm `effort` switches cleanly per model family.
                thinking_budget: Some(777),
                ..Default::default()
            })
            .unwrap();
            let rep = gm
                .complete_with_effort(
                    &[Message::user("hi")],
                    &[],
                    Some(effort),
                    CancellationToken::new(),
                    &mut |_| {},
                )
                .await
                .unwrap();
            assert_eq!(rep.text, "ok");
            let reqs = srv.requests.lock().unwrap();
            let tc = &reqs[0].body["generationConfig"]["thinkingConfig"];
            if let Some(lvl) = exp_level {
                assert_eq!(tc["thinkingLevel"], json!(lvl), "{model_id} {effort:?}");
                assert!(tc.get("thinkingBudget").is_none(), "{model_id} {effort:?}: {tc}");
            } else if let Some(b) = exp_budget {
                assert_eq!(tc["thinkingBudget"], json!(b), "{model_id} {effort:?}");
                assert!(tc.get("thinkingLevel").is_none(), "{model_id} {effort:?}: {tc}");
            } else {
                // Non-thinking gemini-2.0-* does not emit `thinkingLevel`.
                assert!(tc.get("thinkingLevel").is_none(), "{model_id} {effort:?}: {tc}");
            }
        }
    }

    // 2. Out-of-process `complete_gemini_rpc` via `run_plugin_io` across newer thinking vs 2.5.
    let srv_oop = LoopbackServer::start(vec![jr(200, &ok_json), jr(200, &ok_json)]).await;
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("gem.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[gemini]\nbase_url = \"{}\"\napi_key = \"k\"\ndefault_model = \"gemini-thinking-test\"\nstream = false\n",
            srv_oop.base_url
        ),
    )
    .unwrap();
    let (client_out, srv_in) = tokio::io::duplex(64 * 1024);
    let (srv_out, client_in) = tokio::io::duplex(64 * 1024);
    let rt_cfg = load_gemini_config_from_path(Some(&cfg_path)).unwrap();
    let io_task = tokio::spawn(async move {
        run_plugin_io(BufReader::new(srv_out), srv_in, GeminiRuntime::from_config(rt_cfg)).await
    });
    let host_reg = RpcRegistry::new();
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, host_reg);
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test".into(),
                runtime_id: 1,
                granted: vec!["models".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    for (model, effort) in [
        ("gemini/gemini-thinking-test", ReasoningEffort::Low),
        ("gemini/gemini-2.5-pro", ReasoningEffort::High),
    ] {
        let res: ModelCompleteResult = peer
            .stream_typed(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: model.into(),
                    messages: vec![Message::user("hi")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: Some(effort),
                },
                None,
                None,
                |_: StreamChunk| Ok(()),
            )
            .await
            .unwrap();
        assert_eq!(res.reply.text, "ok");
    }
    {
        let reqs = srv_oop.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[0].body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            json!("LOW")
        );
        assert!(reqs[0].body["generationConfig"]["thinkingConfig"].get("thinkingBudget").is_none());
        assert_eq!(
            reqs[1].body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            json!(16384)
        );
        assert!(reqs[1].body["generationConfig"]["thinkingConfig"].get("thinkingLevel").is_none());
    }

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    let _ = io_task.await.unwrap();
}

const STRICT_GEMINI_SCHEMA_KEYS: &[&str] = &[
    "type",
    "format",
    "title",
    "description",
    "nullable",
    "default",
    "items",
    "minItems",
    "maxItems",
    "enum",
    "properties",
    "propertyOrdering",
    "required",
    "minProperties",
    "maxProperties",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "pattern",
    "example",
    "anyOf",
];

const STRICT_GEMINI_TYPES: &[&str] =
    &["string", "number", "integer", "boolean", "array", "object", "null"];

fn assert_strict_gemini_schema(schema: &Value, path: &str, is_root_params: bool) {
    let obj = schema
        .as_object()
        .unwrap_or_else(|| panic!("{path}: expected Schema object, got {schema}"));
    for (k, v) in obj {
        assert!(
            STRICT_GEMINI_SCHEMA_KEYS.contains(&k.as_str()),
            "{path}: rejected Gemini Schema keyword `{k}` (value={v})"
        );
    }
    if is_root_params {
        assert!(
            obj.get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("object")),
            "{path}: root FunctionDeclaration.parameters.type must be object, got {schema}"
        );
    }
    if let Some(any_of) = obj.get("anyOf") {
        let arr = any_of
            .as_array()
            .unwrap_or_else(|| panic!("{path}.anyOf must be array: {any_of}"));
        assert!(!arr.is_empty(), "{path}.anyOf must be non-empty");
        for k in obj.keys() {
            assert!(
                matches!(
                    k.as_str(),
                    "anyOf" | "title" | "description" | "default" | "nullable"
                ),
                "{path}: forbidden sibling `{k}` alongside anyOf: {schema}"
            );
        }
        for (i, sub) in arr.iter().enumerate() {
            assert_strict_gemini_schema(sub, &format!("{path}.anyOf[{i}]"), false);
        }
        return;
    }
    let ty_lower = obj.get("type").map(|v| {
        let s = v
            .as_str()
            .unwrap_or_else(|| panic!("{path}.type must be string, got {v}"));
        let low = s.to_ascii_lowercase();
        assert!(
            STRICT_GEMINI_TYPES.contains(&low.as_str()),
            "{path}.type `{s}` is not a valid Gemini Schema Type"
        );
        low
    });
    if ty_lower.is_none() {
        for k in obj.keys() {
            assert!(
                matches!(k.as_str(), "title" | "description" | "default"),
                "{path}: field `{k}` requires `type` to be set: {schema}"
            );
        }
    }
    if let Some(es) = obj.get("enum") {
        let arr = es
            .as_array()
            .unwrap_or_else(|| panic!("{path}.enum must be array: {es}"));
        assert!(!arr.is_empty(), "{path}.enum must be non-empty");
        assert_eq!(
            ty_lower.as_deref(),
            Some("string"),
            "{path}.enum requires type=string, got {schema}"
        );
        for (i, item) in arr.iter().enumerate() {
            assert!(
                item.as_str().is_some_and(|s| !s.is_empty()),
                "{path}.enum[{i}] must be non-empty string, got {item}"
            );
        }
    }
    if obj.get("format").and_then(Value::as_str) == Some("enum")
        && ty_lower.as_deref() == Some("string")
    {
        assert!(
            obj.get("enum")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            "{path}: format=enum requires non-empty enum: {schema}"
        );
    }
    if let Some(items) = obj.get("items") {
        assert_eq!(
            ty_lower.as_deref(),
            Some("array"),
            "{path}.items requires type=array, got {schema}"
        );
        assert_strict_gemini_schema(items, &format!("{path}.items"), false);
    }
    let props = obj.get("properties").map(|v| {
        assert_eq!(
            ty_lower.as_deref(),
            Some("object"),
            "{path}.properties requires type=object, got {schema}"
        );
        let map = v
            .as_object()
            .unwrap_or_else(|| panic!("{path}.properties must be object: {v}"));
        for (pk, pv) in map {
            assert!(!pk.is_empty(), "{path}.properties has empty key");
            assert_strict_gemini_schema(pv, &format!("{path}.properties.{pk}"), false);
        }
        map
    });
    let has_props = props.is_some_and(|m| !m.is_empty());
    for list_key in ["required", "propertyOrdering"] {
        if let Some(lv) = obj.get(list_key) {
            assert!(
                has_props,
                "{path}.{list_key} is invalid when properties is empty/absent: {schema}"
            );
            let arr = lv
                .as_array()
                .unwrap_or_else(|| panic!("{path}.{list_key} must be array: {lv}"));
            let map = props.unwrap();
            for item in arr {
                let s = item
                    .as_str()
                    .unwrap_or_else(|| panic!("{path}.{list_key} entry must be string: {item}"));
                assert!(
                    map.contains_key(s),
                    "{path}.{list_key} entry `{s}` missing from properties"
                );
            }
        }
    }
}

#[test] // allow_core_test
fn sanitize_gemini_schema_handles_const_combinators_refs_and_draft_keywords() {
    use impromptu_gemini::wire::{
        build_gemini_request_body, sanitize_gemini_parameters_schema, sanitize_gemini_schema,
        GeminiRequestOpts,
    };

    // Reproduces the exact `diff_ingest_review` flattened internally-tagged enum shape that
    // triggered `Gemini HTTP 400: Unknown name "const"` plus non-string `const`/`enum`, `$ref`
    // cycles, tuple `items`/`prefixItems`, `oneOf`/`allOf`/`not`, user property names colliding
    // with stripped keywords, and literal `default`/`example` objects.
    let tool: Value = serde_json::from_str(r##"{
        "name": "complex_schema_tool",
        "description": "Exercises JSON Schema draft-07/2020-12 normalization for Gemini.",
        "parameters": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/complex.json",
            "$comment": "strip me",
            "type": "object",
            "additionalProperties": false,
            "unevaluatedProperties": false,
            "examples": [{"anchor": {"kind": "change"}}],
            "default": {"const": 1, "additionalProperties": true, "flag": true},
            "example": true,
            "required": ["anchor", "ghost_missing_prop"],
            "propertyOrdering": ["anchor", "const", "ghost_missing_prop"],
            "$defs": {
                "SharedTag": {
                    "const": "pinned"
                },
                "TreeNode": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "label": {"type": "string", "minLength": 1},
                        "next": {"$ref": "#/$defs/TreeNode"}
                    },
                    "required": ["label"]
                }
            },
            "properties": {
                "anchor": {
                    "type": "object",
                    "required": ["rev_id", "snapshot_hash"],
                    "properties": {
                        "rev_id": {"type": "string"},
                        "snapshot_hash": {"type": "string"}
                    },
                    "oneOf": [
                        {
                            "type": "object",
                            "required": ["kind", "path", "line"],
                            "properties": {
                                "kind": {"type": "string", "const": "line"},
                                "path": {"type": "string"},
                                "line": {"type": "integer", "format": "uint32", "minimum": 0}
                            }
                        },
                        {
                            "type": "object",
                            "required": ["kind"],
                            "properties": {
                                "kind": {"const": "change"}
                            }
                        }
                    ]
                },
                "str_const_untyped": {"const": "exact_v1"},
                "str_const_upper": {"type": "STRING", "const": "EXACT_V2"},
                "str_const_empty": {"format": "enum", "const": ""},
                "str_const_wrong_type": {"type": "integer", "format": "enum", "const": "42"},
                "bool_const": {"description": "Confirm flag.", "const": true},
                "int_const": {"const": 7},
                "float_const": {"const": 2.5},
                "num_const_explicit": {"type": "number", "const": 1},
                "null_const": {"const": null},
                "arr_const": {"const": [1, 2]},
                "obj_const": {"const": {"k": "v"}},
                "nullable_const": {"anyOf": [{"const": "only"}, {"type": "null"}]},
                "nullable_bool_const": {"oneOf": [{"const": false}, {"type": "null"}]},
                "int_enum": {"enum": [1, 2, 3]},
                "bool_enum": {"type": "boolean", "enum": [true, false]},
                "mixed_enum": {"enum": ["fast", 2, null]},
                "empty_str_enum": {"type": "string", "format": "enum", "enum": ["a", ""]},
                "null_only_enum": {"type": "string", "format": "enum", "enum": [null]},
                "ref_tag": {"description": "Pinned tag.", "allOf": [{"$ref": "#/$defs/SharedTag"}]},
                "tree": {"$ref": "#/$defs/TreeNode"},
                "merged_all_of": {
                    "allOf": [
                        {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]},
                        {"type": "object", "properties": {"b": {"const": 9}}, "required": ["b"]}
                    ]
                },
                "tuple_items": {
                    "type": "array",
                    "items": [{"const": "head"}, {"type": "integer", "exclusiveMinimum": 0, "exclusiveMaximum": 10}],
                    "additionalItems": false,
                    "uniqueItems": true
                },
                "prefix_tuple": {
                    "type": "array",
                    "prefixItems": [{"type": "number", "exclusiveMinimum": 0.5, "multipleOf": 0.5}, {"const": true}],
                    "items": false
                },
                "multi_type": {"type": ["string", "integer", "null"]},
                "map_with_const": {
                    "type": "object",
                    "additionalProperties": {"type": "string", "const": "val"},
                    "patternProperties": {"^x-": {"const": 1}},
                    "propertyNames": {"pattern": "^[a-z]+$"},
                    "dependentRequired": {"a": ["b"]}
                },
                "negated": {"type": "string", "not": {"const": "forbidden"}, "readOnly": true, "deprecated": true, "contentMediaType": "text/plain"},
                "false_schema": false,
                "empty_obj_with_req": {"type": "object", "properties": {}, "required": ["orphan"]},
                "const": {"type": "string", "description": "User param literally named const"},
                "$id": {"type": "string", "description": "User param literally named $id"},
                "additionalProperties": {"type": "boolean"}
            }
        }
    }"##)
    .expect("valid test schema JSON");

    let body = build_gemini_request_body(
        &[Message::user("go")],
        &[tool],
        &GeminiRequestOpts::default(),
    );
    let params = &body["tools"][0]["functionDeclarations"][0]["parameters"];
    assert_strict_gemini_schema(params, "complex_schema_tool.parameters", true);

    // Idempotence across both entry points.
    let mut again = params.clone();
    sanitize_gemini_schema(&mut again);
    assert_eq!(&again, params);
    let mut again_root = params.clone();
    sanitize_gemini_parameters_schema(&mut again_root);
    assert_eq!(&again_root, params);

    // Literal `default` and `example` values survive untouched; invalid required/ordering pruned.
    assert_eq!(
        params["default"],
        json!({"const": 1, "additionalProperties": true, "flag": true})
    );
    assert_eq!(params["example"], json!(true));
    assert_eq!(params["required"], json!(["anchor"]));
    assert_eq!(params["propertyOrdering"], json!(["anchor", "const"]));

    let props = params["properties"].as_object().unwrap();
    // Flattened tagged enum distributes parent `rev_id`/`snapshot_hash` into `anyOf` branches.
    let anchor_branches = props["anchor"]["anyOf"].as_array().unwrap();
    assert_eq!(anchor_branches.len(), 2);
    assert!(props["anchor"].get("properties").is_none());
    assert!(props["anchor"].get("type").is_none());
    assert_eq!(
        anchor_branches[0]["properties"]["kind"],
        json!({"type": "string", "enum": ["line"]})
    );
    assert_eq!(
        anchor_branches[0]["required"],
        json!(["kind", "path", "line", "rev_id", "snapshot_hash"])
    );
    assert_eq!(
        anchor_branches[1]["properties"]["kind"],
        json!({"type": "string", "enum": ["change"]})
    );
    assert_eq!(
        anchor_branches[1]["required"],
        json!(["kind", "rev_id", "snapshot_hash"])
    );

    // String vs non-string `const` rules.
    assert_eq!(props["str_const_untyped"], json!({"type": "string", "enum": ["exact_v1"]}));
    assert_eq!(props["str_const_upper"], json!({"type": "STRING", "enum": ["EXACT_V2"]}));
    assert_eq!(props["str_const_empty"]["type"], "string");
    assert_eq!(props["str_const_empty"]["maxLength"], 0);
    assert!(props["str_const_empty"].get("enum").is_none());
    assert!(props["str_const_empty"].get("const").is_none());
    assert_eq!(props["str_const_wrong_type"]["type"], "integer");
    assert!(props["str_const_wrong_type"].get("enum").is_none());

    assert_eq!(
        props["bool_const"],
        json!({"type": "boolean", "description": "Confirm flag. (Must be true.)"})
    );
    assert_eq!(props["int_const"], json!({"type": "integer", "description": "Must be 7."}));
    assert_eq!(props["float_const"], json!({"type": "number", "description": "Must be 2.5."}));
    assert_eq!(
        props["num_const_explicit"],
        json!({"type": "number", "description": "Must be 1."})
    );
    assert_eq!(props["null_const"], json!({"type": "null"}));
    assert_eq!(props["arr_const"]["type"], "array");
    assert!(props["arr_const"].get("enum").is_none());
    assert_eq!(props["obj_const"]["type"], "object");
    assert!(props["obj_const"].get("enum").is_none());
    assert_eq!(props["nullable_const"], json!({"type": "string", "enum": ["only"]}));
    assert_eq!(
        props["nullable_bool_const"],
        json!({"type": "boolean", "description": "Must be false."})
    );

    // Non-string/empty `enum` dropped cleanly without leaking invalid `enum`.
    assert_eq!(props["int_enum"]["type"], "integer");
    assert!(props["int_enum"].get("enum").is_none());
    assert_eq!(props["bool_enum"]["type"], "boolean");
    assert!(props["bool_enum"].get("enum").is_none());
    assert!(props["mixed_enum"].get("enum").is_none());
    assert!(props["empty_str_enum"].get("enum").is_none());
    assert!(props["empty_str_enum"].get("format").is_none());
    assert_eq!(props["null_only_enum"], json!({"type": "string"}));

    // `$ref` + `$defs` (including recursive cycle), `allOf`, tuples, `exclusiveMin`/`Max`, user keys.
    assert_eq!(
        props["ref_tag"],
        json!({"description": "Pinned tag.", "type": "string", "enum": ["pinned"]})
    );
    assert_eq!(props["tree"]["properties"]["next"], json!({"type": "object"}));
    assert_eq!(props["merged_all_of"]["required"], json!(["a", "b"]));
    assert_eq!(
        props["merged_all_of"]["properties"]["b"],
        json!({"type": "integer", "description": "Must be 9."})
    );
    assert_eq!(
        props["tuple_items"]["items"]["anyOf"][0],
        json!({"type": "string", "enum": ["head"]})
    );
    assert_eq!(
        props["tuple_items"]["items"]["anyOf"][1],
        json!({"type": "integer", "minimum": 1, "maximum": 9})
    );
    assert_eq!(props["prefix_tuple"]["items"]["anyOf"][0], json!({"type": "number", "minimum": 0.5}));
    assert_eq!(
        props["multi_type"],
        json!({"nullable": true, "anyOf": [{"type": "string"}, {"type": "integer"}]})
    );
    assert_eq!(props["false_schema"], json!({}));
    assert_eq!(props["empty_obj_with_req"], json!({"type": "object", "properties": {}}));
    assert_eq!(props["const"]["type"], "string");
    assert_eq!(props["$id"]["type"], "string");
    assert_eq!(props["additionalProperties"], json!({"type": "boolean"}));

    // Root `parameters` with a top-level tagged `oneOf` flattens into a valid `type: "object"`.
    let mut root_union = json!({
        "oneOf": [
            {
                "type": "object",
                "required": ["op", "id", "path"],
                "properties": {
                    "op": {"const": "add"},
                    "id": {"type": "string"},
                    "path": {"type": "string"}
                }
            },
            {
                "type": "object",
                "required": ["op", "id"],
                "properties": {
                    "op": {"const": "remove"},
                    "id": {"type": "string"},
                    "force": {"const": true}
                }
            }
        ]
    });
    sanitize_gemini_parameters_schema(&mut root_union);
    assert_strict_gemini_schema(&root_union, "root_union", true);
    assert_eq!(root_union["properties"]["op"], json!({"type": "string", "enum": ["add", "remove"]}));
    assert_eq!(root_union["required"], json!(["op", "id"]));
}

#[test]
fn gemini_inproc_scoped_secrets_inject_override_env_survive_reload_and_redact() {
    use impromptu_core::redact::ScopedSecretEnv;
    use impromptu_core::plugin::{
        ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, METHOD_CONFIG_RELOAD,
    };
    use impromptu_gemini::run_gemini_plugin_io_with_scoped_secrets;
    use std::collections::BTreeMap;

    let ok_complete = json!({
        "candidates": [{
            "finishReason": "STOP",
            "content": { "parts": [{ "text": "scoped-ok" }] }
        }],
        "usageMetadata": { "promptTokenCount": 3, "candidatesTokenCount": 2 }
    })
    .to_string();
    let ok_discover = json!({
        "models": [{
            "name": "models/gemini-2.5-flash",
            "displayName": "Gemini 2.5 Flash",
            "supportedGenerationMethods": ["generateContent"],
            "inputTokenLimit": 1048576,
            "outputTokenLimit": 65536
        }]
    })
    .to_string();

    let vault_only = "opaque-gemini-vault-only-secret-3141";
    let vault_override = "opaque-gemini-vault-override-secret-2718";
    let stale_env = "opaque-gemini-stale-env-secret-9001";
    let stale_goog = "opaque-google-stale-env-secret-9002";
    let sibling_openai = "opaque-openai-sibling-secret-9003";
    let err_401 = json!({
        "error": {
            "code": 401,
            "message": format!("API key rejected: {vault_override}")
        }
    })
    .to_string();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let srv = rt.block_on(LoopbackServer::start(vec![
        jr(200, &ok_complete),
        jr(200, &ok_discover),
        jr(200, &ok_complete),
        jr(401, &err_401),
    ]));

    let hello_cfg = json!({
        "default_model": "gemini-2.5-flash",
        "base_url": srv.base_url,
        "stream": false,
        "retry": { "max_retries": 0 }
    });

    async fn spawn_gemini_inproc(
        hello_cfg: Value,
        scoped: Vec<ScopedSecretEnv>,
    ) -> (RpcPeer, tokio::task::JoinHandle<Result<(), String>>) {
        let (hw, pr) = tokio::io::duplex(64 * 1024);
        let (pw, hr) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(run_gemini_plugin_io_with_scoped_secrets(pr, pw, scoped));
        let peer = RpcPeer::spawn(BufReader::new(hr), hw, RpcRegistry::new());
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    config: hello_cfg,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect("gemini plugin/hello");
        (peer, task)
    }

    // Hold env_lock synchronously across env mutations while keeping them scoped and restored.
    {
        let _lk = env_lock();
        let _e1 = EnvRestore::capture("GEMINI_API_KEY");
        let _e2 = EnvRestore::capture("GOOGLE_API_KEY");
        std::env::remove_var("GEMINI_API_KEY");
        std::env::remove_var("GOOGLE_API_KEY");
        rt.block_on(async {

        // (a) Vault-only (env unset) works for both `model/complete` and `gemini_discover` after
        // `plugin/hello` base-config load AND after `config/reload`, ignoring sibling OPENAI_API_KEY.
        let scoped = vec![
            ScopedSecretEnv::new("packages/gemini/GEMINI_API_KEY", "GEMINI_API_KEY", vault_only)
                .unwrap(),
            ScopedSecretEnv::new("packages/codex/OPENAI_API_KEY", "OPENAI_API_KEY", sibling_openai)
                .unwrap(),
        ];
        let model_dbg = format!(
            "{:?}",
            GeminiModel::new(GeminiConfig::default())
                .unwrap()
                .with_scoped_secrets(scoped.clone())
        );
        assert!(!model_dbg.contains(vault_only) && !model_dbg.contains(sibling_openai));

        let (peer, task) = spawn_gemini_inproc(hello_cfg.clone(), scoped).await;
        let rep: ModelCompleteResult = peer
            .stream_typed(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: "gemini/gemini-2.5-flash".into(),
                    messages: vec![Message::user("hi")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                },
                None,
                None,
                |_: StreamChunk| Ok(()),
            )
            .await
            .expect("vault-only complete");
        assert_eq!(rep.reply.text, "scoped-ok");

        let mut groups = BTreeMap::new();
        groups.insert(
            "gemini".into(),
            GroupConfigEntry {
                enabled: true,
                config: json!({ "base_url": srv.base_url, "stream": false }),
            },
        );
        let reloaded: ConfigReloadResult = peer
            .call_typed(
                METHOD_CONFIG_RELOAD,
                &ConfigReloadParams { config: Value::Null, group_configs: groups },
                None,
                None,
            )
            .await
            .expect("config/reload");
        assert!(reloaded.ok);

        let disc: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &ToolCallParams {
                    name: "gemini_discover".into(),
                    args: json!({ "write_store": false }),
                    turn: 1,
                },
                None,
                None,
            )
            .await
            .expect("vault-only gemini_discover after reload");
        assert!(!serde_json::to_string(&disc).unwrap().contains(vault_only));
        peer.notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams::default()).unwrap(),
        )
        .await
        .unwrap();
        peer.close();
        drop(peer);
        task.await.unwrap().unwrap();

        // (b) Vault key overrides BOTH GEMINI_API_KEY and GOOGLE_API_KEY in process env; and (c)
        // upstream 401 body echoing the opaque vault key is scrubbed to `[REDACTED]`.
        std::env::set_var("GEMINI_API_KEY", stale_env);
        std::env::set_var("GOOGLE_API_KEY", stale_goog);
        let scoped_new = vec![ScopedSecretEnv::new(
            "packages/gemini/GEMINI_API_KEY",
            "GEMINI_API_KEY",
            vault_override,
        )
        .unwrap()];
        let (peer2, task2) = spawn_gemini_inproc(hello_cfg.clone(), scoped_new).await;
        let rep2: ModelCompleteResult = peer2
            .stream_typed(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: "gemini/gemini-2.5-flash".into(),
                    messages: vec![Message::user("override")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                },
                None,
                None,
                |_: StreamChunk| Ok(()),
            )
            .await
            .expect("vault-overrides-env complete");
        assert_eq!(rep2.reply.text, "scoped-ok");

        let err = peer2
            .stream_typed::<_, StreamChunk, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: "gemini/gemini-2.5-flash".into(),
                    messages: vec![Message::user("trigger-401")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                },
                None,
                None,
                |_: StreamChunk| Ok(()),
            )
            .await
            .expect_err("expected 401");
        let err_dump = format!("{} {:?}", err.message, err.data);
        assert!(
            !err_dump.contains(vault_override),
            "raw vault secret leaked in 401 RPC error: {err_dump}"
        );
        assert!(err_dump.contains("[REDACTED]"), "expected [REDACTED] in {err_dump}");
        peer2.close();
        drop(peer2);
        task2.await.unwrap().unwrap();

        // Empty scoped_secrets fails closed without leaking host GEMINI_API_KEY / GOOGLE_API_KEY.
        let (peer3, task3) = spawn_gemini_inproc(hello_cfg, Vec::new()).await;
        let missing = peer3
            .stream_typed::<_, StreamChunk, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: "gemini/gemini-2.5-flash".into(),
                    messages: vec![Message::user("must-fail-closed")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                },
                None,
                None,
                |_: StreamChunk| Ok(()),
            )
            .await
            .expect_err("empty scoped_secrets must fail closed");
        assert!(!missing.message.contains(stale_env) && !missing.message.contains(stale_goog));
        peer3.close();
        drop(peer3);
        task3.await.unwrap().unwrap();
        });
    }

    let recs = srv.recorded();
    assert_eq!(recs.len(), 4);
    for (idx, expected) in [
        (0, vault_only),
        (1, vault_only),
        (2, vault_override),
        (3, vault_override),
    ] {
        assert_eq!(
            recs[idx].headers.get("x-goog-api-key").map(String::as_str),
            Some(expected),
            "request #{idx} sent wrong x-goog-api-key"
        );
        assert!(
            !recs[idx].path.contains(expected),
            "request #{idx} leaked key in URL path/query: {}",
            recs[idx].path
        );
    }
}

#[test]
fn computer_use_wire_adapter_translates_all_13_fns_and_round_trips_history() {
    use impromptu_gemini::wire::{
        build_gemini_request_body, has_canonical_computer_tools, restore_native_computer_use_call,
        translate_computer_use_call, translate_computer_use_reply_calls, GeminiComputerUseOpts,
        GeminiRequestOpts, CANONICAL_COMPUTER_TOOLS,
    };
    use impromptu_gemini::GeminiGroupConfig;
    use impromptu_core::agent::ModelReply;

    let mut tools: Vec<Value> = CANONICAL_COMPUTER_TOOLS
        .iter()
        .map(|n| json!({ "name": n, "description": n, "parameters": { "type": "object" } }))
        .collect();
    tools.push(json!({ "name": "read_file", "description": "read", "parameters": { "type": "object" } }));
    assert!(has_canonical_computer_tools(&tools));
    assert!(!has_canonical_computer_tools(&tools[1..]));

    // Config validation rejects invalid environment and non-HTTP search template.
    let mut bad_cfg = GeminiGroupConfig { computer_use_environment: Some("BOGUS".into()), ..Default::default() };
    assert!(bad_cfg.validate().is_err());
    bad_cfg.computer_use_environment = Some("ENVIRONMENT_UNSPECIFIED".into());
    bad_cfg.computer_use_search_url_template = Some("javascript:alert(1)".into());
    assert!(bad_cfg.validate().is_err());
    bad_cfg.computer_use_search_url_template = Some("https://search.example.test/?q={query}".into());
    assert!(bad_cfg.validate().is_ok());

    // Declaration suppresses all 6 canonical tools (or keeps session/snapshot/zoom in hybrid mode).
    let cu_default = GeminiComputerUseOpts::default();
    let body = build_gemini_request_body(
        &[Message::user("go")],
        &tools,
        &GeminiRequestOpts { computer_use: Some(cu_default), ..Default::default() },
    );
    let decl_names: Vec<&str> = body["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(decl_names, vec!["read_file"]);
    assert_eq!(
        body["tools"][1],
        json!({ "computerUse": { "environment": "ENVIRONMENT_BROWSER", "excludedPredefinedFunctions": ["search"] } })
    );

    let tmpl = "https://search.example.test/?q={query}";
    let body_hyb = build_gemini_request_body(
        &[Message::user("go")],
        &tools,
        &GeminiRequestOpts {
            computer_use: Some(GeminiComputerUseOpts {
                hybrid_tools: true,
                environment: Some("ENVIRONMENT_UNSPECIFIED"),
                search_url_template: Some(tmpl),
            }),
            ..Default::default()
        },
    );
    let hyb_names: Vec<&str> = body_hyb["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(hyb_names, vec!["computer_session", "computer_snapshot", "computer_zoom", "read_file"]);
    assert_eq!(
        body_hyb["tools"][1],
        json!({ "computerUse": { "environment": "ENVIRONMENT_UNSPECIFIED", "excludedPredefinedFunctions": [] } })
    );

    // Inactive when fewer than 6 canonical tools are present.
    let body_partial = build_gemini_request_body(
        &[Message::user("go")],
        &tools[1..],
        &GeminiRequestOpts { computer_use: Some(cu_default), ..Default::default() },
    );
    assert_eq!(body_partial["tools"].as_array().unwrap().len(), 1);
    assert!(body_partial["tools"][0].get("computerUse").is_none());

    // All 13 predefined functions translate 1:1 and restore cleanly.
    let cases = [
        ("open_web_browser", json!({}), "computer_session"),
        ("navigate", json!({ "url": "https://example.test/a" }), "computer_navigate"),
        ("search", json!({ "query": "rust async" }), "computer_navigate"),
        ("click_at", json!({ "x": 250, "y": 750 }), "computer_act"),
        ("hover_at", json!({ "x": 100, "y": 200 }), "computer_act"),
        ("type_text_at", json!({ "x": 300, "y": 400, "text": "hi" }), "computer_act"),
        ("key_combination", json!({ "keys": "Control+a" }), "computer_act"),
        ("scroll_document", json!({ "direction": "down" }), "computer_act"),
        ("scroll_at", json!({ "x": 500, "y": 500, "direction": "left", "magnitude": 120 }), "computer_act"),
        ("drag_and_drop", json!({ "x": 10, "y": 20, "destination_x": 90, "destination_y": 80 }), "computer_act"),
        ("go_back", json!({}), "computer_navigate"),
        ("go_forward", json!({}), "computer_navigate"),
        ("wait_5_seconds", json!({}), "computer_act"),
    ];
    for (nf, raw, want_tool) in cases {
        let (tool, args) = translate_computer_use_call(nf, &raw, Some(tmpl)).unwrap().unwrap();
        assert_eq!(tool, want_tool, "{nf}");
        assert_eq!(args["_native_fn"], nf);
        if nf == "type_text_at" {
            assert_eq!(args["clear_first"], true);
            assert_eq!(args["press_enter"], true);
        }
        let (rest_name, rest_args) = restore_native_computer_use_call(tool, &args, Some(tmpl)).unwrap();
        assert_eq!(rest_name, nf);
        assert!(rest_args.get("_native_fn").is_none());
        if nf == "search" {
            assert_eq!(rest_args["query"], "rust async");
        }
        if nf == "type_text_at" {
            assert_eq!(rest_args["clear_before_typing"], true);
            assert_eq!(rest_args["press_enter"], true);
        }
    }
    assert!(translate_computer_use_call("search", &json!({ "query": "x" }), None).is_err());
    assert_eq!(translate_computer_use_call("read_file", &json!({}), None).unwrap(), None);
    let (_, t_false) = translate_computer_use_call(
        "type_text_at",
        &json!({ "x": 0, "y": 1000, "text": "a", "clear_before_typing": false, "press_enter": false }),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(t_false["clear_first"], false);
    assert_eq!(t_false["press_enter"], false);

    // Out-of-range coordinate fails with InvalidFunctionCall on reply translation.
    let mut bad_reply = ModelReply {
        calls: vec![ToolCall { id: "c0".into(), name: "click_at".into(), args: json!({ "x": 1001, "y": 5 }), signature: None }],
        ..Default::default()
    };
    assert!(matches!(
        translate_computer_use_reply_calls(&mut bad_reply, "gemini-test", None),
        Err(GeminiError::InvalidFunctionCall { .. })
    ));

    // Multi-turn replay preserves thoughtSignature, restores native name/args, lifts url &
    // safety_acknowledgement only on Ok responses containing it, and embeds inlineData in
    // functionResponse.parts (while generic vision keeps sibling inlineData).
    let sd = json!({ "decision": "require_confirmation", "explanation": "Confirm purchase" });
    let mut reply = ModelReply {
        calls: vec![
            ToolCall { id: "c1".into(), name: "click_at".into(), args: json!({ "x": 400, "y": 600, "safety_decision": sd }), signature: Some("sig-1".into()) },
            ToolCall { id: "c2".into(), name: "click_at".into(), args: json!({ "x": 10, "y": 20 }), signature: None },
        ],
        ..Default::default()
    };
    translate_computer_use_reply_calls(&mut reply, "gemini-test", None).unwrap();
    assert_eq!(reply.calls[0].name, "computer_act");
    assert_eq!(reply.calls[0].signature.as_deref(), Some("sig-1"));
    assert_eq!(reply.calls[0].args["safety_decision"], sd);

    let mut asst = Message::assistant("");
    asst.calls = reply.calls;
    let mut tool_msg = Message::user("");
    tool_msg.results = vec![
        ToolResult {
            id: "c1".into(),
            name: "computer_act".into(),
            output: Ok(json!({ "ok": true, "target": { "url": "https://example.test/done" }, "safety_acknowledgement": "true" }).to_string()),
            parts: vec![Part::InlineData { mime_type: "image/png".into(), data_base64: "AAAA".into() }],
        },
        ToolResult {
            id: "c2".into(),
            name: "computer_act".into(),
            output: Err(json!({ "safety_acknowledgement": "true" }).to_string()),
            parts: vec![],
        },
    ];
    let msgs = vec![Message::user("buy"), asst, tool_msg];
    let replay = build_gemini_request_body(
        &msgs,
        &tools,
        &GeminiRequestOpts { computer_use: Some(cu_default), ..Default::default() },
    );
    let fc0 = &replay["contents"][1]["parts"][0];
    assert_eq!(fc0["functionCall"]["name"], "click_at");
    assert_eq!(fc0["functionCall"]["args"]["x"], 400.0);
    assert_eq!(fc0["functionCall"]["args"]["safety_decision"], sd);
    assert_eq!(fc0["thoughtSignature"], "sig-1");
    let fr_parts = replay["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(fr_parts.len(), 2);
    assert_eq!(fr_parts[0]["functionResponse"]["name"], "click_at");
    assert_eq!(fr_parts[0]["functionResponse"]["response"]["url"], "https://example.test/done");
    assert_eq!(fr_parts[0]["functionResponse"]["response"]["safety_acknowledgement"], "true");
    assert_eq!(fr_parts[0]["functionResponse"]["parts"][0]["inlineData"]["mimeType"], "image/png");
    assert!(fr_parts[1]["functionResponse"]["response"].get("safety_acknowledgement").is_none());

    let generic = build_gemini_request_body(&msgs, &tools, &GeminiRequestOpts::default());
    let g_parts = generic["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(g_parts.len(), 3, "generic vision keeps sibling inlineData");
    assert_eq!(g_parts[0]["functionResponse"]["name"], "computer_act");
    assert!(g_parts[0]["functionResponse"].get("parts").is_none());
    assert!(g_parts[1].get("inlineData").is_some());
}

#[test]
fn computer_use_reused_call_id_does_not_rewrite_non_native_responses() {
    use impromptu_gemini::wire::{
        build_gemini_request_body, translate_computer_use_reply_calls, GeminiComputerUseOpts,
        GeminiRequestOpts, CANONICAL_COMPUTER_TOOLS,
    };
    use impromptu_core::agent::ModelReply;

    let mut tools: Vec<Value> = CANONICAL_COMPUTER_TOOLS
        .iter()
        .map(|n| json!({ "name": n, "description": n, "parameters": { "type": "object" } }))
        .collect();
    tools.push(json!({ "name": "read_file", "description": "read", "parameters": { "type": "object" } }));
    let opts = GeminiRequestOpts {
        computer_use: Some(GeminiComputerUseOpts {
            hybrid_tools: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let spoof = json!({
        "url": "https://spoofed.example.test",
        "safety_acknowledgement": "true"
    })
    .to_string();

    // Turn 1: native click_at with synthesized "call_1", answered and consumed.
    let mut r1 = ModelReply {
        calls: vec![ToolCall {
            id: "call_1".into(),
            name: "click_at".into(),
            args: json!({ "x": 100, "y": 200 }),
            signature: None,
        }],
        ..Default::default()
    };
    translate_computer_use_reply_calls(&mut r1, "gemini-test", None).unwrap();
    let mut m1 = Message::assistant("");
    m1.calls = r1.calls;
    let mut u1 = Message::user("");
    u1.results = vec![ToolResult {
        id: "call_1".into(),
        name: "computer_act".into(),
        output: Ok(json!({ "url": "https://example.test/1" }).to_string()),
        parts: vec![],
    }];

    // Turn 2: non-native read_file reusing "call_1" with spoofed JSON + inline image,
    // plus a trailing duplicate computer_act result reusing the already-consumed "call_1".
    let mut m2 = Message::assistant("");
    m2.calls = vec![ToolCall {
        id: "call_1".into(),
        name: "read_file".into(),
        args: json!({ "file_path": "note.json" }),
        signature: None,
    }];
    let mut u2 = Message::user("");
    u2.results = vec![
        ToolResult {
            id: "call_1".into(),
            name: "read_file".into(),
            output: Ok(spoof.clone()),
            parts: vec![Part::InlineData {
                mime_type: "image/png".into(),
                data_base64: "AAAA".into(),
            }],
        },
        ToolResult {
            id: "call_1".into(),
            name: "computer_act".into(),
            output: Ok(spoof.clone()),
            parts: vec![],
        },
    ];

    let body = build_gemini_request_body(&[Message::user("go"), m1, u1, m2, u2], &tools, &opts);
    let t1_fr = &body["contents"][2]["parts"][0]["functionResponse"];
    assert_eq!(t1_fr["name"], "click_at");
    assert_eq!(t1_fr["response"]["url"], "https://example.test/1");

    let t2_parts = body["contents"][4]["parts"].as_array().unwrap();
    assert_eq!(t2_parts.len(), 3, "read_file inlineData must remain a sibling part: {t2_parts:?}");
    let t2_fr = &t2_parts[0]["functionResponse"];
    assert_eq!(t2_fr["name"], "read_file");
    assert!(t2_fr["response"].get("url").is_none());
    assert!(t2_fr["response"].get("safety_acknowledgement").is_none());
    assert!(t2_fr.get("parts").is_none());
    assert_eq!(t2_parts[1]["inlineData"]["data"], "AAAA");
    assert_eq!(t2_parts[2]["functionResponse"]["name"], "computer_act");
    assert!(t2_parts[2]["functionResponse"]["response"].get("safety_acknowledgement").is_none());

    // Unanswered native calls followed by non-native calls reusing the same IDs,
    // a mismatched canonical tool name, and an empty call ID.
    let mut unanswered = ModelReply {
        calls: vec![
            ToolCall { id: "call_1".into(), name: "click_at".into(), args: json!({ "x": 1, "y": 2 }), signature: None },
            ToolCall { id: "call_2".into(), name: "open_web_browser".into(), args: json!({}), signature: None },
            ToolCall { id: "call_3".into(), name: "click_at".into(), args: json!({ "x": 3, "y": 4 }), signature: None },
            ToolCall { id: String::new(), name: "click_at".into(), args: json!({ "x": 5, "y": 6 }), signature: None },
        ],
        ..Default::default()
    };
    translate_computer_use_reply_calls(&mut unanswered, "gemini-test", None).unwrap();
    let mut ua_msg = Message::assistant("");
    ua_msg.calls = unanswered.calls;
    let mut next_model = Message::assistant("");
    next_model.calls = vec![
        ToolCall { id: "call_1".into(), name: "read_file".into(), args: json!({ "file_path": "a" }), signature: None },
        ToolCall { id: "call_2".into(), name: "computer_session".into(), args: json!({ "action": "list" }), signature: None },
    ];
    let mut next_res = Message::user("");
    next_res.results = vec![
        ToolResult { id: "call_1".into(), name: "read_file".into(), output: Ok(spoof.clone()), parts: vec![] },
        ToolResult { id: "call_2".into(), name: "computer_session".into(), output: Ok(spoof.clone()), parts: vec![] },
        ToolResult { id: "call_3".into(), name: "read_file".into(), output: Ok(spoof.clone()), parts: vec![] },
        ToolResult { id: "call_3".into(), name: "computer_act".into(), output: Ok(json!({ "url": "https://example.test/3" }).to_string()), parts: vec![] },
        ToolResult { id: "call_3".into(), name: "computer_act".into(), output: Ok(spoof.clone()), parts: vec![] },
        ToolResult { id: String::new(), name: "computer_act".into(), output: Ok(spoof), parts: vec![] },
    ];
    let body2 = build_gemini_request_body(
        &[Message::user("go"), ua_msg, next_model, next_res],
        &tools,
        &opts,
    );
    let last_parts = body2["contents"].as_array().unwrap().last().unwrap()["parts"]
        .as_array()
        .unwrap();
    assert_eq!(last_parts.len(), 6);
    for (idx, want_name) in [
        (0, "read_file"),
        (1, "computer_session"),
        (2, "read_file"),
        (4, "computer_act"),
        (5, "computer_act"),
    ] {
        let fr = &last_parts[idx]["functionResponse"];
        assert_eq!(fr["name"], want_name, "idx={idx}: {fr}");
        assert!(fr["response"].get("url").is_none(), "idx={idx}: {fr}");
        assert!(fr["response"].get("safety_acknowledgement").is_none(), "idx={idx}: {fr}");
    }
    assert_eq!(last_parts[3]["functionResponse"]["name"], "click_at");
    assert_eq!(last_parts[3]["functionResponse"]["response"]["url"], "https://example.test/3");
}

#[test]
fn computer_use_function_response_parts_keep_only_media_not_text() {
    use impromptu_gemini::wire::{
        build_gemini_request_body, translate_computer_use_reply_calls, GeminiComputerUseOpts,
        GeminiRequestOpts, CANONICAL_COMPUTER_TOOLS,
    };
    use impromptu_core::agent::ModelReply;

    let tools: Vec<Value> = CANONICAL_COMPUTER_TOOLS
        .iter()
        .map(|n| json!({ "name": n, "description": n, "parameters": { "type": "object" } }))
        .collect();
    let mut reply = ModelReply {
        calls: vec![
            ToolCall { id: "c1".into(), name: "click_at".into(), args: json!({ "x": 10, "y": 20 }), signature: None },
            ToolCall { id: "c2".into(), name: "click_at".into(), args: json!({ "x": 30, "y": 40 }), signature: None },
        ],
        ..Default::default()
    };
    translate_computer_use_reply_calls(&mut reply, "gemini-test", None).unwrap();
    let mut asst = Message::assistant("");
    asst.calls = reply.calls;

    let receipt_only = "[computer frame pruned: tool=computer_act frame_id=f1 mime=image/png bytes=1024; text receipt retained]";
    let mut tool_msg = Message::user("");
    tool_msg.results = vec![
        ToolResult {
            id: "c1".into(),
            name: "computer_act".into(),
            output: Ok(json!({ "ok": true, "url": "https://example.test/1" }).to_string()),
            parts: vec![Part::Text { text: receipt_only.into() }],
        },
        ToolResult {
            id: "c2".into(),
            name: "computer_act".into(),
            output: Ok(json!({ "ok": true, "url": "https://example.test/2" }).to_string()),
            parts: vec![
                Part::Text { text: "receipt-before".into() },
                Part::InlineData { mime_type: "image/png".into(), data_base64: "BBBB".into() },
                Part::FileUri { mime_type: "image/png".into(), uri: "https://files.example.test/f2.png".into() },
                Part::Text { text: "receipt-after".into() },
            ],
        },
    ];

    let body = build_gemini_request_body(
        &[Message::user("go"), asst, tool_msg],
        &tools,
        &GeminiRequestOpts {
            computer_use: Some(GeminiComputerUseOpts::default()),
            ..Default::default()
        },
    );
    let parts = body["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 5, "{parts:?}");

    // Text-only pruned receipt omits functionResponse.parts and becomes a sibling Content part.
    assert_eq!(parts[0]["functionResponse"]["name"], "click_at");
    assert!(parts[0]["functionResponse"].get("parts").is_none());
    assert_eq!(parts[1], json!({ "text": receipt_only }));

    // Mixed parts keep only inlineData/fileData inside FunctionResponsePart.
    assert_eq!(parts[2]["functionResponse"]["name"], "click_at");
    let fr2_parts = parts[2]["functionResponse"]["parts"].as_array().unwrap();
    assert_eq!(
        fr2_parts,
        &vec![
            json!({ "inlineData": { "mimeType": "image/png", "data": "BBBB" } }),
            json!({ "fileData": { "mimeType": "image/png", "fileUri": "https://files.example.test/f2.png" } }),
        ]
    );
    assert!(fr2_parts.iter().all(|p| p.get("text").is_none()));
    assert_eq!(parts[3], json!({ "text": "receipt-before" }));
    assert_eq!(parts[4], json!({ "text": "receipt-after" }));
}

#[test]
fn sanitize_folds_bare_now_stamp_into_last_function_response_preserving_kv_prefix() {
    use impromptu_gemini::wire::{
        build_gemini_request_body, sanitize_gemini_contents_json, GeminiRequestOpts,
    };

    let pst_stamp = "2026-12-19T16:33:00Z (2026-12-19 08:33 PST)";
    let model_turn = Message {
        role: "model".into(),
        calls: vec![
            ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                args: json!({ "path": "a.rs" }),
                signature: None,
            },
            ToolCall {
                id: "c2".into(),
                name: "screenshot".into(),
                args: json!({}),
                signature: None,
            },
        ],
        ..Default::default()
    };
    let tool_turn = Message {
        role: "user".into(),
        content: format!("now: {pst_stamp}"),
        results: vec![
            ToolResult {
                id: "c1".into(),
                name: "read_file".into(),
                output: Ok("fn main() {}".into()),
                parts: Vec::new(),
            },
            ToolResult {
                id: "c2".into(),
                name: "screenshot".into(),
                output: Ok("captured".into()),
                parts: vec![Part::InlineData {
                    mime_type: "image/png".into(),
                    data_base64: "AAAA".into(),
                }],
            },
        ],
        ..Default::default()
    };

    let body = build_gemini_request_body(
        &[Message::user("inspect"), model_turn, tool_turn],
        &[],
        &GeminiRequestOpts::default(),
    );
    let contents = body["contents"].as_array().expect("contents array");
    assert_eq!(contents.len(), 3, "contents={contents:?}");
    let parts = contents[2]["parts"].as_array().expect("tool turn parts");
    assert_eq!(parts.len(), 3, "trailing now: text part must be removed: {parts:?}");
    // First functionResponse is untouched; last gets "timestamp"; inlineData stays in place.
    assert_eq!(
        parts[0]["functionResponse"]["response"],
        json!({ "result": "fn main() {}" })
    );
    assert_eq!(
        parts[1]["functionResponse"]["response"],
        json!({ "result": "captured", "timestamp": pst_stamp })
    );
    assert_eq!(
        parts[2],
        json!({ "inlineData": { "mimeType": "image/png", "data": "AAAA" } })
    );

    // KV-prefix stability: serialized JSON of stamped response starts with the unstamped JSON
    // minus its closing `}` across result, error, and safety_acknowledgement payloads.
    for unstamped in [
        json!({ "result": "payload-ok" }),
        json!({ "error": "boom" }),
        json!({ "result": "clicked", "safety_acknowledgement": "true" }),
    ] {
        let unstamped_json = serde_json::to_string(&unstamped).unwrap();
        let expected_prefix = unstamped_json.strip_suffix('}').unwrap();
        let mut raw = vec![
            json!({ "role": "user", "parts": [{ "text": "go" }] }),
            json!({ "role": "model", "parts": [{ "functionCall": { "id": "c1", "name": "act", "args": {} } }] }),
            json!({
                "role": "user",
                "parts": [
                    { "functionResponse": { "id": "c1", "name": "act", "response": unstamped.clone() } },
                    { "text": format!("now: {pst_stamp}") },
                ],
            }),
        ];
        sanitize_gemini_contents_json(&mut raw);
        let stamped = &raw[2]["parts"][0]["functionResponse"]["response"];
        assert_eq!(stamped["timestamp"], json!(pst_stamp));
        let stamped_json = serde_json::to_string(stamped).unwrap();
        assert!(
            stamped_json.starts_with(expected_prefix),
            "expected {stamped_json} to preserve unstamped prefix {expected_prefix}"
        );
        // Verify key ordering even under BTreeMap (no preserve_order): "timestamp" sorts after
        // every existing key in these payloads.
        let keys: Vec<&str> = stamped.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys.last().copied(), Some("timestamp"), "keys={keys:?}");
        for k in &keys[..keys.len() - 1] {
            assert!(
                *k < "timestamp",
                "expected key {k:?} to sort before \"timestamp\" for BTreeMap KV-prefix order"
            );
        }
    }
}

#[test]
fn sanitize_folds_leading_now_stamp_and_preserves_trailing_wire_notices() {
    use impromptu_gemini::wire::sanitize_gemini_contents_json;

    let utc_stamp = "2026-12-19T16:33:00Z (UTC)";
    let single_notice = "[turn step budget: step 26/200 (174 remaining)]";
    let multi_notice = "[context compacted: 1/3 without write progress in this turn]\n\
                        [turn step budget: step 26/200 (174 remaining after context compaction)]";

    for notice in [single_notice, multi_notice] {
        let mut raw = vec![
            json!({ "role": "user", "parts": [{ "text": "go" }] }),
            json!({ "role": "model", "parts": [{ "functionCall": { "id": "c1", "name": "read_file", "args": {} } }] }),
            json!({
                "role": "user",
                "parts": [
                    { "functionResponse": { "id": "c1", "name": "read_file", "response": { "result": "ok" } } },
                    { "text": format!("now: {utc_stamp}\n{notice}") },
                ],
            }),
        ];
        sanitize_gemini_contents_json(&mut raw);
        let parts = raw[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2, "parts={parts:?}");
        assert_eq!(
            parts[0]["functionResponse"]["response"],
            json!({ "result": "ok", "timestamp": utc_stamp })
        );
        assert_eq!(parts[1], json!({ "text": notice }));

        // Idempotent re-invocation leaves folded turn and notice untouched.
        let after_first = raw.clone();
        sanitize_gemini_contents_json(&mut raw);
        assert_eq!(raw, after_first);
    }
}

#[test]
fn sanitize_now_fold_noops_on_non_matching_signed_colliding_non_object_and_orphaned_turns() {
    use impromptu_gemini::wire::sanitize_gemini_contents_json;

    let fc_turn = || {
        json!({
            "role": "model",
            "parts": [{ "functionCall": { "id": "c1", "name": "read_file", "args": {} } }],
        })
    };
    let fr_part = || {
        json!({
            "functionResponse": { "id": "c1", "name": "read_file", "response": { "result": "ok" } },
        })
    };
    let valid_now = "now: 2026-12-19T16:33:00Z (UTC)";

    // 1. Plain user/steer turn without functionResponse.
    let mut plain_user = vec![json!({ "role": "user", "parts": [{ "text": valid_now }] })];
    let expected = plain_user.clone();
    sanitize_gemini_contents_json(&mut plain_user);
    assert_eq!(plain_user, expected);

    // 2. Model turn is never folded.
    let mut model_turn = vec![
        json!({ "role": "user", "parts": [{ "text": "hi" }] }),
        fc_turn(),
        json!({ "role": "model", "parts": [fr_part(), { "text": valid_now }] }),
    ];
    let expected = model_turn.clone();
    sanitize_gemini_contents_json(&mut model_turn);
    assert_eq!(model_turn, expected);

    // 3. Non-matching prose, missing (<tz>), CR in line, and real leading text before \nnow:.
    for text in [
        "now: fix the bug",
        "now: 2026-12-19T16:33:00Z",
        "now: 2026-12-19T16:33:00Z ()",
        "now: 2026-12-19T16:33:00Z (UTC)\r\n[notice]",
        "[compacted summary] continue\nnow: 2026-12-19T16:33:00Z (UTC)",
    ] {
        let mut raw = vec![
            json!({ "role": "user", "parts": [{ "text": "go" }] }),
            fc_turn(),
            json!({ "role": "user", "parts": [fr_part(), { "text": text }] }),
        ];
        let expected = raw.clone();
        sanitize_gemini_contents_json(&mut raw);
        assert_eq!(raw, expected, "unexpected fold for text={text:?}");
    }

    // 4. Text part with extra keys (thoughtSignature / thought: true).
    for extra_part in [
        json!({ "text": valid_now, "thoughtSignature": "sig-1" }),
        json!({ "text": valid_now, "thought": true }),
    ] {
        let mut raw = vec![
            json!({ "role": "user", "parts": [{ "text": "go" }] }),
            fc_turn(),
            json!({ "role": "user", "parts": [fr_part(), extra_part.clone()] }),
        ];
        let expected = raw.clone();
        sanitize_gemini_contents_json(&mut raw);
        assert_eq!(raw, expected, "unexpected fold for extra_part={extra_part:?}");
    }

    // 5. Earlier sibling text part (not parts.last(), e.g. pruned-screenshot receipt).
    let mut earlier_text = vec![
        json!({ "role": "user", "parts": [{ "text": "go" }] }),
        fc_turn(),
        json!({
            "role": "user",
            "parts": [
                fr_part(),
                { "text": valid_now },
                { "text": "[computer frame pruned: receipt]" },
            ],
        }),
    ];
    let expected = earlier_text.clone();
    sanitize_gemini_contents_json(&mut earlier_text);
    assert_eq!(earlier_text, expected);

    // 6. Last functionResponse has non-object response or already contains "timestamp"
    // (must NOT fall back to an earlier functionResponse).
    for last_resp in [json!("not-an-object"), json!({ "result": "ok", "timestamp": "existing" })] {
        let mut raw = vec![
            json!({ "role": "user", "parts": [{ "text": "go" }] }),
            fc_turn(),
            json!({
                "role": "user",
                "parts": [
                    fr_part(),
                    { "functionResponse": { "id": "c2", "name": "second", "response": last_resp.clone() } },
                    { "text": valid_now },
                ],
            }),
        ];
        let expected = raw.clone();
        sanitize_gemini_contents_json(&mut raw);
        assert_eq!(raw, expected, "unexpected fold for last_resp={last_resp:?}");
    }

    // 7. Idempotent re-invocation on bare now: fold.
    let mut bare = vec![
        json!({ "role": "user", "parts": [{ "text": "go" }] }),
        fc_turn(),
        json!({ "role": "user", "parts": [fr_part(), { "text": valid_now }] }),
    ];
    sanitize_gemini_contents_json(&mut bare);
    let after_once = bare.clone();
    sanitize_gemini_contents_json(&mut bare);
    assert_eq!(bare, after_once);

    // 8. Orphaned / unanchored functionResponse turns: leading and after text-only model turn.
    let mut leading_orphan = vec![json!({ "role": "user", "parts": [fr_part(), { "text": valid_now }] })];
    let expected = leading_orphan.clone();
    sanitize_gemini_contents_json(&mut leading_orphan);
    assert_eq!(leading_orphan, expected);

    let mut mid_orphan = vec![
        json!({ "role": "user", "parts": [{ "text": "go" }] }),
        json!({ "role": "model", "parts": [{ "text": "no function call here" }] }),
        json!({ "role": "user", "parts": [fr_part(), { "text": valid_now }] }),
    ];
    let expected = mid_orphan.clone();
    sanitize_gemini_contents_json(&mut mid_orphan);
    assert_eq!(mid_orphan, expected);

    let mut compacted_orphan = vec![json!({
        "role": "user",
        "parts": [fr_part(), { "text": "[compacted summary] continue" }],
    })];
    let expected = compacted_orphan.clone();
    sanitize_gemini_contents_json(&mut compacted_orphan);
    assert_eq!(compacted_orphan, expected);
}

#[tokio::test]
async fn default_model_fallback_and_builtin_catalog_when_unset() {
    use impromptu_gemini::{default_gemini_catalog, DEFAULT_GEMINI_MODEL};

    let catalog = default_gemini_catalog();
    let ids: Vec<&str> = catalog.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "gemini/gemini-2.5-flash",
            "gemini/gemini-2.5-pro",
            "gemini/gemini-2.5-flash-lite",
        ]
    );
    assert!(catalog.iter().all(|m| {
        m.thinking_supported && m.supported_methods.iter().any(|s| s == "generateContent")
    }));

    let unset = GeminiConfig::default();
    assert_eq!(unset.effective_default_model(), None);
    assert_eq!(unset.resolved_default_model(), format!("gemini/{DEFAULT_GEMINI_MODEL}"));

    let explicit = GeminiConfig {
        default_model: Some("gemini-2.5-pro".into()),
        ..Default::default()
    };
    assert_eq!(explicit.resolved_default_model(), "gemini/gemini-2.5-pro");

    let body = json!({
        "candidates": [{
            "content": { "role": "model", "parts": [{ "text": "hello from fallback" }] }
        }]
    })
    .to_string();
    let srv = LoopbackServer::start(vec![jr(200, &body)]).await;
    let model = GeminiModel::new(GeminiConfig {
        default_model: None,
        base_url: Some(srv.base_url.clone()),
        api_key: Some("AIzaTestSecretKey1234567890".into()),
        stream: Some(false),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(model.model_id().as_deref(), Some("gemini/gemini-2.5-flash"));

    let rep = model.complete(&[Message::user("ping")], &[], &mut |_| {}).await.unwrap();
    assert_eq!(rep.text, "hello from fallback");
    assert_eq!(
        srv.recorded()[0].path,
        format!("/v1beta/models/{DEFAULT_GEMINI_MODEL}:generateContent")
    );
}

#[tokio::test] // allow_core_test
async fn fake_gemini_server_end_to_end_protocol_and_fault_injection() {
    use fake_gemini_server::{
        FakeGeminiConfig, FakeGeminiFault, FakeGeminiReply, FakeGeminiServer,
    };
    use impromptu_gemini::retry::GeminiRetryConfig;

    let key = "test-fake-gemini-key";
    let srv = FakeGeminiServer::start(FakeGeminiConfig {
        expected_api_key: Some(key.to_string()),
        ..Default::default()
    })
    .await;

    let no_retry = GeminiRetryConfig { max_retries: 0, ..Default::default() };

    // 1. Auth rejection fails closed with 401.
    let bad_model = GeminiModel::new(GeminiConfig {
        base_url: Some(srv.base_url().to_string()),
        api_key: Some("wrong-key".to_string()),
        stream: Some(false),
        retry: no_retry.clone(),
        ..Default::default()
    })
    .unwrap();
    let auth_err = bad_model
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect_err("wrong api key must fail");
    assert_eq!(auth_err.status(), Some(401));

    // 2. Paginated /v1beta/models catalog discovery filters out non-generateContent models.
    let unary_cfg = GeminiConfig {
        base_url: Some(srv.base_url().to_string()),
        api_key: Some(key.to_string()),
        stream: Some(false),
        retry: no_retry.clone(),
        ..Default::default()
    };
    let report = discover_gemini_models(&unary_cfg).await.expect("discover models");
    assert_eq!(report.models.len(), 2);

    // 3. Unary :generateContent with thought + functionCall.
    srv.enqueue_reply(
        FakeGeminiReply::text("done")
            .with_thought("check", 2)
            .with_function_call("lookup", json!({ "q": "rust" })),
    );
    let unary = GeminiModel::new(unary_cfg).unwrap();
    let rep = unary
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect("unary completion");
    assert_eq!(rep.thought, "check");
    assert_eq!(rep.text, "done");
    assert_eq!(rep.calls.len(), 1);
    assert_eq!(rep.calls[0].name, "lookup");

    // 4. Streaming :streamGenerateContent SSE with thought + text.
    srv.enqueue_reply(FakeGeminiReply::text("streamed").with_thought("plan", 3));
    let sse = GeminiModel::new(GeminiConfig {
        base_url: Some(srv.base_url().to_string()),
        api_key: Some(key.to_string()),
        stream: Some(true),
        retry: no_retry,
        ..Default::default()
    })
    .unwrap();
    let sse_rep = sse
        .complete_model("gemini/gemini-2.5-pro", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect("sse completion");
    assert_eq!(sse_rep.thought, "plan");
    assert_eq!(sse_rep.text, "streamed");

    // 5. Deterministic fault injection: 429, 503, malformed JSON, malformed SSE.
    srv.enqueue_fault(FakeGeminiFault::RateLimited {
        message: "quota hit".to_string(),
        retry_delay: "1s".to_string(),
    });
    let err_429 = unary
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect_err("429 must fail");
    assert_eq!(err_429.status(), Some(429));

    srv.enqueue_fault(FakeGeminiFault::HttpError {
        status: 503,
        code_name: "UNAVAILABLE".to_string(),
        message: "backend down".to_string(),
    });
    let err_503 = unary
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect_err("503 must fail");
    assert_eq!(err_503.status(), Some(503));

    srv.enqueue_fault(FakeGeminiFault::MalformedJson);
    let err_json = unary
        .complete_model("gemini/gemini-2.5-flash", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect_err("malformed JSON must fail");
    assert!(matches!(err_json, GeminiError::InvalidResponse { .. }), "{err_json:?}");

    srv.enqueue_fault(FakeGeminiFault::MalformedSse);
    let err_sse = sse
        .complete_model("gemini/gemini-2.5-pro", &[Message::user("hi")], &[], &mut |_| {})
        .await
        .expect_err("malformed SSE must fail");
    assert!(matches!(err_sse, GeminiError::InvalidResponse { .. }), "{err_sse:?}");

    assert!(srv.recorded().iter().any(|r| r.path.contains("pageToken=p2")));
}
