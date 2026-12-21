//! Behavioral tests for the non-native `telemetry` plugin (`plugin.toml` + `impromptu-telemetry`),
//! `Console`, `Telemetry`, `JsonlOutput`, `usage`, and `stats()`.

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
#[path = "../../../plugins/turn/tests/common/mod.rs"]
mod common;

use common::MockModel;
use impromptu_core::plugin::{
    CallbackMode,
    CmdField,
    EmitMsg,
    EventParams,
    HelloParams,
    HelloReply,
    PluginManifest,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{ChunkSink, Message, Model, ModelReply, StreamChunk, ToolCall};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_services::validate_plugin_contracts_with_producers;
use impromptu_telemetry::{
    reply_usage, set_reply_usage, stats, usage_from_value, Console, CostSnapshot, CostSource,
    JsonlOutput, Telemetry, Usage, UsageAccumulator,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::BufReader;
use tokio::process::Command;

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn find_telemetry_bin() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-telemetry") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return absolutize(pb);
        }
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-telemetry");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("impromptu-telemetry")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate impromptu-telemetry binary");
}

fn find_telemetry_plugin_toml() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    if manifest_dir.exists() {
        return absolutize(manifest_dir);
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml")
                        && p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str())
                            == Some("telemetry")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate plugins/telemetry/plugin.toml");
}

fn write_oop_telemetry_config(
    root: &Path,
    tel_path: &Path,
    console: bool,
    jsonl: bool,
) -> PathBuf {
    let bin = find_telemetry_bin();
    let pdir = root.join("plug_tel");
    std::fs::create_dir_all(&pdir).unwrap();
    let mut manifest = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    manifest = manifest.replace(
        "cmd = [\"impromptu-telemetry\"]",
        &format!("cmd = [\"{}\"]", bin.display()),
    );
    std::fs::write(pdir.join("plugin.toml"), manifest).unwrap();
    let cfg = root.join("config.toml");
    let c_flag = if console { "1" } else { "0" };
    let j_flag = if jsonl { "1" } else { "0" };
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"{c_flag}\"\nIMP_TELEMETRY_PREFIX = \"test\"\nIMP_TELEMETRY_JSONL = \"{j_flag}\"\n",
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();
    cfg
}

fn mr(calls: Vec<ToolCall>, text: &str, ms: u64, ttft: u64, t: [u64; 4], cost: f64) -> ModelReply {
    let mut rep = ModelReply {
        calls,
        text: text.into(),
        ms,
        ttft_ms: Some(ttft),
        ..Default::default()
    };
    set_reply_usage(
        &mut rep,
        &Usage {
            cost_usd: Some(cost),
            tokens_in: t[0],
            tokens_out: t[1],
            tokens_thought: t[2],
            tokens_cached: t[3],
            ..Default::default()
        },
    );
    rep
}

