use impromptu_host::{ContextToolExt, ContextTurnExt, FuncToolExt, OutputTurnExt};
#[path = "../../../host/tests/common/mod.rs"]
mod common;

use common::{reply_text, EchoModel, MockModel};
use impromptu_host::plugin::{
    ExecPlugins, HelloParams, HelloReply, PluginManifest, ShutdownParams, CORE_PLUGIN_RPC_VERSION,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_host::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Event, EventQueue, Output};
use impromptu_turn::{
    run_plugin_io, summarize_turn_error, TurnConfig, Turn, TurnRuntime,
    DEFAULT_ERROR_MAX_CHARS, TURN_ERROR_EVENT, TURN_STATE_KEY,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn find_turn_bin() -> PathBuf {
    if let Some(pb) =
        option_env!("CARGO_BIN_EXE_impromptu-turn").map(PathBuf::from).filter(|p| p.exists())
    {
        return absolutize(pb);
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1).take(5) {
            for cand in [
                anc.join("impromptu-turn"),
                anc.join("plugins/turn/impromptu-turn"),
                anc.join("debug/impromptu-turn"),
            ] {
                if cand.is_file() {
                    return absolutize(cand);
                }
            }
        }
    }
    PathBuf::from("impromptu-turn")
}

#[tokio::test]
async fn oop_turn_plugin_hello_events_and_shutdown_over_rpc() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let server = tokio::spawn(async move {
        let _ = run_plugin_io(sr, sw, TurnRuntime::new(TurnConfig { max_model_retries: 4, ..Default::default() })).await;
    });

    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams { rpc_version: CORE_PLUGIN_RPC_VERSION, ..Default::default() },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("turn"));

    let rt = TurnRuntime::new(TurnConfig { max_model_retries: 4, ..Default::default() });
    let r1 = rt
        .handle_event_with_meta("turn.start", &json!({"turn": 1, "source": "prompt"}), None)
        .unwrap();
    assert_eq!(
        r1.patch.as_ref().unwrap().plugin_state_patch[TURN_STATE_KEY]["active_turn"],
        json!(1)
    );
    let r2 = rt
        .handle_event_with_meta("turn.done", &json!({"turn": 1, "status": "ok", "steps": 2}), None)
        .unwrap();
    assert_eq!(
        r2.patch.as_ref().unwrap().plugin_state_patch[TURN_STATE_KEY]["turns_completed"],
        json!(1)
    );

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!(ShutdownParams { reason: "test".into() }))
        .await
        .unwrap();
    drop(peer);
    let _ = server.await;
}

#[tokio::test]
async fn exec_plugins_loads_manifest_and_drives_turn_callbacks() {
    let manifest_raw = include_str!("../plugin.toml");
    let parsed: PluginManifest = toml::from_str(manifest_raw).unwrap();
    assert_eq!(parsed.name.as_deref(), Some("turn"));

    let dir = tempfile::tempdir().unwrap();
    let pdir = dir.path().join("turn-plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let bin = find_turn_bin();
    std::fs::write(
        pdir.join("plugin.toml"),
        manifest_raw.replace("cmd = [\"impromptu-turn\"]", &format!("cmd = [\"{}\"]", bin.display())),
    )
    .unwrap();
    let cfg = dir.path().join("cfg.toml");
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.turn]\nallow = [\"events.blocking\", \"events.emit\", \"events.observe\"]\n",
            pdir.display()
        ),
    )
    .unwrap();

    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap();
    oop.prepare().await.unwrap();
    let mut ctx = Context::default().with(|c| {
        oop.register(c);
        Turn::default().register(c);
        c.set_model(Arc::new(EchoModel));
        c.source(|s, _| async move {
            s.push(Event::new("external", json!({"source": "cli", "text": "hello-turn"})));
            s.push(Event::new("shutdown", serde_json::Value::Null));
        });
    });
    let out = ctx.run().await.unwrap();
    let echoed = out.as_text().expect("echo text");
    assert!(
        echoed.starts_with("echo: hello-turn\nnow: ") && echoed.ends_with(" (UTC)"),
        "unexpected echo output: {echoed:?}"
    );
    let turn_st = ctx.plugin_state_get(TURN_STATE_KEY).unwrap_or_else(|| {
        panic!("missing {TURN_STATE_KEY}; ps={:?}, msgs={:?}", ctx.turn_state().plugin_state, ctx.turn_state().messages)
    });
    assert_eq!(turn_st["turns_completed"], json!(1));
    assert_eq!(turn_st["last_status"], json!("completed"));
}

