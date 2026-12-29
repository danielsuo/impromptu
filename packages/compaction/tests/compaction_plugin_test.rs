//! NDJSON protocol and `ExecPlugins` E2E tests for non-native `compaction` (`plugin.toml` +
//! `impromptu-compaction`).

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
#[path = "../../../packages/turn/tests/common/mod.rs"]
mod common;
mod turn_bridge;

use common::MockModel;
use impromptu_compaction::{
    run_plugin_io, CompactionConfig, CompactionRuntime, COMPACTION_CONFIG_KEY, COMPACTION_STATE_KEY,
    DEFAULT_COMPACT_TOKENS,
};
use impromptu_core::plugin::{
    CallbackMode,
    CmdField,
    EventParams,
    HelloParams,
    HelloReply,
    PluginManifest,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_turn::plugin::EventHandleResult;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{Message, ModelReply, TurnState as State, ToolCall, ToolResult};
use impromptu_turn::plugin::ExecPlugins;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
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

fn walk_find(root: &Path, file: &str, parent_dir: Option<&str>) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|s| s.to_str()) == Some(file)
                && parent_dir.is_none_or(|d| {
                    p.parent().and_then(|x| x.file_name()).and_then(|s| s.to_str()) == Some(d)
                })
            {
                return Some(absolutize(p));
            }
        }
    }
    None
}

fn find_compaction_bin() -> PathBuf {
    if let Some(pb) =
        option_env!("CARGO_BIN_EXE_impromptu-compaction").map(PathBuf::from).filter(|p| p.exists())
    {
        return absolutize(pb);
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-compaction");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    std::env::var("TEST_SRCDIR")
        .ok()
        .and_then(|td| walk_find(Path::new(&td), "impromptu-compaction", None))
        .expect("could not locate impromptu-compaction binary")
}

fn find_compaction_plugin_toml() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    if manifest_dir.exists() {
        return absolutize(manifest_dir);
    }
    std::env::var("TEST_SRCDIR")
        .ok()
        .and_then(|td| walk_find(Path::new(&td), "plugin.toml", Some("compaction")))
        .expect("could not locate packages/compaction/plugin.toml")
}

fn m_msg(c: impl Into<String>) -> Message {
    Message { role: "model".into(), content: c.into(), ..Default::default() }
}

fn tp(i: usize, len: usize) -> [Message; 2] {
    let mut m = m_msg("");
    m.calls = vec![ToolCall {
        id: format!("c{i}"),
        name: "run_shell_command".into(),
        args: json!({"command": format!("cmd {i}")}),
        signature: None,
    }];
    [
        m,
        Message {
            results: vec![ToolResult {
                id: format!("c{i}"),
                name: "run_shell_command".into(),
                output: Ok("x".repeat(len)),
                parts: Vec::new(),
            }],
            ..Message::user("")
        },
    ]
}

fn long_chat(n: usize, ch_len: usize) -> Vec<Message> {
    let mut out = vec![
        Message { role: "system".into(), content: "sys".into(), ..Default::default() },
        Message::user("directive: keep it tight"),
    ];
    for i in 0..n {
        out.extend([
            m_msg(format!("r{i} {}", "a".repeat(ch_len))),
            Message::user(format!("u{i} {}", "b".repeat(ch_len))),
        ]);
    }
    out
}

fn tc_reply(id: &str, out: &str, ti: u64) -> Result<ModelReply, String> {
    let meta =
        if ti > 0 { [("tokens_in".into(), json!(ti))].into_iter().collect() } else { Default::default() };
    Ok(ModelReply {
        calls: vec![ToolCall {
            id: id.into(),
            name: "noop".into(),
            args: json!({"out": out}),
            signature: None,
        }],
        meta,
        ..Default::default()
    })
}

fn ti_reply(ti: u64) -> Result<ModelReply, String> {
    let meta =
        if ti > 0 { [("tokens_in".into(), json!(ti))].into_iter().collect() } else { Default::default() };
    Ok(ModelReply { text: "ok".into(), meta, ..Default::default() })
}

async fn prepare_compaction_oop(tmp: &Path, pdir: &Path, cfg_name: &str, extra: &str) -> ExecPlugins {
    let cfg = tmp.join(cfg_name);
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [{}]\n\n[plugins.compaction]\nallow = [\"events.blocking\"]\n{extra}",
            serde_json::to_string(&pdir.to_string_lossy()).unwrap(),
        ),
    )
    .unwrap();
    let mut env = BTreeMap::new();
    env.insert("IMP_CONFIG_PATH".into(), cfg.to_string_lossy().into_owned());
    let mut oop = ExecPlugins::load_from_config(Some(&cfg)).unwrap().with_extra_env(env);
    oop.prepare().await.unwrap();
    oop
}

