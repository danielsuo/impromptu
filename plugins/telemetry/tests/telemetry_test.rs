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
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"quota_profiles\", \"quota_snapshots\", \"usage_source_cursors\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"{c_flag}\"\nIMP_TELEMETRY_PREFIX = \"test\"\nIMP_TELEMETRY_JSONL = \"{j_flag}\"\n",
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
    let emit_notify = Arc::new(tokio::sync::Notify::new());
    let emits_cb = emits.clone();
    let emit_notify_cb = emit_notify.clone();
    let mut reg = RpcRegistry::new();
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let emits_cb = emits_cb.clone();
        let emit_notify_cb = emit_notify_cb.clone();
        async move {
            assert_eq!(msg.kind, "io.stdout");
            emits_cb.lock().unwrap().push(msg.payload);
            emit_notify_cb.notify_one();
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
    // Wait for the final turn.done console & JSONL emits before shutting down so
    // slow/deprioritized hosts cannot truncate in-flight notifications on close.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let notified = emit_notify.notified();
            let done = {
                let guard = emits.lock().unwrap();
                let has_console = guard.iter().any(|p| p["text"].as_str() == Some("[imp] #1: hi"));
                let has_jsonl = guard.iter().any(|p| {
                    p["text"]
                        .as_str()
                        .is_some_and(|t| t.starts_with('{') && t.contains("\"event\":\"turn.done\""))
                });
                has_console && has_jsonl
            };
            if done {
                break;
            }
            notified.await;
        }
    })
    .await;
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
    )
    .await
    .unwrap();
    if tokio::time::timeout(std::time::Duration::from_secs(10), peer.wait_closed()).await.is_err() {
        peer.close();
        peer.wait_closed().await;
    }
    drop(peer);
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("telemetry child exited within 10s after shutdown")
        .unwrap();
    assert!(status.success());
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
        tokens_cache_write_other: 0,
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
fn build_live_usage_event_handles_success_and_429_with_model_meta() {
    use impromptu_telemetry::{build_live_usage_event, LiveEventContext, SourceKind};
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
    let ok_ev = build_live_usage_event(
        &LiveEventContext {
            ts_ms: 1_700_000_000_000,
            host: "local",
            agent_id: "w-usage",
            role: None,
            session_id: Some("sess-1"),
            task_id: None,
            turn_seq: Some(1),
            model_hint: None,
            model_row: Some(&model_row),
            agent_row: None,
            is_error_event: false,
        },
        &ok_payload,
    );
    assert_eq!(ok_ev.target.provider, "acme");
    assert_eq!(ok_ev.target.endpoint, "acme:prod");
    assert_eq!(ok_ev.target.bucket_key, "acme:prod:daily");
    assert_eq!(ok_ev.target.model, "model-pro-high");
    let toks = ok_ev.tokens.as_ref().unwrap();
    assert_eq!(toks.input_uncached, Some(600));
    assert_eq!(toks.cache_read, Some(400));
    assert_eq!(toks.output_visible, Some(250));
    assert_eq!(toks.output_thought, Some(50));
    assert_eq!(ok_ev.outcome.latency_ms, Some(123));
    assert_eq!(ok_ev.cost.as_ref().and_then(|c| c.billed_usd), Some(0.025));
    assert_eq!(ok_ev.outcome.errors_429, 0);
    assert_eq!(ok_ev.provenance.source_kind, SourceKind::LiveTurn);

    let err_payload = json!({
        "error": "HTTP 429 quota exhausted"
    });
    let agent_row = json!({
        "spec": { "model": "model-pro-high" },
        "meta": {}
    });
    let err_ev = build_live_usage_event(
        &LiveEventContext {
            ts_ms: 1_700_000_001_000,
            host: "local",
            agent_id: "w-usage",
            role: None,
            session_id: Some("sess-1"),
            task_id: None,
            turn_seq: Some(2),
            model_hint: None,
            model_row: Some(&model_row),
            agent_row: Some(&agent_row),
            is_error_event: true,
        },
        &err_payload,
    );
    assert_eq!(err_ev.target.model, "model-pro-high");
    assert_eq!(err_ev.target.bucket_key, "acme:prod:daily");
    assert_eq!(err_ev.outcome.http_status, Some(429));
    assert_eq!(err_ev.outcome.errors_429, 1);
}