#[tokio::test]
async fn turn_plugin_in_turn_background_spawn_does_not_block_turn_and_emits_completion_event() {
    use common::AsyncModel;
    use impromptu_core::{Func, Output};
    use impromptu_host::{Message, ModelReply};
    use std::sync::{atomic::{AtomicUsize, Ordering}, Mutex};
    use tokio::sync::Notify;

    let bg_gate = Arc::new(Notify::new());
    let bg_started = Arc::new(Notify::new());
    let step = Arc::new(AtomicUsize::new(0));
    let (g2, s2, st2) = (bg_gate.clone(), bg_started.clone(), step.clone());
    let mut ctx = Context::with_model(Arc::new(AsyncModel(move |_: Vec<Message>| {
        let n = st2.fetch_add(1, Ordering::SeqCst);
        async move {
            if n == 0 {
                Ok(ModelReply {
                    calls: vec![common::tc("c_bg", "bg_sidecar", json!({"input": "bg-sidecar"}))],
                    ..Default::default()
                })
            } else {
                Ok(ModelReply { text: "turn1-ok".into(), ..Default::default() })
            }
        }
    })));
    Turn::default().register(&mut ctx);
    ctx.tool(Func::tool(
        json!({"name": "bg_sidecar", "description": "bg sidecar", "parameters": {"type": "OBJECT", "properties": {"input": {"type": "STRING"}}}}),
        move |inp| {
            let (s2, g2) = (s2.clone(), g2.clone());
            async move {
                let c = inp.ctx().unwrap().clone();
                tokio::spawn(async move {
                    s2.notify_one();
                    g2.notified().await;
                    let _ = c
                        .emit(Event::new("sidecar.completed", json!({"output": "bg-done"})), None)
                        .await;
                });
                Ok(Output::text("started"))
            }
        },
    ));

    let seen = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let seen_c = seen.clone();
    let done_n = Arc::new(Notify::new());
    let dn = done_n.clone();
    ctx.on("bg.done", ["sidecar.completed"], move |inp, _| {
        let (seen_c, dn) = (seen_c.clone(), dn.clone());
        let pl = inp.event.payload.clone();
        async move {
            seen_c.lock().unwrap().push(pl);
            dn.notify_one();
            Ok(Output::default())
        }
    });

    let turn_done = Arc::new(Notify::new());
    let td = turn_done.clone();
    ctx.on("t1.done", ["turn.done"], move |_, _| {
        td.notify_one();
        async { Ok(Output::default()) }
    });

    ctx.source(move |sink, _| {
        let (td, bs, bg, dn) =
            (turn_done.clone(), bg_started.clone(), bg_gate.clone(), done_n.clone());
        async move {
            sink.push(Event::new("external", json!({"source": "chat", "text": "go"})));
            tokio::time::timeout(Duration::from_secs(2), td.notified())
                .await
                .expect("Turn 1 must finish while background sidecar is still gated");
            bs.notified().await;
            bg.notify_one();
            tokio::time::timeout(Duration::from_secs(2), dn.notified())
                .await
                .expect("sidecar.completed must reach Turn event loop");
            sink.push(Event::new("shutdown", serde_json::Value::Null));
        }
    });

    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("turn1-ok"));
    let evs = seen.lock().unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0]["output"], json!("bg-done"));
}

#[tokio::test]
async fn oop_turn_runtime_emits_non_spam_turn_error_and_resets_on_recovery() {
    let rt = TurnRuntime::new(TurnConfig { max_model_retries: 2, ..Default::default() });
    let _ = rt
        .handle_event_with_meta(
            "turn.start",
            &json!({"turn": 1, "source": "store:worker", "trigger_kind": "external"}),
            None,
        )
        .unwrap();

    // First standalone turn.done(status="error") emits turn.error and marks status="error".
    let r_err1 = rt
        .handle_event_with_meta(
            "turn.done",
            &json!({"turn": 1, "status": "error", "steps": 3, "error": "[model error: ENOSPC]"}),
            None,
        )
        .unwrap();
    let st1 = &r_err1.patch.as_ref().unwrap().plugin_state_patch[TURN_STATE_KEY];
    assert_eq!(st1["status"], json!("error"));
    assert_eq!(st1["consecutive_errors"], json!(1));
    assert_eq!(st1["last_error"], json!("[model error: ENOSPC]"));
    assert_eq!(r_err1.emit.len(), 1);
    assert_eq!(r_err1.emit[0].kind, TURN_ERROR_EVENT);
    assert_eq!(r_err1.emit[0].payload["source"], json!("store:worker"));

    // Identical repeat within cooldown suppresses duplicate EmitMsg while tracking count.
    let r_err2 = rt
        .handle_event_with_meta(
            "turn.done",
            &json!({"turn": 2, "status": "error", "steps": 1, "error": "[model error: ENOSPC]"}),
            None,
        )
        .unwrap();
    let st2 = &r_err2.patch.as_ref().unwrap().plugin_state_patch[TURN_STATE_KEY];
    assert_eq!(st2["consecutive_errors"], json!(2));
    assert_eq!(st2["last_error_suppressed"], json!(true));
    assert!(r_err2.emit.is_empty(), "identical repeat error within cooldown must be suppressed");

    // Pre-dispatched turn.done(status="error") from finish_turn must NOT double-emit turn.error.
    let r_pre = rt
        .handle_event_with_meta(
            "turn.done",
            &json!({
                "turn": 3,
                "status": "error",
                "steps": 1,
                "error": "distinct err",
                "turn_error_dispatched": true
            }),
            None,
        )
        .unwrap();
    assert!(r_pre.emit.is_empty());

    // Empty/whitespace error field must fall back to final_text rather than short-circuiting.
    let r_fallback = rt
        .handle_event_with_meta(
            "turn.done",
            &json!({
                "turn": 5,
                "status": "error",
                "steps": 1,
                "error": "   ",
                "final_text": "real fallback error"
            }),
            None,
        )
        .unwrap();
    let st_fb = &r_fallback.patch.as_ref().unwrap().plugin_state_patch[TURN_STATE_KEY];
    assert_eq!(st_fb["last_error"], json!("real fallback error"));
    assert_eq!(r_fallback.emit.len(), 1);
    assert_eq!(r_fallback.emit[0].payload["error"], json!("real fallback error"));

    // Subsequent completed turn clears error state and resets status to idle.
    let r_ok = rt
        .handle_event_with_meta(
            "turn.done",
            &json!({"turn": 6, "status": "completed", "steps": 1}),
            None,
        )
        .unwrap();
    let st_ok = &r_ok.patch.as_ref().unwrap().plugin_state_patch[TURN_STATE_KEY];
    assert_eq!(st_ok["status"], json!("idle"));
    assert_eq!(st_ok["consecutive_errors"], json!(0));
    assert!(st_ok.get("last_error").is_none());
    assert!(r_ok.emit.is_empty());
}