#[tokio::test] // allow_core_test
async fn compaction_ndjson_handshake_step_start_and_model_error_retry_patch() {
    let (agent_write, plugin_read) = tokio::io::duplex(16384);
    let (plugin_write, agent_read) = tokio::io::duplex(16384);
    let rt = CompactionRuntime::from_config(CompactionConfig {
        model: Some("test-m".into()),
        threshold_tokens: Some(DEFAULT_COMPACT_TOKENS),
        ..Default::default()
    });
    let srv = tokio::spawn(async move { run_plugin_io(plugin_read, plugin_write, rt).await });
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, RpcRegistry::new());

    let reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: vec!["events.blocking".into()],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reg.name.as_deref(), Some("compaction"));
    assert_eq!(reg.rpc_version, CORE_PLUGIN_RPC_VERSION);

    // step.start below threshold seeds last_thresh in plugin_state["compaction"] via StatePatch.
    let mut state = State { messages: Arc::new(long_chat(6, 200)), ..Default::default() };
    let start_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "step.start".into(),
                turn: 1,
                payload: json!({"turn": 1, "step": 1}),
                state: Some(serde_json::to_value(&state).unwrap()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let patch = start_res.patch.expect("expected patch on step.start");
    assert!(!start_res.retry);
    assert!(patch.replace_messages.is_none());
    assert!(patch.plugin_state_patch.contains_key(COMPACTION_STATE_KEY));
    state.apply_patch(patch);

    // Non-CTX_ERRS model.error returns retry=false and no patch.
    let non_ctx_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.error".into(),
                turn: 1,
                payload: json!({"error": "rate limit exceeded", "attempt": 0}),
                state: Some(serde_json::to_value(&state).unwrap()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(non_ctx_res.patch.is_none() && !non_ctx_res.retry);

    // CTX_ERRS model.error returns StatePatch { replace_messages, plugin_state_patch } + retry=true.
    state.plugin_state.insert(
        COMPACTION_STATE_KEY.into(),
        json!({"anchor": [500, 1, 1], "cooldown": 999, "awaiting_reply": true, "last_thresh": 256000}),
    );
    let ctx_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.error".into(),
                turn: 1,
                payload: json!({"error": "HTTP 400: prompt is too long", "attempt": 0}),
                state: Some(serde_json::to_value(&state).unwrap()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(ctx_res.retry);
    let patch = ctx_res.patch.expect("expected patch on CTX_ERRS model.error");
    let replaced = patch.replace_messages.expect("replace_messages must be set");
    assert!(replaced.len() < state.messages.len());
    assert!(replaced.iter().any(|m| m.content.contains("<checkpoint_summary>")));
    let hook = patch.plugin_state_patch.get(COMPACTION_STATE_KEY).unwrap();
    assert_eq!(hook["cooldown"], 0);
    assert_eq!(hook["awaiting_reply"], false);
    assert!(hook["anchor"].is_null());

    peer.notify(METHOD_PLUGIN_SHUTDOWN, serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap())
        .await
        .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn compaction_config_precedence_and_malformed_plugin_state_fail_closed() {
    // Precedence: defaults < [compaction] TOML < model_hint (CLI) < compaction.config.
    let toml_cfg = CompactionConfig {
        model: Some("toml-m".into()),
        threshold_tokens: Some(256_000),
        write_segments: true,
        ..Default::default()
    };
    let mut st = State { messages: Arc::new((0..8).flat_map(|i| tp(i, 2500)).collect()), ..Default::default() };
    st.plugin_state.insert(
        "model_hint".into(),
        json!({"model": "cli-m", "context_tokens": 600}),
    );

    let as_comp = |s: &State| -> impromptu_compaction::TurnState {
        serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap()
    };
    let eff = toml_cfg.effective_for_state(&as_comp(&st)).unwrap();
    assert_eq!(eff.model.as_deref(), Some("cli-m"));
    assert_eq!(eff.threshold_tokens, Some(600));
    assert!(eff.write_segments);

    // Null fields in model_hint do not erase [compaction] TOML settings.
    let mut st_null = State::default();
    st_null.plugin_state.insert("model_hint".into(), json!({"model": null, "context_tokens": null}));
    let eff_null = toml_cfg.effective_for_state(&as_comp(&st_null)).unwrap();
    assert_eq!(eff_null.model.as_deref(), Some("toml-m"));
    assert_eq!(eff_null.threshold_tokens, Some(256_000));

    // Proactive compaction triggers at 600 even though [compaction] TOML set threshold_tokens = 256000.
    let rt = CompactionRuntime::from_config(toml_cfg.clone());
    let res = rt
        .handle_event(
            "step.start",
            json!({"turn": 1, "step": 1}),
            Some(serde_json::to_value(&st).unwrap()),
        )
        .unwrap();
    let patch = res.patch.expect("proactive compaction patch");
    let replaced = patch.replace_messages.expect("model_hint=600 should compact proactively");
    assert!(replaced.iter().any(|m| m.content.contains("<checkpoint_summary>")));
    assert_eq!(patch.plugin_state_patch[COMPACTION_STATE_KEY]["last_thresh"], 600);

    // compaction.config overrides both TOML and model_hint.
    st.plugin_state.insert(
        COMPACTION_CONFIG_KEY.into(),
        json!({"model": "overlay-m", "threshold_tokens": 100_000}),
    );
    let eff_ov = toml_cfg.effective_for_state(&as_comp(&st)).unwrap();
    assert_eq!(eff_ov.model.as_deref(), Some("overlay-m"));
    assert_eq!(eff_ov.threshold_tokens, Some(100_000));

    // Malformed plugin_state["compaction.config"] fails closed instead of silently ignoring.
    let mut bad_st = State { messages: Arc::new(long_chat(4, 200)), ..Default::default() };
    bad_st
        .plugin_state
        .insert(COMPACTION_CONFIG_KEY.into(), json!({"threshold_tokens": "not-a-number"}));
    for (kind, payload) in [
        ("step.start", json!({"turn": 1, "step": 1})),
        ("model.error", json!({"error": "HTTP 400: prompt is too long", "attempt": 0})),
    ] {
        let err = rt
            .handle_event(kind, payload, Some(serde_json::to_value(&bad_st).unwrap()))
            .unwrap_err();
        assert!(
            err.message.contains("compaction.config"),
            "expected fail-closed error for {kind}, got {err:?}"
        );
    }
}

#[tokio::test] // allow_core_test
async fn compaction_plugin_toml_e2e_proactive_and_reactive_model_error_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = find_compaction_bin();
    let manifest_raw = std::fs::read_to_string(find_compaction_plugin_toml()).unwrap();
    let parsed: PluginManifest = toml::from_str(&manifest_raw).unwrap();
    assert_eq!(parsed.name.as_deref(), Some("compaction"));
    assert!(matches!(
        parsed.cmd,
        Some(CmdField::Args(ref v)) if v == &["impromptu-compaction"]
    ));
    assert_eq!(parsed.handshake, Some(true));
    assert_eq!(parsed.consumes, vec!["step.start", "step.done", "model.error"]);
    assert_eq!(parsed.callbacks.len(), 3);
    assert!(parsed.callbacks.iter().all(|c| {
        c.mode == CallbackMode::Blocking
            && c.effective_state_view() == impromptu_core::plugin::StateView::Meta
    }));

    let pdir = tmp.path().join("compaction-plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let patched = manifest_raw.replace(
        "cmd = [\"impromptu-compaction\"]",
        &format!("cmd = [{}]", serde_json::to_string(&bin.to_string_lossy()).unwrap()),
    );
    std::fs::write(pdir.join("plugin.toml"), patched).unwrap();

    // Case 1: Proactive compaction via ExecPlugins + [compaction] config + .segments.jsonl archive.
    let hist1 = tmp.path().join("proactive.jsonl");
    let oop1 = prepare_compaction_oop(
        tmp.path(),
        &pdir,
        "cfg1.toml",
        &format!(
            "\n[compaction]\nmodel = \"m-pro\"\nthreshold_tokens = 600\nlocal_history_path = {}\nwrite_segments = true\n",
            serde_json::to_string(&hist1.to_string_lossy()).unwrap(),
        ),
    )
    .await;

    let seen1 = Arc::new(Mutex::new(Vec::new()));
    let s1 = Arc::clone(&seen1);
    let mut ctx1 = Context::with_model(Arc::new(MockModel::dynamic(move |m| {
        s1.lock().unwrap().push(m.to_vec());
        ti_reply(250)
    })))
    .with(|c| {
        oop1.register(c);
        impromptu_turn::Turn::default().register(c);
        impromptu_turn::TurnRetry::default().register(c);
    });
    let mut m1 = vec![
        Message { role: "system".into(), content: "sys".into(), ..Default::default() },
        Message::user("keep directive"),
    ];
    for i in 0..8 {
        m1.extend(tp(i, 2500));
    }
    ctx1.update_turn_state(|s| s.messages = Arc::new(m1));
    ctx1.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "go"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx1.run().await.unwrap();
    assert!(tmp.path().join("proactive.segments.jsonl").exists());
    assert!(seen1.lock().unwrap()[0].iter().any(|m| m.content.contains("<checkpoint_summary>")));
    assert!(ctx1.turn_state().plugin_state.contains_key(COMPACTION_STATE_KEY));

    // Case 2: Reactive HTTP 400 retry via ExecPlugins + model_hint + compaction.config plugin_state.
    let hist2 = tmp.path().join("emerg.jsonl");
    let oop2 = prepare_compaction_oop(tmp.path(), &pdir, "cfg2.toml", "").await;

    let seen2 = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&seen2);
    let step_idx = Arc::new(Mutex::new(0usize));
    let mut ctx2 = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        s2.lock().unwrap().push(msgs.len());
        if msgs.len() > 8 {
            return Err("HTTP 400: prompt is too long".into());
        }
        let mut idx = step_idx.lock().unwrap();
        *idx += 1;
        match *idx {
            1 => tc_reply("e1", "step1-out", 300),
            _ => ti_reply(500),
        }
    })))
    .with(|c| {
        oop2.register(c);
        impromptu_turn::Turn::default().register(c);
        impromptu_turn::TurnRetry::default().register(c);
    });
    ctx2.tool(Func::tool(
        json!({"name": "noop", "description": "n", "parameters": {"type": "object"}}),
        |i| async move { Ok(Output::text(i.event.payload["out"].as_str().unwrap_or("ok"))) },
    ));
    ctx2.plugin_state_insert(
        "model_hint", json!({"model": "m-emerg", "context_tokens": DEFAULT_COMPACT_TOKENS}),
    );
    ctx2.plugin_state_insert(
        COMPACTION_CONFIG_KEY, json!({
            "local_history_path": hist2,
            "write_segments": true,
            "directive_tools": ["run_shell_command"],
        }),
    );
    let mut m2 = long_chat(8, 220);
    let last_u = m2.pop().unwrap();
    ctx2.update_turn_state(|s| s.messages = Arc::new(m2));
    ctx2.source(move |s, _| {
        let p = last_u.content.clone();
        async move {
            s.push(Event::new("external", json!({"source": "cli", "text": p})));
            s.push(Event::new("shutdown", Value::Null));
        }
    });
    let out2 = ctx2.run().await.unwrap();
    assert_eq!(out2.as_text(), Some("ok"));
    {
        let lens2 = seen2.lock().unwrap();
        assert_eq!(lens2.len(), 3);
        assert!(lens2[0] > 8 && lens2[1] <= 8 && lens2[2] == lens2[1] + 2);
    }
    let seg2 = std::fs::read_to_string(tmp.path().join("emerg.segments.jsonl")).unwrap();
    let row2: Value = serde_json::from_str(seg2.lines().next().unwrap()).unwrap();
    assert_eq!(row2["reason"], "400_compact");
    assert_eq!(row2["model"], "m-emerg");

    // Case 3: Malformed [compaction] config fails closed immediately during plugin/hello
    // handshake because host delivers merged top-level `[compaction]` directly in `config`.
    let cfg_bad = tmp.path().join("bad.toml");
    std::fs::write(
        &cfg_bad,
        format!(
            "[plugins]\npaths = [{}]\n\n[plugins.compaction]\nallow = [\"events.blocking\"]\n\n[compaction]\nthreshold_tokens = \"not-a-number\"\n",
            serde_json::to_string(&pdir.to_string_lossy()).unwrap(),
        ),
    )
    .unwrap();
    let mut bad_env = BTreeMap::new();
    bad_env.insert("IMP_CONFIG_PATH".into(), cfg_bad.to_string_lossy().into_owned());
    let mut oop_bad = ExecPlugins::load_from_config(Some(&cfg_bad)).unwrap().with_extra_env(bad_env);
    let res = oop_bad.prepare().await.unwrap_err();
    assert!(
        res.contains("invalid compaction plugin config") && res.contains("not-a-number"),
        "expected malformed [compaction] handshake error, got {res}"
    );

    // Case 3b: Reserved boolean `enabled = true` under `[compaction]` is stripped cleanly by both
    // host `plugin/hello` and `CompactionRuntime::from_config_path` (`deny_unknown_fields`).
    let oop_en = prepare_compaction_oop(
        tmp.path(),
        &pdir,
        "enabled_true.toml",
        "\n[compaction]\nenabled = true\nthreshold_tokens = 90000\n",
    )
    .await;
    let mut ctx_en = Context::with_model(Arc::new(MockModel::static_reply("ok"))).with(|c| {
        oop_en.register(c);
        impromptu_turn::Turn::default().register(c);
        impromptu_turn::TurnRetry::default().register(c);
    });
    ctx_en.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "hi"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx_en.run().await.expect("enabled = true under [compaction] must succeed cleanly");
}