#[test]
fn telemetry_plugin_manifest_declares_reliable_observe_and_valid_contracts() {
    let raw = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let m: PluginManifest = toml::from_str(&raw).unwrap();
    assert_eq!(m.name.as_deref(), Some("telemetry"));
    assert!(matches!(m.cmd, Some(CmdField::Args(ref a)) if a == &["impromptu-telemetry"]));
    assert_eq!(m.handshake, Some(true));
    assert_eq!(m.callbacks.len(), 2);
    assert_eq!(m.callbacks[0].pattern, "app.shutdown");
    assert_eq!(m.callbacks[0].mode, CallbackMode::Blocking);
    assert_eq!(m.callbacks[1].pattern, "*");
    assert_eq!(m.callbacks[1].mode, CallbackMode::Observe);
    assert!(m.callbacks[1].is_non_lossy());
    assert!(m.consumes.iter().any(|c| c == "turn.*"));
    assert!(m.consumes.iter().any(|c| c == "model.*"));

    let mut cfg_dir = tempfile::tempdir().unwrap();
    let cfg = write_oop_telemetry_config(cfg_dir.path(), &cfg_dir.path().join("t.jsonl"), false, false);
    let _ = &mut cfg_dir;
    let oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    let turn_and_swarm_producers: Vec<String> = [
        "turn.*",
        "step.*",
        "model.*",
        "tool.*",
        "trace.*",
        "spawn.*",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    validate_plugin_contracts_with_producers(oop.specs(), &turn_and_swarm_producers).unwrap();
}

#[tokio::test] // allow_core_test
async fn console_telemetry_stats_and_turn_denied() {
    struct M(AtomicUsize);
    #[async_trait::async_trait]
    impl Model for M {
        async fn complete(
            &self,
            _: &[Message],
            _: &[Value],
            oc: ChunkSink<'_>,
        ) -> Result<ModelReply, String> {
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    oc(StreamChunk::Thought("th ".into()));
                    oc(StreamChunk::Text("ch ".into()));
                    let cs = vec![
                        ToolCall {
                            id: "t1".into(),
                            name: "ok_t".into(),
                            args: json!({}),
                            signature: None,
                        },
                        ToolCall {
                            id: "t2".into(),
                            name: "err_t".into(),
                            args: json!({}),
                            signature: None,
                        },
                    ];
                    Ok(mr(cs, "", 40, 12, [1_000, 200, 100, 600], 0.0036))
                }
                1 => {
                    oc(StreamChunk::Text("done".into()));
                    Ok(mr(vec![], "done", 100, 24, [500, 50, 0, 250], 0.0025))
                }
                _ => Err("upstream 503".into()),
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let tel = dir.path().join("t.jsonl");
    let cfg = write_oop_telemetry_config(dir.path(), &tel, true, false);
    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();

    let errs = Arc::new(Mutex::new(Vec::<Value>::new()));
    let errs_obs = Arc::clone(&errs);
    let mut ctx = Context::with_model(Arc::new(M(AtomicUsize::new(0)))).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx.source(|s, _| async move {
        for t in ["t1", "t2", "deny"] {
            s.push(Event::new("external", json!({"source": "u", "text": t})));
        }
    });
    ctx.tool(Func::tool(json!({"name": "ok_t", "description": "ok", "parameters": {"type": "OBJECT", "properties": {}}}), |_| async { Ok(Output::text("fine")) }))
        .tool(Func::tool(json!({"name": "err_t", "description": "err", "parameters": {"type": "OBJECT", "properties": {}}}), |_| async { Err("boom".into()) }));
    assert!(ctx.funcs.iter().any(|f| !f.on.is_empty() && f.name == "oop.telemetry"));
    ctx.on("role:worker", ["external"], |inp, _| async move {
        if inp.event.payload["text"] == "deny" {
            Err("worker: stale".into())
        } else {
            Ok(Output::default())
        }
    });
    ctx.on("spy", ["step.done"], move |inp, _| {
        let e = Arc::clone(&errs_obs);
        async move {
            if inp.event.payload.get("error").is_some() {
                e.lock().unwrap().push(inp.event.payload);
            }
            Ok(Output::default())
        }
    });
    assert!(ctx.run().await.is_err());

    assert!(errs.lock().unwrap()[0]["error"].as_str().unwrap().contains("503"));
    let raw = std::fs::read_to_string(&tel).unwrap();
    assert!(raw.contains("\"kind\":\"model.error\"") && raw.contains("\"kind\":\"turn.denied\""));
    let summary = stats(&tel).unwrap();
    for n in "tokens_in=1500|tokens_out=250|tokens_thought=100|tokens_cached=850|cost_usd=0.006100|model: calls=3 errors=1/3 (33.3%)|ttft_avg=18ms|tools: calls=2 errors=1/2 (50.0%)|turns: total=2 errors=1/2 (50.0%)".split('|') {
        assert!(summary.contains(n), "missing `{n}` in: {summary}");
    }
    assert!(stats(&dir.path().join("missing.jsonl")).is_err());

    let mut wctx = Context::with_model(Arc::new(MockModel::scripted(vec![Ok(mr(
        vec![],
        "ok",
        0,
        0,
        [120, 30, 0, 90],
        0.0012,
    ))])));
    impromptu_turn::Turn::default().register(&mut wctx);
    let step_usage = Arc::new(Mutex::new(None::<(u64, f64)>));
    let su2 = Arc::clone(&step_usage);
    wctx.on("test.step_usage", ["step.done"], move |inp, _| {
        let u = usage_from_value(&inp.event.payload);
        *su2.lock().unwrap() = Some((u.tokens_cached, u.cost_usd.unwrap_or(0.0)));
        async { Ok(Output::default()) }
    });
    let reply = impromptu_turn::run_single_turn_prompt(&mut wctx, "go").await.unwrap();
    let (cached, cost) = step_usage.lock().unwrap().unwrap();
    assert!(reply == "ok" && cached == 90 && (cost - 0.0012).abs() < 1e-9);
}

#[tokio::test] // allow_core_test
async fn telemetry_jsonl_scrubs_secrets_in_errors_and_denials() {
    let dir = tempfile::tempdir().unwrap();
    let tel = dir.path().join("redact.jsonl");
    let cfg = write_oop_telemetry_config(dir.path(), &tel, true, false);
    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();

    let oai = ["sk", "-proj-", "TelemetrySecret123456"].join("");
    let gh = ["gh", "p_", "TelemetryGhToken98765432"].join("");
    let err_msg = format!("HTTP 500 Authorization: Bearer {oai} x-api-key: hdr_secret_123");
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![Err(err_msg)]))).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    let deny_txt = format!("https://u:pw@host.test/?token={gh}");
    ctx.source(move |s, _| {
        let deny_txt = deny_txt.clone();
        async move {
            s.push(Event::new("external", json!({"source": "u", "text": deny_txt})));
            s.push(Event::new("external", json!({"source": "u", "text": "trigger_err"})));
        }
    });
    ctx.on("guard", ["external"], |inp, _| async move {
        if inp.event.payload["text"].as_str().is_some_and(|t| t.contains("host.test")) {
            Err("denied x-goog-api-key: goog_secret_99".into())
        } else {
            Ok(Output::default())
        }
    });
    let _ = ctx.run().await;
    let raw = std::fs::read_to_string(&tel).unwrap();
    for secret in [&oai, &gh, "hdr_secret_123", "goog_secret_99", "u:pw"] {
        assert!(!raw.contains(secret), "telemetry leaked `{secret}` in:\n{raw}");
    }
    assert!(raw.contains("[REDACTED]"));
}