#[tokio::test]
async fn turn_error_emits_bounded_signal_wakes_lead_and_suppresses_repeat_burst() {
    use tokio::sync::Notify;

    let long_enospc = format!(
        "swarm/model-alpha transport: failed to create temp curl body:\nNo space left on device (os error 28)\n{}",
        "trace_frame ".repeat(80)
    );
    assert!(long_enospc.chars().count() > DEFAULT_ERROR_MAX_CHARS);
    let summarized = summarize_turn_error(&format!("héllo   wörld\n{}", "x".repeat(40)), 16);
    assert_eq!(summarized.chars().count(), 16);
    assert!(summarized.ends_with("..."));

    // Worker fails Turn 1 (2 model attempts via model.error retry hook -> 1 terminal turn.error),
    // fails queued burst Turns 2 & 3 with identical error (suppressed + bounded backoff),
    // recovers on Turn 4, then fails Turn 5 with a distinct error.
    let worker_model = Arc::new(MockModel::scripted(vec![
        Err(long_enospc.clone()),
        Err(long_enospc.clone()),
        Err(long_enospc.clone()),
        Err(long_enospc.clone()),
        Err(long_enospc.clone()),
        Err(long_enospc.clone()),
        reply_text("worker-recovered"),
        Err("rate limited 429".into()),
        Err("rate limited 429".into()),
    ]));
    let lead_model = Arc::new(MockModel::scripted(vec![
        reply_text("lead-handled-enospc"),
        reply_text("lead-handled-429"),
    ]));

    let lead_wakes = Arc::new(Mutex::new(Vec::<String>::new()));
    let lw = lead_wakes.clone();
    let lead_q_ref = Arc::new(Mutex::new(None::<EventQueue>));
    let lqr_src = lead_q_ref.clone();
    let lead_done = Arc::new(Notify::new());
    let ld_cb = lead_done.clone();

    let mut lead_ctx = Context::with_model(lead_model);
    Turn::default().register(&mut lead_ctx);
    lead_ctx.on("lead_wake_obs", ["turn.done"], move |inp, _| {
        let lw = lw.clone();
        let ld_cb = ld_cb.clone();
        let reply = inp.event.payload["reply"].as_str().unwrap_or("").to_string();
        async move {
            lw.lock().unwrap().push(reply);
            ld_cb.notify_one();
            Ok(Output::default())
        }
    });
    let lead_stop = Arc::new(Notify::new());
    let ls_src = lead_stop.clone();
    lead_ctx.source(move |sink, stop| {
        *lqr_src.lock().unwrap() = Some(sink.clone());
        let ls_src = ls_src.clone();
        async move {
            tokio::select! {
                _ = stop.cancelled() => {}
                _ = ls_src.notified() => {
                    sink.push(Event::new("shutdown", Value::Null));
                }
            }
        }
    });
    let lead_handle = tokio::spawn(async move { lead_ctx.run().await });
    for _ in 0..50 {
        if lead_q_ref.lock().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let lead_q = lead_q_ref.lock().unwrap().clone().expect("lead EventQueue ready");

    let turn_errors = Arc::new(Mutex::new(Vec::<Value>::new()));
    let te_obs = turn_errors.clone();
    let done_events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let de_obs = done_events.clone();
    let worker_done_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let wdc = worker_done_count.clone();
    let worker_done_notify = Arc::new(Notify::new());
    let wdn = worker_done_notify.clone();
    let lead_q_relay = lead_q.clone();

    let mut worker_ctx = Context::with_model(worker_model);
    Turn::default().register(&mut worker_ctx);
    impromptu_turn::TurnRetry::new(1).register(&mut worker_ctx);
    worker_ctx.on("retry_once", ["model.error"], |inp, _| async move {
        let retry = inp.event.payload["attempt"].as_u64() == Some(0);
        Ok(Output::default().with_retry(retry))
    });
    worker_ctx.on("worker_done_obs", ["turn.done"], move |inp, _| {
        de_obs.lock().unwrap().push(inp.event.payload.clone());
        wdc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        wdn.notify_one();
        async { Ok(Output::default()) }
    });
    worker_ctx.on("worker_err_wake_lead", [TURN_ERROR_EVENT], move |inp, _| {
        let te_obs = te_obs.clone();
        let lq = lead_q_relay.clone();
        let pl = inp.event.payload.clone();
        async move {
            te_obs.lock().unwrap().push(pl.clone());
            // No manual suppressed filter needed: finish_turn suppresses repeat turn.error emits.
            lq.push(Event::new(
                "external",
                json!({
                    "source": "worker.error",
                    "text": format!("worker turn {} error: {}", pl["turn"], pl["error"].as_str().unwrap_or(""))
                }),
            ));
            Ok(Output::default())
        }
    });

    let worker_stop = Arc::new(Notify::new());
    let ws_src = worker_stop.clone();
    let worker_q = EventQueue::default();
    for i in 1..=3 {
        worker_q.push(Event::new(
            "external",
            json!({"source": "store:default:role:worker", "text": format!("queued-msg-{i}")}),
        ));
    }
    let wq_src = worker_q.clone();
    worker_ctx.event_queue = Some(worker_q);
    worker_ctx.source(move |sink, stop| {
        let ws_src = ws_src.clone();
        async move {
            tokio::select! {
                _ = stop.cancelled() => {}
                _ = ws_src.notified() => {
                    sink.push(Event::new("shutdown", Value::Null));
                }
            }
        }
    });

    let t0 = std::time::Instant::now();
    let worker_handle = tokio::spawn(async move {
        let res = worker_ctx.run().await;
        (res, worker_ctx.turn_state())
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        while worker_done_count.load(std::sync::atomic::Ordering::SeqCst) < 3 {
            worker_done_notify.notified().await;
        }
    })
    .await
    .expect("3 queued error turns must complete");
    let burst_elapsed = t0.elapsed();
    assert!(
        burst_elapsed >= Duration::from_millis(120),
        "expected bounded backoff >= 120ms across 3 consecutive error turns, got {burst_elapsed:?}"
    );
    tokio::time::timeout(Duration::from_secs(2), lead_done.notified())
        .await
        .expect("lead must wake on first terminal turn error");
    assert_eq!(lead_wakes.lock().unwrap().as_slice(), ["lead-handled-enospc"]);

    wq_src.push(Event::new("external", json!({"source": "store:default:role:worker", "text": "recover"})));
    tokio::time::timeout(Duration::from_secs(2), async {
        while worker_done_count.load(std::sync::atomic::Ordering::SeqCst) < 4 {
            worker_done_notify.notified().await;
        }
    })
    .await
    .expect("recovery turn must complete");
    wq_src.push(Event::new("external", json!({"source": "store:default:role:worker", "text": "fail-429"})));
    tokio::time::timeout(Duration::from_secs(2), async {
        while worker_done_count.load(std::sync::atomic::Ordering::SeqCst) < 5 {
            worker_done_notify.notified().await;
        }
    })
    .await
    .expect("distinct error turn must complete");
    tokio::time::timeout(Duration::from_secs(2), lead_done.notified())
        .await
        .expect("lead must wake on distinct post-recovery turn error");
    assert_eq!(
        lead_wakes.lock().unwrap().as_slice(),
        ["lead-handled-enospc", "lead-handled-429"]
    );

    worker_stop.notify_one();
    lead_stop.notify_one();
    let (_, worker_state) = tokio::time::timeout(Duration::from_secs(2), worker_handle).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), lead_handle).await.unwrap().unwrap().unwrap();

    let errs = turn_errors.lock().unwrap();
    assert_eq!(errs.len(), 2, "expected 2 emitted turn.error events (Turn 1 + Turn 5), got: {errs:?}");
    assert_eq!(errs[0]["turn"], json!(1));
    assert_eq!(errs[0]["suppressed"], json!(false));
    assert_eq!(errs[0]["consecutive_errors"], json!(1));
    assert_eq!(errs[0]["source"], json!("store:default:role:worker"));
    assert_eq!(errs[0]["trigger_kind"], json!("external"));
    let e0 = errs[0]["error"].as_str().unwrap();
    assert!(e0.chars().count() <= DEFAULT_ERROR_MAX_CHARS && e0.ends_with("...") && !e0.contains('\n'));
    assert_eq!(errs[1]["turn"], json!(5));
    assert_eq!(errs[1]["suppressed"], json!(false));
    assert_eq!(errs[1]["consecutive_errors"], json!(1));

    let dones = done_events.lock().unwrap();
    assert_eq!(dones.len(), 5);
    assert_eq!(dones[0]["suppressed"], json!(false));
    assert_eq!(dones[1]["suppressed"], json!(true));
    assert_eq!(dones[2]["suppressed"], json!(true));
    assert_eq!(dones[4]["suppressed"], json!(false));

    assert_eq!(worker_state.plugin_state[TURN_STATE_KEY]["status"], json!("error"));
    assert_eq!(worker_state.plugin_state[TURN_STATE_KEY]["consecutive_errors"], json!(1));
    assert_eq!(worker_state.plugin_state[TURN_STATE_KEY]["last_error_suppressed"], json!(false));
}