#[tokio::test]
async fn compaction_plugin_builder_runs_inproc_with_identical_compaction() {
    let rt = CompactionRuntime::from_config(CompactionConfig {
        threshold_tokens: Some(600),
        ..Default::default()
    });
    let seen_lens = Arc::new(Mutex::new(Vec::new()));
    let seen_c = seen_lens.clone();
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        seen_c.lock().unwrap().push(msgs.len());
        ti_reply(250)
    })));
    impromptu_turn::Turn::default().register(&mut ctx);
    turn_bridge::install_compaction(&mut ctx, &rt);
    let mut m1 = vec![
        Message { role: "system".into(), content: "sys".into(), ..Default::default() },
        Message::user("keep directive"),
    ];
    for i in 0..8 {
        m1.extend(tp(i, 2500));
    }
    ctx.update_turn_state(|s| s.messages = Arc::new(m1));
    ctx.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "one"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("ok"));
    let lens = seen_lens.lock().unwrap();
    assert_eq!(lens.len(), 1);
    assert!(lens[0] < 18, "expected inproc proactive compaction to shrink 18+ msgs before step 1: {lens:?}");
}

#[tokio::test] // allow_core_test
async fn compaction_limit_works_with_events_emit_and_legacy_allow_without_emit() {
    use impromptu_compaction::{
        COMPACTION_LIMIT_REACHED_EVENT, COMPACTION_ROTATION_KEY, COMPACTION_STATE_KEY,
    };

    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let bin = find_compaction_bin();
    let raw = std::fs::read_to_string(find_compaction_plugin_toml()).unwrap();
    let patched = raw.replace(
        "cmd = [\"impromptu-compaction\"]",
        &format!("cmd = [{}]", serde_json::to_string(&bin.to_string_lossy()).unwrap()),
    );
    std::fs::write(pdir.join("plugin.toml"), patched).unwrap();

    // 1. With `events.emit` granted, StateView::Meta -> context/compact -> step.done latches
    //    compaction.rotation AND emits `compaction.limit_reached`.
    let cfg1 = tmp.path().join("emit_ok.toml");
    std::fs::write(
        &cfg1,
        format!(
            "[plugins]\npaths = [{}]\n\n[plugins.compaction]\nallow = [\"events.blocking\", \"events.emit\"]\n\n[compaction]\nthreshold_tokens = 600\ncompaction_limit = 1\n",
            serde_json::to_string(&pdir.to_string_lossy()).unwrap()
        ),
    )
    .unwrap();
    let mut env1 = BTreeMap::new();
    env1.insert("IMP_CONFIG_PATH".into(), cfg1.to_string_lossy().into_owned());
    let mut oop1 = ExecPlugins::load_from_config(Some(&cfg1)).unwrap().with_extra_env(env1);
    oop1.prepare().await.unwrap();
    let emitted = Arc::new(Mutex::new(Vec::<Value>::new()));
    let emitted_c = Arc::clone(&emitted);
    let mut ctx1 = Context::with_model(Arc::new(MockModel::dynamic(|_| ti_reply(250)))).with(|c| {
        oop1.register(c);
        impromptu_turn::Turn::default().register(c);
        impromptu_turn::TurnRetry::default().register(c);
    });
    ctx1.on("watch-limit-oop", [COMPACTION_LIMIT_REACHED_EVENT], move |inp, _| {
        let out = Arc::clone(&emitted_c);
        async move {
            out.lock().unwrap().push(inp.event.payload);
            Ok(Output::default())
        }
    });
    let mut m1 = vec![Message { role: "system".into(), content: "sys".into(), ..Default::default() }];
    for i in 0..8 {
        m1.extend(tp(i, 2500));
    }
    ctx1.update_turn_state(|s| s.messages = Arc::new(m1.clone()));
    ctx1.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "go"})));
        s.push(Event::new("shutdown", Value::Null).with_priority(-1));
    });
    ctx1.run().await.unwrap();

    assert_eq!(ctx1.turn_state().plugin_state[COMPACTION_STATE_KEY]["limit_reached"], true);
    assert_eq!(ctx1.turn_state().plugin_state[COMPACTION_ROTATION_KEY]["compaction_limit"], 1);
    assert_eq!(emitted.lock().unwrap().len(), 1);

    // 2. Legacy config granting only `events.blocking` (no `events.emit`) still latches
    //    `compaction.rotation` without failing supervisor capability checks.
    let oop2 = prepare_compaction_oop(
        tmp.path(),
        &pdir,
        "legacy.toml",
        "\n[compaction]\nthreshold_tokens = 600\ncompaction_limit = 1\n",
    )
    .await;
    let mut ctx2 = Context::with_model(Arc::new(MockModel::dynamic(|_| ti_reply(250)))).with(|c| {
        oop2.register(c);
        impromptu_turn::Turn::default().register(c);
        impromptu_turn::TurnRetry::default().register(c);
    });
    ctx2.update_turn_state(|s| s.messages = Arc::new(m1));
    ctx2.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "go"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx2.run().await.unwrap();
    assert_eq!(ctx2.turn_state().plugin_state[COMPACTION_STATE_KEY]["limit_reached"], true);
    assert_eq!(ctx2.turn_state().plugin_state[COMPACTION_ROTATION_KEY]["compaction_limit"], 1);
}