#[tokio::test] // allow_core_test
async fn telemetry_ndjson_stdio_console_verbose_and_jsonl_output() {
    let bin = find_telemetry_bin();
    let dir = tempfile::tempdir().unwrap();
    let tel = dir.path().join("stdio.jsonl");
    let mut child = Command::new(&bin)
        .env("IMP_TELEMETRY_PATH", &tel)
        .env("IMP_TELEMETRY_CONSOLE", "1")
        .env("IMP_TELEMETRY_PREFIX", "imp")
        .env("IMP_TELEMETRY_VERBOSE", "1")
        .env("IMP_TELEMETRY_JSONL", "1")
        .env("IMP_TRACE_ID", "trace-xyz")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let emits: Arc<Mutex<Vec<Value>>> = Arc::default();
    let emits_cb = emits.clone();
    let mut reg = RpcRegistry::new();
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let emits_cb = emits_cb.clone();
        async move {
            assert_eq!(msg.kind, "io.stdout");
            emits_cb.lock().unwrap().push(msg.payload);
            Ok(())
        }
    })
    .unwrap();
    let peer = RpcPeer::spawn(stdout, stdin, reg);

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "imp".into(),
                runtime_id: 1,
                granted: vec!["events.observe".into(), "events.emit".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("telemetry"));

    for (kind, payload) in [
        ("turn.start", json!({"user_input": "hello"})),
        ("step.start", json!({"step": 1})),
        ("model.thought", json!({"text": "thinking"})),
        ("model.chunk", json!({"text": "chunk1"})),
        ("step.done", json!({"step": 1, "tokens_in": 10, "tokens_out": 5, "ms": 20})),
        ("turn.done", json!({"status": "completed", "steps": 1, "final_text": "hi"})),
    ] {
        peer.notify(
            METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: kind.into(),
                turn: 1,
                payload,
                state: None,
                ..Default::default()
            })
                .unwrap(),
        )
        .await
        .unwrap();
    }
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    peer.close();
    peer.wait_closed().await;
    drop(peer);
    assert!(child.wait().await.unwrap().success());
    let emits = emits.lock().unwrap().clone();

    let texts: Vec<(String, bool)> = emits
        .iter()
        .map(|p| (p["text"].as_str().unwrap().to_string(), p["newline"].as_bool().unwrap()))
        .collect();
    assert!(texts.iter().any(|(t, nl)| !nl && t == "chunk1"), "missing verbose chunk: {texts:?}");
    assert!(
        texts.iter().any(|(t, nl)| *nl && t == "[imp] #1.1 thought: thinking"),
        "missing thought line: {texts:?}"
    );
    assert!(
        texts.iter().any(|(t, nl)| *nl && t == "[imp] #1: hi"),
        "missing final console line: {texts:?}"
    );
    let jsonl_ev: Vec<Value> = texts
        .iter()
        .filter(|(t, nl)| *nl && t.starts_with('{'))
        .map(|(t, _)| serde_json::from_str::<Value>(t).unwrap())
        .collect();
    assert!(jsonl_ev.iter().any(|e| {
        e["event"] == "step.done" && e["step"] == 1 && e["trace_id"] == "trace-xyz"
    }));
    assert!(std::fs::read_to_string(&tel).unwrap().contains("\"kind\":\"turn.done\""));
}