#[tokio::test]
async fn finite_failing_source_exits_promptly_without_waiting_backoff() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let done_at = Arc::new(Mutex::new(None::<std::time::Instant>));
    let da = done_at.clone();
    let count = Arc::new(AtomicUsize::new(0));
    let cnt = count.clone();
    let model = Arc::new(MockModel::scripted(vec![
        Err("err-1".into()),
        Err("err-1".into()),
        Err("err-1".into()),
    ]));
    let mut ctx = Context::with_model(model);
    Turn::new(TurnConfig { max_model_retries: 0, ..Default::default() }).register(&mut ctx);
    ctx.on("done_stamp", ["turn.done"], move |_, _| {
        if cnt.fetch_add(1, Ordering::SeqCst) == 2 {
            *da.lock().unwrap() = Some(std::time::Instant::now());
        }
        async { Ok(Output::default()) }
    });
    // Finite source pushes 3 failing prompts and immediately exits (no remaining bg work).
    ctx.source(|sink, _| async move {
        for i in 1..=3 {
            sink.push(Event::new("external", json!({"source": "finite", "text": format!("p{i}")})));
        }
    });
    let err = tokio::time::timeout(Duration::from_secs(2), ctx.run())
        .await
        .expect("finite failing source must complete")
        .unwrap_err();
    assert!(err.contains("err-1"), "got {err}");
    let after_turn3 = done_at.lock().unwrap().expect("3rd turn completed").elapsed();
    // 3rd consecutive error would schedule a 200ms backoff; with finite exited bg it must exit immediately.
    assert!(
        after_turn3 < Duration::from_millis(80),
        "expected prompt exit without sleeping 200ms backoff, took {after_turn3:?}"
    );
}