#[tokio::test] // allow_core_test
async fn oop_compaction_context_and_manual_focus_compact_rpcs() {
    use impromptu_compaction::COMPACTION_STATE_KEY;

    let tmp = tempfile::tempdir().unwrap();
    let pdir = tmp.path().join("plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let bin = find_compaction_bin();
    let raw = std::fs::read_to_string(find_compaction_plugin_toml()).unwrap();
    let patched = raw.replace(
        "cmd = [\"impromptu-compaction\"]",
        &format!("cmd = [{}]", serde_json::to_string(&bin.to_string_lossy()).unwrap()),
    );
    std::fs::write(pdir.join("plugin.toml"), patched).unwrap();

    let mut oop = prepare_compaction_oop(
        tmp.path(),
        &pdir,
        "rpc.toml",
        "\n[compaction]\nthreshold_tokens = 256000\ncompaction_limit = 2\n",
    )
    .await;
    let proxy = oop.plugin_proxy("compaction").expect("compaction proxy");

    let mut msgs = vec![Message { role: "system".into(), content: "sys prompt".into(), ..Default::default() }];
    for i in 0..5 {
        msgs.extend(tp(i, 1200));
    }
    let ctx_val = proxy
        .call_rpc(
            "compaction/context",
            json!({
                "messages": msgs,
                "system_prompt": "sys prompt",
                "tool_specs": [{"name": "read_file", "description": "Read file"}]
            }),
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let bd: impromptu_compaction::ContextBreakdown = serde_json::from_value(ctx_val).unwrap();
    assert_eq!(bd.messages_count, 11);
    assert_eq!(bd.tool_specs_count, 1);
    assert!(bd.total_est_tokens > 0);
    assert!(bd.summary_text.contains("Context:"));

    let cmp_val = proxy
        .call_rpc(
            impromptu_compaction::contract::METHOD_CONTEXT_COMPACT,
            json!({
                "messages": msgs,
                "kind": "manual",
                "payload": { "focus": "keep tp-0 tool trace" }
            }),
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let cmp: impromptu_compaction::contract::CompactResult = serde_json::from_value(cmp_val).unwrap();
    assert!(cmp.messages.len() < 11);
    assert!(cmp.messages.iter().any(|m| m.content.contains("### Compaction Focus")));
    let pstate = cmp.patch.expect("patch").plugin_state_patch;
    assert_eq!(pstate[COMPACTION_STATE_KEY]["compaction_count"], 1);

    let bad_err = proxy
        .call_rpc(
            "compaction/context",
            json!({ "state": { "turns": "not-a-number" } }),
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap_err();
    assert!(
        bad_err.to_string().contains("invalid state payload"),
        "expected InvalidParams on malformed state: {bad_err}"
    );
    oop.shutdown().await;
}

#[tokio::test]
async fn m1_3b_compaction_partitions_meta_anchor_segments_and_external_kv() {
    use impromptu_core::plugin::lifecycle::EventEnvelope;
    use impromptu_core::plugin::StateMeta;
    use impromptu_core::{StateFn, StatePutFn};

    // 1. OOP meta_anchor & flushed_before_compact isolation across personal vs team-a (#sec/#gen).
    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("history.jsonl");
    let cfg = CompactionConfig {
        threshold_tokens: Some(1000),
        local_history_path: Some(hist.clone()),
        write_segments: true,
        ..Default::default()
    };
    let (c_in, p_in) = tokio::io::duplex(64 * 1024);
    let (p_out, c_out) = tokio::io::duplex(64 * 1024);
    let rt = CompactionRuntime::from_config(cfg.clone());
    let task = tokio::spawn(async move { run_plugin_io(p_in, p_out, rt).await });
    let peer = RpcPeer::spawn(BufReader::new(c_out), c_in, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "cmp-test".into(),
                runtime_id: 1,
                granted: vec!["events.blocking".into(), "events.emit".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let scope = |alias: &str, profile: &str, acl: &str| {
        BTreeMap::from([(
            "turn_store".into(),
            json!({
                "origin_alias": alias,
                "origin_profile": profile,
                "acl_hash": acl,
                "allowed_read": [alias],
                "allowed_write": [alias],
            }),
        )])
    };
    let call_ev = |kind: &str, payload: Value, meta: StateMeta, trusted: BTreeMap<String, Value>| {
        let env = EventEnvelope::from_parts(
            &EventParams {
                kind: kind.into(),
                turn: 1,
                payload,
                state: Some(json!({"turns": meta.turns, "plugin_state": {}})),
                state_meta: Some(meta),
            },
            trusted,
        );
        let peer_ref = &peer;
        async move {
            peer_ref
                .call_typed::<EventEnvelope, EventHandleResult>(METHOD_EVENT_HANDLE, &env, None, None)
                .await
        }
    };
    let small_meta = |turns: u64| StateMeta {
        turns,
        step: 1,
        message_count: 4,
        est_tokens: 100,
        approx_bytes: 400,
        model: Some("m1".into()),
        shutting_down: false,
    };

    // Seed huge personal meta_anchor (5000 tokens > 1000 threshold).
    call_ev("step.done", json!({"tokens_in": 5000, "tokens_out": 50}), small_meta(1), scope("personal", "personal", ""))
        .await
        .unwrap();
    // team-a #sec with tiny est_tokens=100 must NOT inherit personal's 5000-token anchor.
    let sec_res = call_ev("step.start", json!({}), small_meta(2), scope("team-a", "shared", "sec"))
        .await
        .unwrap();
    assert!(!sec_res.compact, "team-a inherited personal meta_anchor");
    // Seed huge team-a #sec anchor; #gen must NOT inherit it, while #sec & personal still compact.
    call_ev("step.done", json!({"tokens_in": 6000, "tokens_out": 50}), small_meta(2), scope("team-a", "shared", "sec"))
        .await
        .unwrap();
    let gen_res = call_ev("step.start", json!({}), small_meta(3), scope("team-a", "shared", "gen"))
        .await
        .unwrap();
    assert!(!gen_res.compact, "team-a #gen inherited #sec meta_anchor");
    assert!(call_ev("step.start", json!({}), small_meta(3), scope("team-a", "shared", "sec")).await.unwrap().compact);
    assert!(call_ev("step.start", json!({}), small_meta(3), scope("personal", "personal", "")).await.unwrap().compact);

    // context/compact with trusted.turn_store routes segments to the partition and clears only its
    // own meta_anchor (leaving personal's meta_anchor armed and personal segments untouched).
    let cmp_val = peer
        .call(
            impromptu_compaction::contract::METHOD_CONTEXT_COMPACT,
            json!({
                "messages": long_chat(8, 250),
                "kind": "step.start",
                "payload": {},
                "state": {
                    "turns": 3,
                    "plugin_state": {
                        "compaction.config": { "local_history_path": hist.to_string_lossy() }
                    }
                },
                "trusted": scope("team-a", "shared", "sec")
            }),
            None,
            None,
        )
        .await
        .expect("scoped context/compact");
    let cmp: impromptu_compaction::contract::CompactResult = serde_json::from_value(cmp_val).unwrap();
    assert!(cmp.patch.as_ref().is_some_and(|p| p.replace_messages.is_some()));
    assert!(!tmp.path().join("history.segments.jsonl").exists(), "override leaked to personal");
    assert!(tmp.path().join("partitions/team-a/shared/sec/history.segments.jsonl").is_file());
    assert!(!call_ev("step.start", json!({}), small_meta(3), scope("team-a", "shared", "sec")).await.unwrap().compact);
    assert!(call_ev("step.start", json!({}), small_meta(3), scope("personal", "personal", "")).await.unwrap().compact);

    // Malformed acl_hash fails closed.
    assert!(call_ev("step.start", json!({}), small_meta(4), scope("team-a", "shared", "../bad")).await.is_err());

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap()).await;
    drop(peer);
    task.await.unwrap().unwrap();

    // 2. In-proc Turn + external KV (set_state_io) + segment archive isolation.
    let ext_kv = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    ext_kv.lock().unwrap().insert(
        COMPACTION_STATE_KEY.into(),
        json!({"compaction_count": 7, "last_model": "personal-model-canary"}),
    );
    let (kr, kw) = (Arc::clone(&ext_kv), Arc::clone(&ext_kv));
    let get: StateFn = Arc::new(move |k| {
        let v = kr.lock().unwrap().get(&k).cloned();
        Box::pin(async move { Ok(v) })
    });
    let put: StatePutFn = Arc::new(move |patch| {
        let mut g = kw.lock().unwrap();
        for (k, v) in patch {
            match v {
                Some(val) => drop(g.insert(k, val)),
                None => drop(g.remove(&k)),
            }
        }
        Box::pin(async { Ok(()) })
    });
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(|_| ti_reply(50))));
    ctx.set_state_io(get, put);
    impromptu_turn::Turn::default().register(&mut ctx);
    turn_bridge::install_compaction(
        &mut ctx,
        &CompactionRuntime::from_config(CompactionConfig {
            threshold_tokens: Some(200),
            local_history_path: Some(hist),
            write_segments: true,
            ..Default::default()
        }),
    );
    ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "profile": "personal" },
            "team-a": { "primary": false, "mode": "rw", "remote": true, "profile": "shared" }
        }),
    );
    let seen_ext = Arc::new(Mutex::new(Vec::<Option<Value>>::new()));
    let se = Arc::clone(&seen_ext);
    ctx.on("seed-team", ["turn.start"], move |inp, st| {
        let se = Arc::clone(&se);
        async move {
            let v = impromptu_core::state_get(&st, COMPACTION_STATE_KEY).await.ok().flatten();
            se.lock().unwrap().push(v);
            if inp.event.payload["user_input"] == "TEAM_CMP_1" {
                let mut msgs = long_chat(8, 250);
                msgs.push(Message::user("TEAM_SEG_CANARY"));
                return Ok(impromptu_turn::OutputTurnExt::with_patch(
                    Output::default(),
                    impromptu_turn::StatePatch { replace_messages: Some(msgs), ..Default::default() },
                ));
            }
            Ok(Output::default())
        }
    });
    ctx.source(|sink, _| async move {
        sink.push(
            Event::new("store.event", json!({"text": "TEAM_CMP_1", "turn": true}))
                .with_meta(json!({"wake_origin": {"store_alias": "team-a", "acl_hash": "inproc_sec"}})),
        );
        sink.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.unwrap();
    assert_eq!(*seen_ext.lock().unwrap(), vec![None], "team-a must not read personal external KV");
    assert_eq!(
        ext_kv.lock().unwrap().get(COMPACTION_STATE_KEY).unwrap()["compaction_count"],
        json!(7),
        "team-a must not overwrite personal external KV compaction state"
    );
    ctx.apply_state_patch(BTreeMap::from([("post_restore".into(), Some(json!("PRI_OK")))]))
        .await
        .unwrap();
    assert_eq!(
        ext_kv.lock().unwrap().get("post_restore"),
        Some(&json!("PRI_OK")),
        "restored personal state_io must write through to original external KV"
    );
    let pri_seg = tmp.path().join("history.segments.jsonl");
    assert!(!pri_seg.exists(), "team-a segment must not write to personal history.segments.jsonl");
    let part_seg = tmp.path().join("partitions/team-a/shared/inproc_sec/history.segments.jsonl");
    assert!(part_seg.is_file(), "expected partitioned segment file at {part_seg:?}");
}