#[test]
fn telemetry_formatters_and_usage_accumulator_contracts() {
    let mut console = Console::new("c", true);
    assert_eq!(
        console.format_event("model.chunk", 1, &json!({"text": "abc"})),
        vec![("abc".into(), false)]
    );
    let mut jsonl = JsonlOutput::new(Some("tid-1".into()));
    assert_eq!(jsonl.format_event("turn.start", 1, &json!({}))["step"], json!(0));
    let s1 = jsonl.format_event("step.start", 1, &json!({}));
    assert_eq!(s1["step"], json!(1));
    assert_eq!(s1["trace_id"], json!("tid-1"));

    let mut rep = ModelReply { text: "ok".into(), ..Default::default() };
    let u = Usage {
        tokens_in: 120,
        tokens_out: 45,
        tokens_thought: 15,
        tokens_cached: 60,
        tokens_cache_write_5m: 20,
        tokens_cache_write_1h: 10,
        cost_usd: Some(0.025),
        cost_source: Some(CostSource::ProviderReported),
        model: Some("anthropic/claude-opus-4-6".into()),
        provider: Some("anthropic".into()),
        endpoint: Some("https://api.anthropic.com".into()),
    };
    set_reply_usage(&mut rep, &u);
    assert_eq!(reply_usage(&rep), u);

    let dir = tempfile::tempdir().unwrap();
    let mut tel = Telemetry::open(&dir.path().join("acc.jsonl")).unwrap();
    let handle = tel.usage_handle();
    tel.record_event("turn.start", 1, &json!({}));
    let step_payload = json!({
        "step": 1,
        "tokens_in": 120,
        "tokens_out": 45,
        "tokens_thought": 15,
        "tokens_cached": 60,
        "tokens_cache_write_5m": 20,
        "tokens_cache_write_1h": 10,
        "cost_usd": 0.025,
        "cost_source": "provider_reported",
        "model": "anthropic/claude-opus-4-6",
        "provider": "anthropic",
        "endpoint": "https://api.anthropic.com"
    });
    assert_eq!(usage_from_value(&step_payload), u);
    tel.record_event("step.done", 1, &step_payload);
    tel.record_event("turn.done", 1, &json!({"status": "completed", "steps": 1}));
    tel.record_event("turn.start", 2, &json!({}));
    tel.record_event("step.done", 2, &json!({"step": 1, "tokens_in": 30, "tokens_out": 10, "cost_usd": 0.005}));
    tel.record_event("turn.done", 2, &json!({"status": "completed", "steps": 1}));

    let acc = handle.lock().unwrap().clone();
    assert_eq!(acc.turn, Usage::default());
    assert_eq!(acc.total.tokens_in, 150);
    assert_eq!(acc.total.tokens_out, 55);
    assert_eq!(acc.total.tokens_thought, 15);
    assert_eq!(acc.total.tokens_cached, 60);
    assert_eq!(acc.total.tokens_cache_write_5m, 20);
    assert_eq!(acc.total.tokens_cache_write_1h, 10);
    assert!((acc.total.cost_usd.unwrap() - 0.030).abs() < 1e-9);
    assert!((acc.cost.provider_reported_usd.unwrap() - 0.025).abs() < 1e-9);
    assert!((acc.cost.billed_usd.unwrap() - 0.030).abs() < 1e-9);
    assert_eq!(acc.cost.shadow_usd, None);

    let mut snap = CostSnapshot::default();
    let mut ua = UsageAccumulator::default();
    let corp = Usage {
        tokens_in: 100,
        tokens_out: 20,
        cost_usd: Some(0.012),
        cost_source: Some(CostSource::CorpInternal),
        ..Default::default()
    };
    let unpriced = Usage { tokens_in: 50, tokens_out: 10, ..Default::default() };
    snap.add_usage(&corp);
    snap.add_usage(&unpriced);
    ua.add_step(&corp);
    ua.add_step(&unpriced);
    assert_eq!(snap.billed_usd, None);
    assert!((snap.shadow_usd.unwrap() - 0.012).abs() < 1e-9);
    assert_eq!(snap.unpriced_requests, 1);
    assert_eq!(ua.cost, snap);
}