#[test]
fn manifest_matches_contract_constants() {
    use impromptu_turn::contract;

    let doc: toml::Value = toml::from_str(include_str!("../plugin.toml")).expect("valid plugin.toml");

    assert_eq!(doc["name"].as_str(), Some(contract::PLUGIN_NAME));
    assert_eq!(doc["version"].as_str(), Some(contract::PLUGIN_VERSION));
    assert_eq!(doc["rpc_version"].as_integer(), Some(contract::RPC_VERSION as i64));

    fn str_list(v: &toml::Value) -> Vec<&str> {
        v.as_array()
            .expect("expected TOML array")
            .iter()
            .map(|x| x.as_str().expect("expected string item"))
            .collect()
    }
    assert_eq!(str_list(&doc["consumes"]), contract::TURN_CONSUMED_EVENTS);
    assert_eq!(str_list(&doc["emits"]), contract::TURN_EMITTED_EVENTS);
    assert_eq!(str_list(&doc["capabilities"]["emit_allow"]), contract::TURN_EMITTED_EVENTS);

    let cb_patterns: Vec<&str> = doc["callbacks"]
        .as_array()
        .expect("callbacks array")
        .iter()
        .map(|cb| cb["pattern"].as_str().expect("callback pattern"))
        .collect();
    assert_eq!(cb_patterns, contract::TURN_CONSUMED_EVENTS);
}

