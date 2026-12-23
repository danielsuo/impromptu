use impromptu_turn::ContextToolExt;
use crate::common::*;
use impromptu_core::plugin::{
    find_builtin_plugin_bin,
    HelloParams,
    HelloReply,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{MethodSpec, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_tape::stdio_plugin::{run_plugin_io, TapeEnvConfig};
use impromptu_tape::trace_db::{traces_db_path_for_store, SkillUsageItem, TraceDb};
use impromptu_tape::{
    diagnose_events, diagnose_friction, diagnose_friction_with_db, format_friction_report,
    FrictionDiagnosisInput, FrictionDiagnosisReport, SignalKind, SuggestionKind, TipCategory,
    METHOD_TAPE_DIAGNOSE_FRICTION,
};
use std::process::Command;
use tokio::io::BufReader;

#[test] // allow_core_test
fn healthy_session_emits_zero_friction_and_zero_noisy_tips() {
    let db = TraceDb::open_in_memory().unwrap();
    db.append("w1", 1, 0, "turn.start", json!({"user_input": "summarize Cargo.toml"}))
        .unwrap();
    db.append("w1", 1, 1, "tool.call", json!({"name": "read_file", "args": {"path": "Cargo.toml"}}))
        .unwrap();
    db.append("w1", 1, 1, "tool.done", json!({"name": "read_file", "ok": true, "ms": 4, "output": "ok"}))
        .unwrap();
    db.append("w1", 1, 2, "step.done", json!({"ms": 120})).unwrap();
    db.append("w1", 1, 2, "turn.done", json!({"status": "completed", "steps": 2}))
        .unwrap();
    db.append("w1", 2, 0, "turn.start", json!({"user_input": "list workspace crates"}))
        .unwrap();
    db.append("w1", 2, 1, "turn.done", json!({"status": "completed", "steps": 1}))
        .unwrap();

    let rep = diagnose_friction_with_db(
        Some(&db),
        None,
        &FrictionDiagnosisInput { agent_id: Some("w1".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(rep.friction_score, 0, "{rep:?}");
    assert!(rep.signals.is_empty(), "{rep:?}");
    assert!(rep.suggestions.is_empty(), "{rep:?}");
    assert!(rep.tips.is_empty(), "{rep:?}");
    assert_eq!(rep.turns_analyzed, 2);
}

#[test] // allow_core_test
fn detects_repeated_user_corrections_and_redacts_secrets() {
    let db = TraceDb::open_in_memory().unwrap();
    let secret = ["sk", "-proj-", "FrictionSecretToken987654"].join("");
    db.append(
        "w1",
        1,
        0,
        "turn.start",
        json!({"user_input": "use cargo build with offline mode"}),
    )
    .unwrap();
    db.append(
        "w1",
        2,
        0,
        "turn.start",
        json!({"user_input": format!("No, do not edit core/! Keep token {secret} out")}),
    )
    .unwrap();
    db.append(
        "w1",
        3,
        0,
        "turn.start",
        json!({"user_input": "Wrong again, instead only touch plugins/tape/"}),
    )
    .unwrap();

    let rep = diagnose_friction_with_db(
        Some(&db),
        None,
        &FrictionDiagnosisInput { agent_id: Some("w1".into()), ..Default::default() },
    )
    .unwrap();
    assert!(rep.friction_score >= 20, "{rep:?}");
    assert!(
        rep.signals.iter().any(|s| s.kind == SignalKind::RepeatedUserCorrection),
        "{rep:?}"
    );
    assert!(
        rep.suggestions.iter().any(|s| s.kind == SuggestionKind::Decision),
        "{rep:?}"
    );
    assert!(
        rep.tips.iter().any(|t| t.category == TipCategory::RecordedDecision),
        "{rep:?}"
    );
    let dumped = serde_json::to_string(&rep).unwrap();
    assert!(!dumped.contains(&secret), "{dumped}");
    assert!(dumped.contains("[REDACTED]"), "{dumped}");
}

#[test] // allow_core_test
fn detects_tool_error_retry_loop_and_skill_gap_with_strict_bounds() {
    let db = TraceDb::open_in_memory().unwrap();
    db.append("w2", 1, 0, "turn.start", json!({"user_input": "run tests"}))
        .unwrap();
    for step in 1..=3u32 {
        db.append(
            "w2",
            1,
            step,
            "tool.call",
            json!({"name": "shell", "args": {"command": "cargo test"}}),
        )
        .unwrap();
        db.append(
            "w2",
            1,
            step,
            "tool.done",
            json!({"name": "shell", "ok": false, "ms": 30, "output": "network disabled in sandbox"}),
        )
        .unwrap();
    }
    db.append("w2", 1, 4, "turn.done", json!({"status": "completed", "steps": 8}))
        .unwrap();

    let rep = diagnose_friction_with_db(
        Some(&db),
        None,
        &FrictionDiagnosisInput {
            agent_id: Some("w2".into()),
            max_suggestions: 2,
            max_tips: 2,
            ..Default::default()
        },
    )
    .unwrap();

    let kinds: Vec<SignalKind> = rep.signals.iter().map(|s| s.kind).collect();
    assert!(kinds.contains(&SignalKind::ToolErrorLoop), "{kinds:?}");
    assert!(kinds.contains(&SignalKind::RetryLoop), "{kinds:?}");
    assert!(kinds.contains(&SignalKind::HighLatencyStepChurn), "{kinds:?}");
    assert!(kinds.contains(&SignalKind::UnusedSkillDiscoveryGap), "{kinds:?}");
    assert!(rep.suggestions.len() <= 2 && !rep.suggestions.is_empty(), "{rep:?}");
    assert!(rep.tips.len() <= 2 && !rep.tips.is_empty(), "{rep:?}");

    // When a matching skill WAS used, UnusedSkillDiscoveryGap should NOT fire.
    let rep_with_skill = diagnose_events(
        &db.tail("w2", 20).unwrap(),
        &[impromptu_tape::trace_db::SkillUsageSummary {
            skill_name: "verify".into(),
            uses: 1,
            ..Default::default()
        }],
        None,
        &FrictionDiagnosisInput::default(),
    )
    .unwrap();
    assert!(
        !rep_with_skill
            .signals
            .iter()
            .any(|s| s.kind == SignalKind::UnusedSkillDiscoveryGap),
        "{rep_with_skill:?}"
    );
}

#[tokio::test] // allow_core_test
async fn diagnoses_from_tape_jsonl_and_readonly_tracedb_without_mutating_missing_db() {
    let tmp = td();
    let missing_store = tmp.path().join("nonexistent/store.db");
    let err = diagnose_friction(&FrictionDiagnosisInput {
        store_path: Some(missing_store.display().to_string()),
        ..Default::default()
    })
    .unwrap_err();
    assert!(err.contains("traces.db not found"), "{err}");
    assert!(!traces_db_path_for_store(&missing_store).exists());

    // Record a real Tape JSONL with failing tool calls.
    let err_call1 = tok_r("", vec![tc("c1", "fail_tool", json!({"x": 1}))], 0, 0);
    let err_call2 = tok_r("", vec![tc("c2", "fail_tool", json!({"x": 1}))], 0, 0);
    let mut ctx = ctx_m(vec![err_call1, err_call2, ok_text("gave up")]).0;
    ctx.tool(simple_tool("fail_tool", json!({"x": {"type": "INTEGER"}}), |_| async {
        Err("boom".into())
    }));
    let tape_path = Tape::session(tmp.path(), "tape-err").run(&mut send_exts(ctx, &["go"], true)).await.unwrap();

    let rep = diagnose_friction(&FrictionDiagnosisInput {
        tape_path: Some(tape_path.display().to_string()),
        ..Default::default()
    })
    .unwrap();
    assert!(rep.tape_nodes_analyzed > 0, "{rep:?}");
    assert!(rep.signals.iter().any(|s| s.kind == SignalKind::ToolErrorLoop), "{rep:?}");
    assert!(rep.signals.iter().any(|s| s.kind == SignalKind::RetryLoop), "{rep:?}");
    assert!(format_friction_report(&rep).contains("Suggestions:"), "{rep:?}");
}

#[tokio::test] // allow_core_test
async fn oop_rpc_tape_diagnose_friction_and_cli_subcommand() {
    let tmp = td();
    let store_path = tmp.path().join("store.db");
    let tape_path = tmp.path().join("oop-friction.jsonl");
    let cfg = TapeEnvConfig {
        tape_path: Some(tape_path),
        store_path: Some(store_path.clone()),
        principal: Some("w-oop".into()),
        state_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };

    let (client_in, plugin_in) = tokio::io::duplex(64 * 1024);
    let (plugin_out, client_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(plugin_in, plugin_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, RpcRegistry::new());

    let reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-oop".into(),
                runtime_id: 1,
                granted: Vec::new(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reg.name.as_deref(), Some("tape"));

    let methods: Vec<MethodSpec> = peer.call_typed(RPC_METHODS_METHOD, &(), None, None).await.unwrap();
    assert!(
        methods.iter().any(|m| m.method == METHOD_TAPE_DIAGNOSE_FRICTION),
        "{methods:?}"
    );

    // Emit failing tool events + model error burst through the OOP event handler.
    for turn in 1..=2u64 {
        let _: serde_json::Value = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &impromptu_core::plugin::EventParams {
                    kind: "turn.start".into(),
                    turn,
                    payload: json!({"user_input": "No, do it differently"}),
                    state: None,
                    state_meta: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let _: serde_json::Value = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &impromptu_core::plugin::EventParams {
                    kind: "tool.done".into(),
                    turn,
                    payload: json!({"ok": false, "ms": 15, "result": {"id": "1", "name": "shell", "output": {"Err": "exit 1"}}}),
                    state: None,
                    state_meta: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let _: serde_json::Value = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &impromptu_core::plugin::EventParams {
                    kind: "turn.done".into(),
                    turn,
                    payload: json!({"status": "preempted", "steps": 2}),
                    state: None,
                    state_meta: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
    }

    let rep: FrictionDiagnosisReport = peer
        .call_typed(
            METHOD_TAPE_DIAGNOSE_FRICTION,
            &FrictionDiagnosisInput { agent_id: Some("w-oop".into()), ..Default::default() },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rep.signals.iter().any(|s| s.kind == SignalKind::ToolErrorLoop), "{rep:?}");
    assert!(rep.signals.iter().any(|s| s.kind == SignalKind::TurnPreemptionChurn), "{rep:?}");
    assert!(!rep.suggestions.is_empty(), "{rep:?}");

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();

    // Verify CLI subcommand `impromptu-tape diagnose-friction --store ... --json`.
    let bin = option_env!("CARGO_BIN_EXE_impromptu-tape")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| find_builtin_plugin_bin("IMP_TAPE_BIN", None, "impromptu-tape"))
        .expect("locate impromptu-tape binary");
    let db = TraceDb::open(traces_db_path_for_store(&store_path)).unwrap();
    db.record_skill_usage(
        "w-oop",
        1,
        &[SkillUsageItem { skill_name: "demo".into(), ..Default::default() }],
    )
    .unwrap();
    let out = Command::new(&bin)
        .args(["diagnose-friction", "--store"])
        .arg(&store_path)
        .args(["--agent", "w-oop", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let cli_rep: FrictionDiagnosisReport = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(cli_rep.skills_used_count, 1);
    assert!(cli_rep.signals.iter().any(|s| s.kind == SignalKind::ToolErrorLoop));

    let help = Command::new(&bin).args(["diagnose-friction", "--help"]).output().unwrap();
    assert!(help.status.success(), "help exit: {:?}", help.status);
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: impromptu-tape diagnose-friction"));
    assert!(help.stderr.is_empty());
}

#[tokio::test] // allow_core_test
async fn oop_rpc_explicit_tape_path_overrides_active_store_path() {
    let tmp = td();
    let store_path = tmp.path().join("store.db");
    let active_db = TraceDb::open(traces_db_path_for_store(&store_path)).unwrap();
    active_db.append("w-live", 1, 0, "turn.start", json!({"user_input": "healthy"})).unwrap();
    active_db.append("w-live", 1, 1, "turn.done", json!({"status": "completed", "steps": 1})).unwrap();

    // Record a separate failing Tape JSONL file.
    let c1 = tok_r("", vec![tc("c1", "fail_tool", json!({"x": 1}))], 0, 0);
    let c2 = tok_r("", vec![tc("c2", "fail_tool", json!({"x": 1}))], 0, 0);
    let mut fctx = ctx_m(vec![c1, c2, ok_text("done")]).0;
    fctx.tool(simple_tool("fail_tool", json!({"x": {"type": "INTEGER"}}), |_| async {
        Err("boom".into())
    }));
    let failing_tape = Tape::session(tmp.path(), "failing-tape")
        .run(&mut send_exts(fctx, &["go"], true))
        .await
        .unwrap();

    let cfg = TapeEnvConfig {
        store_path: Some(store_path),
        principal: Some("w-live".into()),
        state_dir: Some(tmp.path().to_path_buf()),
        ..Default::default()
    };
    let (client_in, plugin_in) = tokio::io::duplex(64 * 1024);
    let (plugin_out, client_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(plugin_in, plugin_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, RpcRegistry::new());

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "w-live".into(),
                runtime_id: 1,
                granted: Vec::new(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 1. Default query inspects active TraceDb (`tape_nodes_analyzed == 0`).
    let db_rep: FrictionDiagnosisReport = peer
        .call_typed(METHOD_TAPE_DIAGNOSE_FRICTION, &FrictionDiagnosisInput::default(), None, None)
        .await
        .unwrap();
    assert_eq!(db_rep.friction_score, 0, "{db_rep:?}");
    assert_eq!(db_rep.tape_nodes_analyzed, 0, "{db_rep:?}");

    // 2. Explicit `tape_path` with `store_path: None` analyzes the requested tape instead of active TraceDb.
    let tape_rep: FrictionDiagnosisReport = peer
        .call_typed(
            METHOD_TAPE_DIAGNOSE_FRICTION,
            &FrictionDiagnosisInput {
                tape_path: Some(failing_tape.display().to_string()),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(tape_rep.tape_nodes_analyzed > 0, "{tape_rep:?}");
    assert!(tape_rep.signals.iter().any(|s| s.kind == SignalKind::ToolErrorLoop), "{tape_rep:?}");

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();
}

#[test] // allow_core_test
fn unfiltered_diagnosis_tails_latest_window_and_isolates_distinct_agents() {
    let db = TraceDb::open_in_memory().unwrap();
    // Three distinct healthy agents each calling `read_file("Cargo.toml")` once must NOT form a RetryLoop.
    for agent in ["a1", "a2", "a3"] {
        db.append(agent, 1, 0, "turn.start", json!({"user_input": "check Cargo.toml"})).unwrap();
        db.append(agent, 1, 1, "tool.call", json!({"name": "read_file", "args": {"path": "Cargo.toml"}})).unwrap();
        db.append(agent, 1, 1, "tool.done", json!({"name": "read_file", "ok": true, "ms": 2, "output": "ok"})).unwrap();
        db.append(agent, 1, 2, "turn.done", json!({"status": "completed", "steps": 1})).unwrap();
    }
    let iso_rep = diagnose_friction_with_db(
        Some(&db),
        None,
        &FrictionDiagnosisInput::default(),
    )
    .unwrap();
    assert_eq!(iso_rep.friction_score, 0, "{iso_rep:?}");
    assert!(iso_rep.signals.is_empty(), "{iso_rep:?}");

    // Push > 510 healthy events, then add recent friction at the tail.
    for i in 0..520u64 {
        db.append("bg", i + 1, 1, "step.done", json!({"ms": 10})).unwrap();
    }
    db.append("a3", 2, 1, "tool.done", json!({"name": "shell", "ok": false, "ms": 5, "output": "err1"})).unwrap();
    db.append("a3", 2, 2, "tool.done", json!({"name": "shell", "ok": false, "ms": 5, "output": "err2"})).unwrap();

    let tail_rep = diagnose_friction_with_db(
        Some(&db),
        None,
        &FrictionDiagnosisInput { limit: 50, ..Default::default() },
    )
    .unwrap();
    assert!(tail_rep.signals.iter().any(|s| s.kind == SignalKind::ToolErrorLoop), "{tail_rep:?}");
}

#[tokio::test] // allow_core_test
async fn tape_session_jsonl_detects_user_corrections_and_model_errors_without_duplicates() {
    let tmp = td();
    let mut ctx1 = ctx_m(vec![ok_text("first answer")]).0;
    ctx1.on("obs_a", ["turn.start"], |_, _| async { Ok(Output::default()) });
    ctx1.on("obs_b", ["turn.start"], |_, _| async { Ok(Output::default()) });
    let tape_path = Tape::session(tmp.path(), "real-tape-sess")
        .run(&mut send_exts(ctx1, &["initial request"], true))
        .await
        .unwrap();

    for (prompt, err_msg) in [
        ("No, that is wrong", "model 503 unavailable"),
        ("Wrong again, instead fix it", "model 503 unavailable"),
    ] {
        let mut ctx_err = ctx_m(vec![Err(err_msg.into())]).0;
        ctx_err.on("obs_a", ["turn.start"], |_, _| async { Ok(Output::default()) });
        ctx_err.on("obs_b", ["turn.start"], |_, _| async { Ok(Output::default()) });
        let res = Tape::append(&tape_path).run(&mut send_exts(ctx_err, &[prompt], true)).await;
        assert!(res.is_err(), "expected model error turn to return Err");
    }

    let rep = diagnose_friction(&FrictionDiagnosisInput {
        tape_path: Some(tape_path.display().to_string()),
        ..Default::default()
    })
    .unwrap();

    let corr = rep
        .signals
        .iter()
        .find(|s| s.kind == SignalKind::RepeatedUserCorrection)
        .expect("RepeatedUserCorrection signal");
    assert_eq!(corr.occurrences, 2, "{rep:?}");
    assert!(rep.signals.iter().any(|s| s.kind == SignalKind::ModelErrorBurst), "{rep:?}");
}

#[tokio::test] // allow_core_test
async fn distill_dream_observations_respects_watermark_isolates_sessions_and_redacts_secrets() {
    use impromptu_tape::{
        distill_dream_observations, DreamDistillInput, DreamDistillReport,
        METHOD_TAPE_DISTILL_DREAM,
    };

    let db = TraceDb::open_in_memory().unwrap();
    // Session 1: 2 tool errors on `cargo` with a secret token in output -> must be redacted.
    db.append(
        "agent:s1",
        1,
        1,
        "tool.done",
        json!({"name": "shell", "ok": false, "ms": 12, "output": "Authorization: Bearer sk-super-secret-12345"}),
    )
    .unwrap();
    db.append(
        "agent:s1",
        2,
        1,
        "tool.done",
        json!({"name": "shell", "ok": false, "ms": 15, "output": "failed again"}),
    )
    .unwrap();
    let seq1 = db.tail("agent:s1", 1).unwrap()[0].seq;

    let d1 = distill_dream_observations(
        Some(&db),
        None,
        &DreamDistillInput {
            after_seq: 0,
            limit: 100,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(d1.next_seq, seq1);
    assert!(!d1.observations.is_empty());
    let serialized = serde_json::to_string(&d1.observations).unwrap();
    assert!(!serialized.contains("sk-super-secret-12345"), "secret leaked: {serialized}");
    assert!(d1.observations.iter().all(|o| o.session_id == "agent_s1"));

    // Idempotent rescan from `d1.next_seq` yields 0 observations.
    let d_empty = distill_dream_observations(
        Some(&db),
        None,
        &DreamDistillInput {
            after_seq: d1.next_seq,
            limit: 100,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(d_empty.observations.is_empty());
    assert_eq!(d_empty.next_seq, d1.next_seq);

    // Session 2: new error loop after watermark -> distilled independently under `agent:s2`.
    db.append("agent:s2", 1, 1, "tool.done", json!({"name": "shell", "ok": false, "ms": 8, "output": "err"})).unwrap();
    db.append("agent:s2", 2, 1, "tool.done", json!({"name": "shell", "ok": false, "ms": 9, "output": "err"})).unwrap();
    let d2 = distill_dream_observations(
        Some(&db),
        None,
        &DreamDistillInput {
            after_seq: d1.next_seq,
            limit: 100,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!d2.observations.is_empty());
    assert!(d2.observations.iter().all(|o| o.session_id == "agent_s2"));

    // Also verify `tape/distill_dream` plugin RPC over live in-memory duplex I/O + active traces.db.
    let dir = td();
    let store_path = dir.path().join("store.db");
    let tdb = TraceDb::open(traces_db_path_for_store(&store_path)).unwrap();
    tdb.append("agent:rpc1", 1, 1, "tool.done", json!({"name": "cargo", "ok": false, "ms": 4, "output": "fail"})).unwrap();
    tdb.append("agent:rpc1", 2, 1, "tool.done", json!({"name": "cargo", "ok": false, "ms": 5, "output": "fail"})).unwrap();
    let cfg = TapeEnvConfig {
        store_path: Some(store_path),
        principal: Some("agent:rpc1".into()),
        state_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let (client_in, plugin_in) = tokio::io::duplex(64 * 1024);
    let (plugin_out, client_out) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move { run_plugin_io(plugin_in, plugin_out, cfg).await });
    let peer = RpcPeer::spawn(BufReader::new(client_out), client_in, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "agent:rpc1".into(),
                runtime_id: 1,
                granted: Vec::new(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let rpc_res: DreamDistillReport = peer
        .call_typed(
            METHOD_TAPE_DISTILL_DREAM,
            &DreamDistillInput {
                after_seq: 0,
                limit: 50,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rpc_res.next_seq >= 2);
    assert!(!rpc_res.observations.is_empty());
    assert!(rpc_res.observations.iter().all(|o| o.session_id == "agent_rpc1"));

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    task.await.unwrap().unwrap();
}