#[test]
fn telemetry_resolves_model_from_reply_and_tape_env_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let tel_path = dir.path().join("tel.jsonl");
    let mut tel = Telemetry::open(&tel_path).unwrap();
    tel.record_event(
        "step.done",
        1,
        &json!({
            "step": 1,
            "tokens_in": 100,
            "tokens_out": 20,
            "reply": {
                "model": "model-alpha-high",
                "provider": "cloud_a",
                "endpoint": "cloud_a:prod"
            }
        }),
    );
    tel.flush();
    let raw = std::fs::read_to_string(&tel_path).unwrap();
    let row: Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
    assert_eq!(row["model"], json!("model-alpha-high"));
    assert_eq!(row["provider"], json!("cloud_a"));
    assert_eq!(row["endpoint"], json!("cloud_a:prod"));
}

#[test]
fn build_step_usage_record_handles_success_and_429_with_model_meta() {
    let model_row = json!({
        "id": "model-pro-high",
        "provider": "acme",
        "surface": "acme:prod",
        "bucket_id": "daily",
        "meta": { "bucket_key": "acme:prod:daily", "surface": "acme:prod" }
    });
    let ok_payload = json!({
        "model": "model-pro-high",
        "tokens_in": 1000,
        "tokens_cached": 400,
        "tokens_out": 250,
        "tokens_thought": 50,
        "ms": 123,
        "cost_usd": 0.025,
        "cost_source": "provider_reported"
    });
    let ok_rec = impromptu_telemetry::build_step_usage_record(
        1_700_000_000_000,
        "w-usage",
        None,
        Some(&model_row),
        None,
        &ok_payload,
    )
    .normalized()
    .unwrap();
    assert_eq!(ok_rec.provider, "acme");
    assert_eq!(ok_rec.endpoint, "acme:prod");
    assert_eq!(ok_rec.bucket_key, "acme:prod:daily");
    assert_eq!(ok_rec.model, "model-pro-high");
    assert_eq!(ok_rec.tokens_in, 1000);
    assert_eq!(ok_rec.tokens_cached, 400);
    assert_eq!(ok_rec.tokens_out, 250);
    assert_eq!(ok_rec.tokens_thought, 50);
    assert_eq!(ok_rec.latency_ms, Some(123));
    assert_eq!(ok_rec.billed_usd, Some(0.025));
    assert_eq!(ok_rec.errors_429, 0);
    assert_eq!(ok_rec.source, "live");

    let err_payload = json!({
        "error": "HTTP 429 quota exhausted"
    });
    let agent_row = json!({
        "spec": { "model": "model-pro-high" },
        "meta": {}
    });
    let err_rec = impromptu_telemetry::build_step_usage_record(
        1_700_000_001_000,
        "w-usage",
        None,
        Some(&model_row),
        Some(&agent_row),
        &err_payload,
    )
    .normalized()
    .unwrap();
    assert_eq!(err_rec.model, "model-pro-high");
    assert_eq!(err_rec.bucket_key, "acme:prod:daily");
    assert_eq!(err_rec.http_status, Some(429));
    assert_eq!(err_rec.errors_429, 1);
}