#[tokio::test] // allow_core_test
async fn oop_telemetry_step_done_persists_usage_and_429_via_rpc() {
    use impromptu_core::plugin::{load_plugins_from_config, Capability, CapabilitySet};
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_services::plugin_bridge::StorePluginBridge;
    use impromptu_store::{open_store_path, store_table, Caller, NodePutReq};
    use impromptu_telemetry::{query_usage_events_filtered, SourceKind, UsageEventQuery};

    store_table! {
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        #[serde(default)]
        struct TestModelRow {
            table: "models",
            pk: id,
            versioned: false,
            columns: {
                id: Text,
                provider: Text,
                surface: Option<Text>,
                bucket_id: Option<Text>,
                meta: Json,
            },
        }
    }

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
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"usage_source_cursors\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"0\"\nIMP_TELEMETRY_JSONL = \"1\"\n",
            db.display(),
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("human:owner");
    store.ensure_record_table::<TestModelRow>().unwrap();
    store
        .table_put(
            &caller,
            &TestModelRow {
                id: "model-pro-high".into(),
                provider: "acme".into(),
                surface: Some("acme:prod".into()),
                bucket_id: Some("daily".into()),
                meta: json!({ "bucket_key": "acme:prod:daily", "surface": "acme:prod", "in_config": true }),
            },
            None,
            false,
        )
        .unwrap();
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

    use impromptu_turn::Turn;
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        Ok(mr(vec![], "ok", 123, 25, [1000, 250, 50, 400], 0.025)),
        Err("HTTP 429 quota exhausted".into()),
    ])));
    Turn::default().register(&mut ctx);
    exec.register(&mut ctx);
    let q = ctx
        .event_queue
        .get_or_insert_with(impromptu_core::EventQueue::default)
        .clone();
    q.push(Event::new("external", json!({"source": "user", "text": "hello"})));
    q.push(Event::new("shutdown", serde_json::Value::Null));
    let _ = impromptu_turn::run_turn_loop(&mut ctx).await;

    let rows = query_usage_events_filtered(
        &store,
        &UsageEventQuery { agent_id: Some("w-usage".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(rows.len(), 1, "expected persisted usage_events row for step.done: {rows:?}");
    assert_eq!(rows[0].target.provider, "acme");
    assert_eq!(rows[0].target.endpoint, "acme:prod");
    assert_eq!(rows[0].target.bucket_key, "acme:prod:daily");
    assert_eq!(rows[0].target.model, "model-pro-high");
    let toks = rows[0].tokens.as_ref().unwrap();
    assert_eq!(toks.input_uncached, Some(600));
    assert_eq!(toks.cache_read, Some(400));
    assert_eq!(toks.output_visible, Some(250));
    assert_eq!(toks.output_thought, Some(50));
    assert_eq!(rows[0].outcome.latency_ms, Some(123));
    assert_eq!(rows[0].cost.as_ref().and_then(|c| c.billed_usd), Some(0.025));
    assert_eq!(rows[0].outcome.errors_429, 0);
    assert_eq!(rows[0].provenance.source_kind, SourceKind::LiveTurn);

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
    Turn::default().register(&mut ctx2);
    exec2.register(&mut ctx2);
    let q2 = ctx2
        .event_queue
        .get_or_insert_with(impromptu_core::EventQueue::default)
        .clone();
    q2.push(Event::new("external", json!({"source": "user", "text": "hit 429"})));
    q2.push(Event::new("shutdown", serde_json::Value::Null));
    let _ = impromptu_turn::run_turn_loop(&mut ctx2).await;

    let rows2 = query_usage_events_filtered(
        &store,
        &UsageEventQuery { agent_id: Some("w-usage".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(rows2.len(), 2, "expected both success and 429 usage_events rows: {rows2:?}");
    assert_eq!(rows2[1].target.model, "model-pro-high");
    assert_eq!(rows2[1].target.bucket_key, "acme:prod:daily");
    assert_eq!(rows2[1].outcome.http_status, Some(429));
    assert_eq!(rows2[1].outcome.errors_429, 1);
}

#[tokio::test] // allow_core_test
async fn oop_telemetry_persists_retried_429_and_completed_turn_in_usage_events() {
    use impromptu_core::plugin::{load_plugins_from_config, Capability, CapabilitySet};
    use impromptu_services::plugin_bridge::StorePluginBridge;
    use impromptu_store::{open_store_path, store_table, Caller, NodePutReq};
    use impromptu_telemetry::query_usage_events;
    use impromptu_turn::plugin::ExecPlugins;
    use impromptu_turn::policy::TurnRetry;
    use impromptu_turn::Turn;

    store_table! {
        #[derive(Default, serde::Serialize, serde::Deserialize)]
        #[serde(default)]
        struct TestModelRow {
            table: "models",
            pk: id,
            versioned: false,
            columns: {
                id: Text,
                provider: Text,
                surface: Option<Text>,
                bucket_id: Option<Text>,
                meta: Json,
            },
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("retry_e2e.db");
    let tel_path = tmp.path().join("t_retry.jsonl");
    let manifest_raw = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let pdir = tmp.path().join("telemetry");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage_events\", \"quota_profiles\", \"quota_snapshots\", \"usage_source_cursors\"]\n\n[plugins.telemetry.env]\nIMP_TELEMETRY_PATH = \"{}\"\nIMP_TELEMETRY_CONSOLE = \"0\"\nIMP_TELEMETRY_JSONL = \"1\"\n",
            db.display(),
            pdir.display(),
            tel_path.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("human:owner");
    store.ensure_record_table::<TestModelRow>().unwrap();
    store
        .table_put(
            &caller,
            &TestModelRow {
                id: "model-pro-high".into(),
                provider: "acme".into(),
                surface: Some("acme:prod".into()),
                bucket_id: Some("daily".into()),
                meta: json!({ "bucket_key": "acme:prod:daily", "surface": "acme:prod", "in_config": true }),
            },
            None,
            false,
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:w-retry".into()),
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
        .with_agent_id("w-retry")
        .with_store_bridge(bridge.clone());
    exec.prepare().await.unwrap();
    let tables = exec.declared_tables_by_plugin();
    bridge.attach(&store, "w-retry", &tables, &[], &[]).unwrap();

    // First attempt returns HTTP 429 (retried by TurnRetry), second attempt succeeds!
    // Then a second turn returns HTTP 503 (retried) and succeeds, exercising errors_other +
    // requests_429_tracked == 1 on both 429 and 503 attempts and on completed turns.
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        Err("[model_error status=429 kind=rate_limit retryable=true] HTTP 429 rate limit exceeded".into()),
        Ok(mr(vec![], "recovered ok", 80, 15, [500, 100, 20, 200], 0.015)),
        Err("[model_error status=503 kind=server_error retryable=true] HTTP 503 unavailable".into()),
        Ok(mr(vec![], "ok after 503", 60, 10, [100, 20, 0, 0], 0.005)),
    ])));
    Turn::default().register(&mut ctx);
    TurnRetry {
        max_model_retries: 2,
        retry_base_delay_ms: 1,
        retry_max_delay_ms: 2,
        ..Default::default()
    }
    .register(&mut ctx);
    exec.register(&mut ctx);

    let q = ctx
        .event_queue
        .get_or_insert_with(impromptu_core::EventQueue::default)
        .clone();
    q.push(impromptu_core::Event::new(
        "external",
        json!({"source": "cli", "text": "retry test"}),
    ));
    q.push(impromptu_core::Event::new(
        "external",
        json!({"source": "cli", "text": "retry 503 test"}),
    ));
    q.push(impromptu_core::Event::new("shutdown", serde_json::Value::Null));
    let out = impromptu_turn::run_turn_loop(&mut ctx).await.unwrap();
    assert_eq!(out.value.as_str(), Some("ok after 503"));

    let events = query_usage_events(&store, 0, None, None, 20).unwrap();
    assert_eq!(events.len(), 4, "expected 429 + ok + 503 + ok in usage_events: {events:?}");
    let err_ev = events.iter().find(|e| e.outcome.errors_429 == 1).expect("retried 429 event");
    let err_503 = events.iter().find(|e| e.outcome.errors_other == 1).expect("retried 503 event");
    let ok_ev = events
        .iter()
        .find(|e| e.outcome.completed_turns == 1 && e.provenance.turn_seq == Some(1))
        .expect("completed turn 1 event");
    assert_eq!(err_ev.outcome.http_attempts, 1);
    assert_eq!(err_ev.outcome.completed_turns, 0);
    assert_eq!(err_ev.outcome.requests_429_tracked, 1);
    assert_eq!(err_ev.outcome.http_status, Some(429));
    assert_eq!(err_ev.provenance.attempt_seq, 0);
    assert!(err_ev.tokens.is_none());
    assert!(err_ev.dedup_key.is_none());
    assert_eq!(err_503.outcome.http_attempts, 1);
    assert_eq!(err_503.outcome.completed_turns, 0);
    assert_eq!(err_503.outcome.errors_429, 0);
    assert_eq!(err_503.outcome.errors_other, 1);
    assert_eq!(err_503.outcome.requests_429_tracked, 1);
    assert_eq!(err_503.outcome.http_status, Some(503));
    assert_eq!(ok_ev.provenance.attempt_seq, 1);
    assert_eq!(ok_ev.outcome.http_attempts, 1);
    assert_eq!(ok_ev.outcome.requests_429_tracked, 1);
    assert!(ok_ev.outcome.is_retry);
    assert_eq!(ok_ev.outcome.http_status, None);
    assert_eq!(ok_ev.target.context_tier, impromptu_telemetry::ContextTier::Unknown);
    assert_eq!(ok_ev.target.tier_cutoff_tokens, None);
    let toks = ok_ev.tokens.as_ref().unwrap();
    assert_eq!(toks.input_uncached, Some(300));
    assert_eq!(toks.cache_read, Some(200));
    assert_eq!(toks.output_visible, Some(100));
    assert_eq!(toks.output_thought, Some(20));

    // Also verify `build_live_usage_event` preserves split cache_write buckets and ttft_ms without double-counting.
    let cw_ev = impromptu_telemetry::build_live_usage_event(
        &impromptu_telemetry::LiveEventContext {
            ts_ms: 1_760_000_000_000,
            host: "local",
            agent_id: "w-retry",
            role: None,
            session_id: None,
            task_id: None,
            turn_seq: None,
            model_hint: Some("anthropic:claude-4-sonnet"),
            model_row: None,
            agent_row: None,
            is_error_event: false,
        },
        &serde_json::json!({
            "tokens_in": 1000,
            "tokens_cache_write": 250,
            "tokens_cache_write_5m": 120,
            "tokens_cache_write_1h": 80,
            "tokens_cache_write_other": 50,
            "tokens_out": 40,
            "ttft_ms": 95,
        }),
    );
    let cw_toks = cw_ev.tokens.as_ref().unwrap();
    assert_eq!(cw_toks.cache_write_5m, Some(120));
    assert_eq!(cw_toks.cache_write_1h, Some(80));
    assert_eq!(cw_toks.cache_write_other, Some(50));
    assert_eq!(cw_ev.outcome.ttft_ms, Some(95));
    assert_eq!(cw_ev.outcome.latency_ms, None);
}

#[tokio::test]
async fn oop_telemetry_ingest_usage_and_quota_via_store_bridge_rpc() {
    use impromptu_core::plugin::{load_plugins_from_config, Capability, CapabilitySet};
    use impromptu_services::plugin_bridge::StorePluginBridge;
    use impromptu_store::open_store_path;
    use impromptu_telemetry::contract::{
        IngestQuotaParams, IngestQuotaResult, IngestUsageParams, IngestUsageResult,
        METHOD_TELEMETRY_INGEST_QUOTA, METHOD_TELEMETRY_INGEST_USAGE,
    };
    use impromptu_telemetry::{
        harness_transcript_event_id, live_turn_event_id, query_quota_profiles,
        query_quota_snapshots, query_usage_events, CallOutcome, ContextTier, ModelTargetRef,
        ObservationProvenance, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot,
        SharingScope, SourceKind, TokenUsage, UsageEvent,
    };
    use impromptu_turn::plugin::ExecPlugins;
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("bridge_e2e.db");
    let manifest_raw = std::fs::read_to_string(find_telemetry_plugin_toml()).unwrap();
    let pdir = tmp.path().join("telemetry");
    std::fs::create_dir_all(&pdir).unwrap();
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[plugins]\npaths = [\"{}\"]\n\n[plugins.telemetry]\nallow = [\"events.blocking\", \"events.observe\", \"events.emit\", \"tables\"]\nemit_allow = [\"io.stdout\"]\nread_tables = [\"models\"]\nwrite_tables = [\"usage\", \"usage_events\", \"quota_profiles\", \"quota_snapshots\", \"usage_source_cursors\"]\n",
            db.display(),
            pdir.display()
        ),
    )
    .unwrap();

    let store = open_store_path(&db).unwrap();
    let mut specs = load_plugins_from_config(Some(&cfg)).unwrap();
    specs[0].allowed = CapabilitySet(
        [
            Capability::EventsBlocking,
            Capability::EventsObserve,
            Capability::EventsEmit,
            Capability::Tables,
        ]
        .into_iter()
        .collect(),
    );
    let bridge = std::sync::Arc::new(StorePluginBridge::default());
    let mut exec = ExecPlugins::from_specs(specs)
        .with_agent_id("w-bridge")
        .with_store_bridge(bridge.clone());
    exec.prepare().await.unwrap();
    let tables = exec.declared_tables_by_plugin();
    let widgets = exec.widget_descriptors();
    let layouts = exec.layout_descriptors();
    bridge.attach(&store, "w-bridge", &tables, &widgets, &layouts).unwrap();

    let proxy = exec.plugin_proxy("telemetry").expect("telemetry plugin proxy");
    let ts = 1_760_000_000_000i64;
    let transcript = UsageEvent {
        event_id: harness_transcript_event_id("h1", "ws-a", "/tmp/t.jsonl", 5),
        dedup_key: Some("bridge-dk-1".into()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::HarnessTranscript,
            source_id: "h1".into(),
            precedence: 2,
            host: "ws-a".into(),
            agent_id: "w-bridge".into(),
            file_path_or_id: Some("/tmp/t.jsonl".into()),
            line_or_offset: Some(5),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "anthropic".into(),
            endpoint: "anthropic-direct".into(),
            bucket_key: "anthropic:sonnet".into(),
            model: "claude-sonnet-4".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_anthropic(Some(10), Some(50), None, None, None, Some(20))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            ..Default::default()
        },
    };
    let r1: IngestUsageResult = serde_json::from_value(
        proxy
            .call_rpc(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams {
                    events: vec![transcript],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r1, IngestUsageResult { inserted: 1, upgraded: 0, deduped: 0 });

    // Higher-precedence LiveTurn with same `dedup_key` replaces transcript row via `StorePluginBridge`.
    let live = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-b", 1, 0),
        dedup_key: Some("bridge-dk-1".into()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "w-bridge".into(),
            session_id: Some("sess-b".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "anthropic".into(),
            endpoint: "anthropic-direct".into(),
            bucket_key: "anthropic:sonnet".into(),
            model: "claude-sonnet-4".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_anthropic(Some(12), Some(50), None, None, None, Some(22))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            latency_ms: Some(150),
            ..Default::default()
        },
    };
    let r2: IngestUsageResult = serde_json::from_value(
        proxy
            .call_rpc(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams { events: vec![live] }).unwrap(),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r2, IngestUsageResult { inserted: 0, upgraded: 1, deduped: 0 });

    let q_res: IngestQuotaResult = serde_json::from_value(
        proxy
            .call_rpc(
                METHOD_TELEMETRY_INGEST_QUOTA,
                serde_json::to_value(IngestQuotaParams {
                    profiles: vec![QuotaProfile {
                        bucket_key: "anthropic:sonnet".into(),
                        display_name: "Sonnet".into(),
                        pool_kind: QuotaPoolKind::Model,
                        sharing_scope: SharingScope::SharedUser,
                        stale_after_ms: 900_000,
                        updated_ms: ts,
                        constraints: vec![QuotaConstraint::RollingBudget {
                            id: "5h".into(),
                            window_ms: 18_000_000,
                            unit: "pct".into(),
                            remaining_fraction: Some(0.9),
                            remaining_units: None,
                            limit_units: None,
                            reset_at_ms: Some(ts + 18_000_000),
                            burn_pct_per_hr: None,
                            eta_to_exhaust_ms: None,
                            scopes_sharing_cap: vec![],
                        }],
                        ..Default::default()
                    }],
                    snapshots: vec![QuotaSnapshot {
                        id: String::new(),
                        bucket_key: "anthropic:sonnet".into(),
                        constraint_id: "5h".into(),
                        ts_ms: ts,
                        remaining_fraction: Some(0.9),
                        ..Default::default()
                    }],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        q_res,
        IngestQuotaResult {
            profiles_upserted: 1,
            snapshots_upserted: 1,
        }
    );

    let stored_events = query_usage_events(&store, ts, Some(ts), None, 10).unwrap();
    assert_eq!(stored_events.len(), 1);
    assert_eq!(stored_events[0].provenance.source_kind, SourceKind::LiveTurn);
    assert_eq!(query_quota_profiles(&store).unwrap().len(), 1);
    assert_eq!(query_quota_snapshots(&store, Some("anthropic:sonnet"), ts, 10).unwrap().len(), 1);

    // Also test `hello.host.store_target` local SQLite fast-path upgrading row #5,010 via RPC.
    let db2 = tmp.path().join("host_target_5k.db");
    let store2 = open_store_path(&db2).unwrap();
    let mut specs2 = load_plugins_from_config(Some(&cfg)).unwrap();
    specs2[0].allowed = CapabilitySet(
        [
            Capability::EventsBlocking,
            Capability::EventsObserve,
            Capability::EventsEmit,
            Capability::Tables,
        ]
        .into_iter()
        .collect(),
    );
    let bridge2 = std::sync::Arc::new(StorePluginBridge::default());
    let mut exec2 = ExecPlugins::from_specs(specs2)
        .with_agent_id("w-host-target")
        .with_store_bridge(bridge2.clone());
    exec2.apply_host_context(&impromptu_core::plugin::HostContext {
        store_target: Some(db2.to_string_lossy().into_owned()),
        ..Default::default()
    });
    exec2.prepare().await.unwrap();
    let tables2 = exec2.declared_tables_by_plugin();
    bridge2.attach(&store2, "w-host-target", &tables2, &[], &[]).unwrap();
    let proxy2 = exec2.plugin_proxy("telemetry").expect("telemetry plugin2 proxy");

    let mut bulk = Vec::with_capacity(5_015);
    for idx in 0..5_015u64 {
        bulk.push(UsageEvent {
            event_id: harness_transcript_event_id("h5k", "ws-a", "/tmp/5k.jsonl", idx),
            dedup_key: Some(format!("dk-5k-{idx}")),
            ts_ms: ts + 10_000 + idx as i64,
            provenance: ObservationProvenance {
                source_kind: SourceKind::HarnessTranscript,
                source_id: "h5k".into(),
                precedence: 2,
                host: "ws-a".into(),
                agent_id: "w-host-target".into(),
                file_path_or_id: Some("/tmp/5k.jsonl".into()),
                line_or_offset: Some(idx),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "anthropic".into(),
                endpoint: "anthropic-direct".into(),
                bucket_key: "anthropic:sonnet".into(),
                model: "claude-sonnet-4".into(),
                context_tier: ContextTier::Unknown,
                ..Default::default()
            },
            tokens: Some(TokenUsage::from_anthropic(Some(5), Some(0), None, None, None, Some(2))),
            cost: None,
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                ..Default::default()
            },
        });
    }
    let b_res: IngestUsageResult = serde_json::from_value(
        proxy2
            .call_rpc(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams { events: bulk }).unwrap(),
                Some(Duration::from_secs(60)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(b_res.inserted, 5_015);

    let live_5010 = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-5k", 5010, 0),
        dedup_key: Some("dk-5k-5010".into()),
        ts_ms: ts + 15_010,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "w-host-target".into(),
            session_id: Some("sess-5k".into()),
            turn_seq: Some(5010),
            attempt_seq: 0,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "anthropic".into(),
            endpoint: "anthropic-direct".into(),
            bucket_key: "anthropic:sonnet".into(),
            model: "claude-sonnet-4".into(),
            context_tier: ContextTier::Unknown,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_anthropic(Some(9), Some(0), None, None, None, Some(3))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            ..Default::default()
        },
    };
    let u_res: IngestUsageResult = serde_json::from_value(
        proxy2
            .call_rpc(
                METHOD_TELEMETRY_INGEST_USAGE,
                serde_json::to_value(IngestUsageParams {
                    events: vec![live_5010],
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(u_res, IngestUsageResult { inserted: 0, upgraded: 1, deduped: 0 });
    let upgraded_row = query_usage_events(&store2, ts + 15_010, Some(ts + 15_010), None, 10).unwrap();
    assert_eq!(upgraded_row.len(), 1);
    assert_eq!(upgraded_row[0].provenance.source_kind, SourceKind::LiveTurn);

    // `tokens_cache_write_other` round-trips through `Usage`, `write_usage_meta`, and `usage_from_map`.
    let other_u = Usage {
        tokens_in: 1250,
        tokens_out: 50,
        tokens_cached: 800,
        tokens_cache_write_5m: 200,
        tokens_cache_write_1h: 100,
        tokens_cache_write_other: 50,
        ..Default::default()
    };
    let mut rep = ModelReply { text: "ok".into(), ..Default::default() };
    set_reply_usage(&mut rep, &other_u);
    assert_eq!(reply_usage(&rep), other_u);
    assert_eq!(rep.meta["tokens_cache_write_other"], json!(50));
}

#[test]
fn anthropic_unified_overage_clamps_to_zero_and_local_mine_overlay_preserves_meta() {
    use impromptu_store::{open_store_path, Caller};
    use impromptu_telemetry::quota_burn::overlay_local_mine_from_rollups;
    use impromptu_telemetry::usage_events_store::ingest_usage;
    use impromptu_telemetry::{
        live_turn_event_id, CallOutcome, ContextTier, ModelTargetRef, ObservationProvenance,
        SourceKind, TokenUsage, UsageEvent,
    };
    use impromptu_turn::quota_contract::{
        CapabilityValue, GuardrailAxis, GuardrailAxisKind, GuardrailCompleteness, QuotaConstraint,
        QuotaPoolKind, QuotaProfile, SharingScope, UnavailableReason,
    };

    let ts: i64 = 1_776_000_000_000;

    // 1. Anthropic unified rolling headers: utilization is always a 0..=1 ratio that exceeds 1.0
    //    during extra-usage overage (even with `allowed` / `allowed_warning`) and clamps to 0.0
    //    remaining — never mis-divided by 100 into ~98.95% free.
    for (util, status, expected) in [
        ("0.42", "allowed", 0.58),
        ("1.0", "allowed", 0.0),
        ("1.02", "allowed", 0.0),
        ("1.05", "allowed_warning", 0.0),
        ("1.2", "allowed", 0.0),
        ("2.5", "allowed", 0.0),
        ("0.3", "rejected", 0.0),
    ] {
        let reset_sec = ((ts + 3_600_000) / 1000).to_string();
        let hdrs = [
            ("anthropic-ratelimit-unified-5h-utilization", util),
            ("anthropic-ratelimit-unified-5h-status", status),
            ("anthropic-ratelimit-unified-5h-reset", reset_sec.as_str()),
        ];
        let prof = impromptu_telemetry::parse_anthropic_ratelimit_headers(
            &hdrs,
            "anthropic:api.anthropic.com:claude",
            "Anthropic",
            Some(200),
            ts,
        )
        .expect("anthropic profile parsed");
        let rem = prof
            .constraints
            .iter()
            .find_map(|c| match c {
                QuotaConstraint::RollingBudget { id, remaining_fraction, .. }
                    if id == "rolling_5h" =>
                {
                    *remaining_fraction
                }
                _ => None,
            })
            .expect("rolling_5h remaining_fraction");
        assert!(
            (rem - expected).abs() < 1e-9,
            "util={util} status={status}: expected {expected}, got {rem}"
        );
    }

    // 2. `overlay_local_mine_from_rollups` updates `meta["metrics5m"]` in place without stripping
    //    sibling `meta` keys (`slot_id`, `endpoint`, `context_slice`, `hidden`, `models`, etc.).
    let tmp = tempfile::tempdir().unwrap();
    let burn_store = open_store_path(tmp.path().join("telemetry.db")).unwrap();
    let caller = Caller::human("tester").unwrap();
    let guard_ev = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-gm", 1, 0),
        dedup_key: Some("dk-guard-meta".into()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "w-gm".into(),
            session_id: Some("sess-gm".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "router".into(),
            endpoint: "shared-pool-alpha".into(),
            bucket_key: "slot:alpha".into(),
            model: "slot-alpha".into(),
            context_tier: ContextTier::Unknown,
            ..Default::default()
        },
        tokens: Some(TokenUsage::from_anthropic(Some(3_000), Some(0), None, None, None, Some(600))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 3,
            completed_turns: 3,
            requests_429_tracked: 3,
            ..Default::default()
        },
    };
    ingest_usage(&burn_store, &caller, &[guard_ev]).unwrap();

    let mut profiles = vec![QuotaProfile {
        bucket_key: "slot:alpha".into(),
        provider: "router".into(),
        surface: "slot".into(),
        rollup_group: None,
        bucket_id: "alpha".into(),
        display_name: "Slot Alpha".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        stale_after_ms: 900_000,
        updated_ms: ts + 10_000,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![QuotaConstraint::SharedPoolGuardrail {
            id: "guard".into(),
            window_ms: 300_000,
            require_overload: true,
            endpoint_overloaded: Some(false),
            overload_error_rate: None,
            volume_floor_met: Some(true),
            would_trigger: Some(false),
            clamp_hours: Some(4.0),
            completeness: GuardrailCompleteness::LocalOnly,
            upstream_lag_ms: None,
            sample_ts_ms: Some(ts),
            axes: vec![GuardrailAxis {
                axis: GuardrailAxisKind::InputTps,
                unit: Some("tps".into()),
                local_mine: CapabilityValue::unavailable(UnavailableReason::ProviderDoesNotReport),
                account_mine: CapabilityValue::unavailable(UnavailableReason::CollectorOnly),
                pool_total: CapabilityValue::reported(500.0, ts),
                share: CapabilityValue::unavailable(UnavailableReason::CollectorOnly),
                limit_share: Some(0.25),
                min_floor: None,
            }],
        }],
        health_signals: None,
        meta: Some(json!({
            "slotId": "slot-alpha",
            "slot_id": "slot-alpha",
            "endpoint": "shared-pool-alpha",
            "context_slice": "sc",
            "hidden": true,
            "models": ["slot-alpha"],
            "metrics5m": [
                { "id": "input_tps", "label": "Input tok/s", "unit": "tps", "pool": 500.0, "shareLimit": 0.25 }
            ]
        })),
    }];
    overlay_local_mine_from_rollups(&burn_store, &mut profiles, ts + 10_000).unwrap();
    let meta_after = profiles[0].meta.as_ref().expect("meta preserved");
    assert_eq!(meta_after["slotId"], json!("slot-alpha"));
    assert_eq!(meta_after["slot_id"], json!("slot-alpha"));
    assert_eq!(meta_after["endpoint"], json!("shared-pool-alpha"));
    assert_eq!(meta_after["context_slice"], json!("sc"));
    assert_eq!(meta_after["hidden"], json!(true));
    assert_eq!(meta_after["models"], json!(["slot-alpha"]));
    assert_eq!(meta_after["metrics5m"][0]["localMine"], json!(10.0));
    assert_eq!(meta_after["metrics5m"][0]["shareFromLocalFallback"], json!(true));
}