#[tokio::test]
async fn live_ndjson_rpc_methods_and_hello_match_contract_and_builder() {
    use impromptu_host::plugin::{
        EventHandleResult, EventParams, HelloReply, HostContext, ShutdownParams,
    };
    use impromptu_host::rpc::{MethodSpec, RpcPeer, RpcRegistry};
    use impromptu_turn::{contract, plugin_builder, TurnRuntime, TURN_DONE_EVENT, TURN_START_EVENT};
    use std::process::Stdio;

    let bin = find_turn_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", bin.display()));
    let child_stdin = child.stdin.take().expect("child stdin");
    let child_stdout = child.stdout.take().expect("child stdout");
    let peer = RpcPeer::spawn(BufReader::new(child_stdout), child_stdin, RpcRegistry::new());

    let rpc_timeout = Some(Duration::from_secs(5));
    // 1. Live `plugin/hello` with `config: Value::Null` must succeed and advertise `TurnConfig` schema + callbacks.
    let hello: HelloReply = serde_json::from_value(
        peer.call(
            contract::METHOD_PLUGIN_HELLO,
            json!(HelloParams {
                rpc_version: contract::RPC_VERSION,
                agent_id: "parity-test".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.emit".into(),
                    "events.observe".into(),
                ],
                host: HostContext::default(),
                config: Value::Null,
                auth_token: None,
                ..Default::default()
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live plugin/hello with null config"),
    )
    .expect("deserialize HelloReply");
    assert_eq!(hello.name.as_deref(), Some(contract::PLUGIN_NAME));
    assert_eq!(hello.version.as_deref(), Some(contract::PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, contract::RPC_VERSION);
    let hello_patterns: Vec<&str> = hello.events.iter().map(|c| c.pattern.as_str()).collect();
    assert_eq!(hello_patterns, contract::TURN_CONSUMED_EVENTS);
    assert_eq!(
        hello.config_schema,
        Some(contract::config_schema()),
        "live plugin/hello config_schema must match TurnConfig JsonSchema"
    );

    // 2. 3-way parity: `contract::methods()` == `plugin_builder(...).method_specs()` == live NDJSON `rpc/methods`!
    let live_methods_val: Value = peer
        .call(contract::RPC_METHODS_METHOD, Value::Null, rpc_timeout, None)
        .await
        .expect("live rpc/methods");
    let mut live_specs: Vec<MethodSpec> = serde_json::from_value(
        live_methods_val.get("methods").cloned().unwrap_or(live_methods_val),
    )
    .expect("deserialize live MethodSpec list");
    live_specs.retain(|m| {
        m.method != contract::RPC_METHODS_METHOD && m.method != contract::RPC_CANCEL_METHOD
    });
    live_specs.sort_by(|a, b| a.method.cmp(&b.method));

    let mut builder_specs = plugin_builder(TurnRuntime::default())
        .method_specs()
        .expect("plugin_builder.method_specs()");
    builder_specs.retain(|m| {
        m.method != contract::RPC_METHODS_METHOD && m.method != contract::RPC_CANCEL_METHOD
    });
    builder_specs.sort_by(|a, b| a.method.cmp(&b.method));

    let contract_specs = contract::methods();
    assert_eq!(
        builder_specs, contract_specs,
        "plugin_builder.method_specs() drifted from contract::methods()"
    );
    assert_eq!(
        live_specs, contract_specs,
        "live impromptu-turn NDJSON rpc/methods drifted from contract::methods()"
    );
    for m in &contract_specs {
        assert!(
            m.input_schema.is_object(),
            "MethodSpec '{}' must declare object input_schema",
            m.method
        );
        if m.method != contract::METHOD_PLUGIN_SHUTDOWN {
            assert!(
                m.output_schema.as_ref().is_some_and(Value::is_object),
                "RPC MethodSpec '{}' must declare object output_schema",
                m.method
            );
        }
    }

    // 3. Exercise live `plugin/hello` config validation & overrides:
    //    (a) malformed config MUST fail closed with InvalidParams (-32602);
    //    (b) valid config override (`max_model_retries: 5`) MUST apply to subsequent `event/handle` patches!
    let bad_err = peer
        .call(
            contract::METHOD_PLUGIN_HELLO,
            json!(HelloParams {
                rpc_version: contract::RPC_VERSION,
                agent_id: "parity-test".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.emit".into(),
                    "events.observe".into(),
                ],
                host: HostContext::default(),
                config: json!({ "max_model_retries": "bad" }),
                auth_token: None,
                ..Default::default()
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect_err("malformed plugin/hello config must fail closed");
    assert_eq!(
        bad_err.code,
        impromptu_host::rpc::RpcErrorCode::InvalidParams.code(),
        "expected -32602 InvalidParams for malformed TurnConfig, got: {bad_err:?}"
    );

    let _: HelloReply = serde_json::from_value(
        peer.call(
            contract::METHOD_PLUGIN_HELLO,
            json!(HelloParams {
                rpc_version: contract::RPC_VERSION,
                agent_id: "parity-test".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.emit".into(),
                    "events.observe".into(),
                ],
                host: HostContext::default(),
                config: json!({ "max_model_retries": 5 }),
                auth_token: None,
                ..Default::default()
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live plugin/hello with valid TurnConfig override"),
    )
    .expect("deserialize HelloReply after override");

    // 4. Exercise live NDJSON `event/handle` (`turn.start`, `steer`, `turn.done` ok + error) and
    //    deserialize EVERY emitted `plugin_state["turn"]` patch into `contract::TurnContractState`
    //    (`deny_unknown_fields`) AND the `turn.error` emit into `contract::TurnErrorPayload`!
    let parse_turn_state = |res: &EventHandleResult| -> contract::TurnState {
        let patch = res.patch.as_ref().expect("expected state patch");
        let turn_val = patch
            .plugin_state_patch
            .get(TURN_STATE_KEY)
            .expect("expected plugin_state[\"turn\"] entry");
        serde_json::from_value(turn_val.clone())
            .expect("plugin_state[\"turn\"] must match contract::TurnContractState (deny_unknown_fields)")
    };

    let start_res: EventHandleResult = serde_json::from_value(
        peer.call(
            contract::METHOD_EVENT_HANDLE,
            json!(EventParams {
                kind: TURN_START_EVENT.into(),
                payload: json!({ "turn": 1, "source": "cli", "trigger_kind": "user" }),
                state: None,
                state_meta: None,
                turn: 1,
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live event/handle turn.start"),
    )
    .expect("deserialize start EventHandleResult");
    let st_start = parse_turn_state(&start_res);
    assert_eq!(st_start.max_model_retries, 5);
    assert_eq!(st_start.active_turn, Some(1));
    assert_eq!(st_start.status.as_deref(), Some("running"));
    assert_eq!(st_start.source.as_deref(), Some("cli"));
    assert_eq!(st_start.trigger_kind.as_deref(), Some("user"));

    let steer_res: EventHandleResult = serde_json::from_value(
        peer.call(
            contract::METHOD_EVENT_HANDLE,
            json!(EventParams {
                kind: contract::TURN_STEER_EVENT.into(),
                payload: json!({ "text": "tighten tests" }),
                state: None,
                state_meta: None,
                turn: 1,
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live event/handle steer"),
    )
    .expect("deserialize steer EventHandleResult");
    let st_steer = parse_turn_state(&steer_res);
    assert_eq!(st_steer.steered, Some(true));
    assert_eq!(st_steer.last_steer.as_deref(), Some("tighten tests"));

    let done_err_res: EventHandleResult = serde_json::from_value(
        peer.call(
            contract::METHOD_EVENT_HANDLE,
            json!(EventParams {
                kind: TURN_DONE_EVENT.into(),
                payload: json!({
                    "turn": 1,
                    "steps": 2,
                    "status": "error",
                    "final_text": "simulated disk full ENOSPC",
                }),
                state: None,
                state_meta: None,
                turn: 1,
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live event/handle turn.done(error)"),
    )
    .expect("deserialize error done EventHandleResult");
    let st_err = parse_turn_state(&done_err_res);
    assert_eq!(st_err.max_model_retries, 5);
    assert_eq!(st_err.status.as_deref(), Some("error"));
    assert_eq!(st_err.last_status.as_deref(), Some("error"));
    assert_eq!(st_err.last_steps, Some(2));
    assert_eq!(st_err.consecutive_errors, Some(1));
    assert_eq!(st_err.last_error_suppressed, Some(false));
    assert_eq!(done_err_res.emit.len(), 1);
    assert_eq!(done_err_res.emit[0].kind, TURN_ERROR_EVENT);
    let err_dto: contract::TurnErrorPayload =
        serde_json::from_value(done_err_res.emit[0].payload.clone())
            .expect("turn.error payload must match contract::TurnErrorPayload (deny_unknown_fields)");
    assert_eq!(err_dto.turn, 1);
    assert_eq!(err_dto.steps, 2);
    assert_eq!(err_dto.status, "error");
    assert!(err_dto.error.contains("ENOSPC"));
    assert_eq!(err_dto.consecutive_errors, 1);
    assert!(!err_dto.suppressed);

    let done_ok_res: EventHandleResult = serde_json::from_value(
        peer.call(
            contract::METHOD_EVENT_HANDLE,
            json!(EventParams {
                kind: TURN_DONE_EVENT.into(),
                payload: json!({ "turn": 2, "steps": 1, "status": "ok" }),
                state: None,
                state_meta: None,
                turn: 2,
            }),
            rpc_timeout,
            None,
        )
        .await
        .expect("live event/handle turn.done(ok)"),
    )
    .expect("deserialize ok done EventHandleResult");
    let st_ok = parse_turn_state(&done_ok_res);
    assert_eq!(st_ok.last_status.as_deref(), Some("ok"));
    assert_eq!(st_ok.consecutive_errors, Some(0));

    peer.notify(
        contract::METHOD_PLUGIN_SHUTDOWN,
        json!(ShutdownParams { reason: "parity_done".into() }),
    )
    .await
    .expect("live plugin/shutdown");
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(3), child.wait())
        .await
        .expect("impromptu-turn should exit promptly after plugin/shutdown")
        .expect("wait child");
    assert!(status.success(), "impromptu-turn exited with {status}");
}

#[tokio::test]
async fn turn_plugin_reads_turn_config_from_external_state_io() {
    use impromptu_core::{StateFn, StatePutFn};
    use impromptu_host::{ChunkSink, ContextTurnExt, Message, Model, ModelReply};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let backing = Arc::new(Mutex::new(std::collections::BTreeMap::from([(
        "turn.config".to_string(),
        json!({ "max_model_retries": 2 }),
    )])));
    let r = Arc::clone(&backing);
    let get: StateFn = Arc::new(move |k| {
        let v = r.lock().unwrap().get(&k).cloned();
        Box::pin(async move { Ok(v) })
    });
    let w = Arc::clone(&backing);
    let put: StatePutFn = Arc::new(move |patch| {
        let mut g = w.lock().unwrap();
        for (k, v) in patch {
            match v {
                Some(v) => {
                    g.insert(k, v);
                }
                None => {
                    g.remove(&k);
                }
            }
        }
        Box::pin(async { Ok(()) })
    });

    struct RetryModel(Arc<AtomicUsize>);
    impl Model for RetryModel {
        fn complete<'life0, 'life1, 'life2, 'life3, 'async_trait>(
            &'life0 self,
            _messages: &'life1 [Message],
            _tools: &'life2 [Value],
            _on_chunk: ChunkSink<'life3>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<ModelReply, String>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            'life3: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    Err(format!("transient failure #{n}"))
                } else {
                    Ok(ModelReply {
                        text: "recovered via external state_io".into(),
                        ..Default::default()
                    })
                }
            })
        }
    }

    // Request retry on `model.error`; `step_model` caps retries at `turn.config.max_model_retries`
    // read through external `state_io` (default is 3; set 2 -> succeeds on attempt 3, then tighten
    // external `turn.config` to `max_model_retries: 1` -> stops after attempt 2!).
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut ctx = Context::with_model(Arc::new(RetryModel(Arc::clone(&attempts))));
    ctx.set_state_io(get.clone(), put.clone());
    ctx.on("always_retry", ["model.error"], |_, _| async {
        Ok(impromptu_host::OutputTurnExt::with_retry(
            Output::default(),
            true,
        ))
    });
    // Confirm `ctx.plugin_state()` has NO `"turn.config"` copy.
    assert!(ctx.plugin_state_get("turn.config").is_none());
    Turn::default().register(&mut ctx);
    impromptu_turn::TurnRetry::default().register(&mut ctx);
    ctx.source(|q, _| async move {
        q.push(Event::new("external", json!({ "source": "u", "text": "hello" })));
        q.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.expect("max_model_retries=2 should succeed on 3rd attempt");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert!(
        ctx.turn_state()
            .messages
            .iter()
            .any(|m| format!("{m:?}").contains("recovered via external state_io"))
    );

    // Tighten external `turn.config` to `max_model_retries: 1` (0 in `TurnState.plugin_state`):
    // fails after 2 attempts (initial + 1 retry), proving `step_model` read external `state_io`
    // rather than falling back to default (3).
    backing
        .lock()
        .unwrap()
        .insert("turn.config".into(), json!({ "max_model_retries": 1 }));
    let attempts2 = Arc::new(AtomicUsize::new(0));
    let mut ctx2 = Context::with_model(Arc::new(RetryModel(Arc::clone(&attempts2))));
    ctx2.set_state_io(get, put);
    ctx2.on("always_retry", ["model.error"], |_, _| async {
        Ok(impromptu_host::OutputTurnExt::with_retry(
            Output::default(),
            true,
        ))
    });
    assert!(ctx2.plugin_state_get("turn.config").is_none());
    Turn::default().register(&mut ctx2);
    ctx2.source(|q, _| async move {
        q.push(Event::new("external", json!({ "source": "u", "text": "hello" })));
        q.push(Event::new("shutdown", Value::Null));
    });
    let err = ctx2.run().await.expect_err("max_model_retries=1 must cap at 2 attempts");
    assert!(err.contains("transient failure #1"), "unexpected err: {err}");
    assert_eq!(attempts2.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn turn_vs_turn_retry_capability_policy_decoupling_in_proc_and_oop() {
    use impromptu_host::plugin::GroupConfigEntry;
    use impromptu_host::ModelReply;
    use impromptu_turn::{
        StructuredModelError, TurnRetry, TURN_ERROR_GUARD_KEY, TURN_RETRY_NAME,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let make_model = |ctr: Arc<AtomicUsize>| {
        Arc::new(MockModel::dynamic(move |_| {
            let n = ctr.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                let prefix = StructuredModelError {
                    status: Some(503),
                    retry_after_ms: Some(5),
                    error_kind: Some("server_error".into()),
                    retryable: true,
                }
                .format_prefix();
                Err(format!("{prefix} service overloaded"))
            } else {
                Ok(ModelReply { text: "recovered-on-3".into(), ..Default::default() })
            }
        }))
    };

    // 1. Default-on: Turn + TurnRetry auto-retries structured 503 with retry_after_ms and
    //    recovers on attempt 3, then resets `state["turn.error_guard"]`.
    let calls_on = Arc::new(AtomicUsize::new(0));
    let mut ctx_on = Context::with_model(make_model(calls_on.clone()));
    Turn::default().register(&mut ctx_on);
    TurnRetry::default().register(&mut ctx_on);
    let reply = impromptu_turn::run_single_turn_prompt(&mut ctx_on, "hi")
        .await
        .expect("TurnRetry must recover across two 503s");
    assert_eq!(reply, "recovered-on-3");
    assert_eq!(calls_on.load(Ordering::SeqCst), 3);
    assert_eq!(
        ctx_on.plugin_state_get(TURN_ERROR_GUARD_KEY).unwrap()["consecutive_errors"],
        json!(0)
    );

    // 2. Policy disabled: Turn alone executes a single attempt (fails fast), emits unsuppressed
    //    `turn.error` on every back-to-back failure with zero backoff, and never writes
    //    `state["turn.error_guard"]`.
    let calls_off = Arc::new(AtomicUsize::new(0));
    let err_events = Arc::new(Mutex::new(0usize));
    let ee = err_events.clone();
    let mut ctx_off = Context::with_model(make_model(calls_off.clone()));
    Turn::default().register(&mut ctx_off);
    ctx_off.on("count_errors", [TURN_ERROR_EVENT], move |_, _| {
        let ee = ee.clone();
        async move {
            *ee.lock().unwrap() += 1;
            Ok(Output::default())
        }
    });
    ctx_off.source(|q, _| async move {
        q.push(Event::new("external", json!({ "source": "u", "text": "t1" })));
        q.push(Event::new("external", json!({ "source": "u", "text": "t2" })));
        q.push(Event::new("shutdown", Value::Null));
    });
    let _ = ctx_off.run().await.expect_err("Turn alone must fail fast on attempt 1");
    assert_eq!(calls_off.load(Ordering::SeqCst), 2, "1 attempt per turn, 0 retries");
    assert_eq!(*err_events.lock().unwrap(), 2, "0 cooldown suppression when TurnRetry is off");
    assert!(
        ctx_off.plugin_state_get(TURN_ERROR_GUARD_KEY).is_none(),
        "Turn alone must never touch turn.error_guard"
    );

    // 3. Config-driven disable (`[plugins.turn_retry] enabled = false`) + OOP `TurnRuntime` toggle.
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(&cfg, "[plugins.turn_retry]\nenabled = false\n").unwrap();
    assert!(TurnRetry::from_config_path(Some(&cfg)).unwrap().is_none());

    let rt = TurnRuntime::default();
    let mut groups = std::collections::BTreeMap::new();
    groups.insert(
        "turn".into(),
        GroupConfigEntry { enabled: true, config: json!({}) },
    );
    groups.insert(
        TURN_RETRY_NAME.into(),
        GroupConfigEntry { enabled: false, config: json!({}) },
    );
    assert_eq!(rt.apply_group_configs(&groups).unwrap(), vec!["turn"]);
    let r1 = rt
        .handle_event_with_meta(
            "turn.done",
            &json!({"turn": 1, "step": 1, "status": "error", "error": "same"}),
            None,
        )
        .unwrap();
    let r2 = rt
        .handle_event_with_meta(
            "turn.done",
            &json!({"turn": 2, "step": 1, "status": "error", "error": "same"}),
            None,
        )
        .unwrap();
    assert_eq!(r1.emit.len(), 1);
    assert_eq!(r2.emit.len(), 1, "OOP turn_retry=false disables duplicate suppression");
    assert!(
        !r2.patch.unwrap().plugin_state_patch.contains_key(TURN_ERROR_GUARD_KEY),
        "OOP turn_retry=false must not write turn.error_guard"
    );
}