#[tokio::test] // allow_core_test
async fn oop_telemetry_step_done_persists_usage_and_429_via_rpc() {
    use crate::common::run_turn;
    use impromptu_core::plugin::{load_plugins_from_config, Capability, CapabilitySet};
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_models::{model_from_json, upsert_models_for_provider, ModelMeta};
    use impromptu_services::plugin_bridge::StorePluginBridge;
    use impromptu_store::{open_store_path, Caller, NodePutReq};
    use impromptu_telemetry::{query_usage_window, UsageQuery};

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("usage_e2e.db");
    let tel_path = tmp.path().join("t.jsonl");
    let manifest_raw = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let pdir = tmp.path().join("telemetry");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"0\"\nIMP_TELEMETRY_JSONL = \"1\"\n",
            db.display(),
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("human:owner");
    impromptu_models::ensure_model_tables(&store).unwrap();
    let mut m_meta = json!({});
    ModelMeta {
        bucket_key: Some("acme:prod:daily".into()),
        surface: Some("acme:prod".into()),
        in_config: true,
        ..Default::default()
    }
    .merge_into(&mut m_meta);
    let model = model_from_json(&json!({
        "id": "model-pro-high",
        "provider": "acme",
        "surface": "acme:prod",
        "bucket_id": "daily",
        "status": "live",
        "available": true,
        "meta": m_meta,
    }))
    .unwrap();
    upsert_models_for_provider(&store, &caller, "acme", &[model], store.now_ms()).unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-usage".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({"spec": {"model": "model-pro-high"}, "meta": {}}),
                ..Default::default()
            },
        )
        .unwrap();

    let mut specs = load_plugins_from_config(Some(&cfg)).unwrap();
    specs[0].allowed = CapabilitySet(
        [Capability::EventsBlocking, Capability::EventsObserve, Capability::EventsEmit, Capability::Tables]
            .into_iter()
            .collect(),
    );
    let bridge = std::sync::Arc::new(StorePluginBridge::default());
    let mut exec = ExecPlugins::from_specs(specs)
        .with_agent_id("w-usage")
        .with_store_bridge(bridge.clone());
    exec.prepare().await.unwrap();
    let tables = exec.declared_tables_by_plugin();
    let widgets = exec.widget_descriptors();
    let layouts = exec.layout_descriptors();
    bridge.attach(&store, "w-usage", &tables, &widgets, &layouts).unwrap();

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        Ok(mr(vec![], "ok", 123, 25, [1000, 250, 50, 400], 0.025)),
        Err("HTTP 429 quota exhausted".into()),
    ])));
    exec.register(&mut ctx);

    let _ = run_turn(ctx, "hello").await;

    let rows = query_usage_window(
        &store,
        &UsageQuery { agent_id: Some("w-usage".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(rows.len(), 1, "expected persisted usage row for step.done: {rows:?}");
    assert_eq!(rows[0].provider, "acme");
    assert_eq!(rows[0].endpoint, "acme:prod");
    assert_eq!(rows[0].bucket_key, "acme:prod:daily");
    assert_eq!(rows[0].model, "model-pro-high");
    assert_eq!(rows[0].tokens_in, 1000);
    assert_eq!(rows[0].tokens_cached, 400);
    assert_eq!(rows[0].tokens_out, 250);
    assert_eq!(rows[0].tokens_thought, 50);
    assert_eq!(rows[0].latency_ms, Some(123));
    assert_eq!(rows[0].billed_usd, Some(0.025));
    assert_eq!(rows[0].errors_429, 0);
    assert_eq!(rows[0].source, "live");

    // Second turn failing with HTTP 429 also enriches model from agents table and records errors_429 = 1.
    let mut specs2 = load_plugins_from_config(Some(&cfg)).unwrap();
    specs2[0].allowed = CapabilitySet(
        [Capability::EventsBlocking, Capability::EventsObserve, Capability::EventsEmit, Capability::Tables]
            .into_iter()
            .collect(),
    );
    let bridge2 = std::sync::Arc::new(StorePluginBridge::default());
    let mut exec2 = ExecPlugins::from_specs(specs2)
        .with_agent_id("w-usage")
        .with_store_bridge(bridge2.clone());
    exec2.prepare().await.unwrap();
    let tables2 = exec2.declared_tables_by_plugin();
    bridge2.attach(&store, "w-usage", &tables2, &[], &[]).unwrap();
    let mut ctx2 =
        Context::with_model(Arc::new(MockModel::scripted(vec![Err("HTTP 429 quota exhausted".into())])));
    exec2.register(&mut ctx2);
    let _ = run_turn(ctx2, "hit 429").await;

    let rows2 = query_usage_window(
        &store,
        &UsageQuery { agent_id: Some("w-usage".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(rows2.len(), 2, "expected both success and 429 usage rows: {rows2:?}");
    assert_eq!(rows2[1].model, "model-pro-high");
    assert_eq!(rows2[1].bucket_key, "acme:prod:daily");
    assert_eq!(rows2[1].http_status, Some(429));
    assert_eq!(rows2[1].errors_429, 1);
}
