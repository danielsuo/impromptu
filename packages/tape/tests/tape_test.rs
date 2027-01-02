//! Behavioral and integration tests for tree-structured `Tape`, branch reconstruction, replay,
//! retention, and callback gates.

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
mod common;
#[cfg(feature = "sqlite")]
mod oop_tape_test;
#[cfg(feature = "sqlite")]
mod perf_bench_test;
mod replay_events_test;
mod retention_test;
mod spawn_replay_test;
#[cfg(feature = "sqlite")]
mod trace_db_test;
#[cfg(feature = "sqlite")]
mod trace_test;

use common::*;
use impromptu_tape::{resume_branch, trace, Tape, TapeHeader, TapeRun};

#[tokio::test] // allow_core_test
async fn tape_nodes_emit_tree_ids_and_legacy_tapes_remain_readable() {
    let ping = tok_r("", vec![tc("c1", "ping", json!({"msg": "hello"}))], 0, 0);
    let mut c = ctx_m(vec![ping, ok_text("t1"), ok_text("t2")]).0;
    c.set_system_prompt("sys");
    c.tool(echo_tool());
    let (tmp, tape, ctx) = rec_texts(c, "sess-tree", &["1", "2"]).await;
    let log = read_tape_log(&tape).unwrap();
    assert!(log.header.session_id.as_deref() == Some("sess-tree") && !log.nodes.is_empty());
    for (i, n) in log.nodes.iter().enumerate() {
        let wp = (i > 0).then(|| log.nodes[i - 1].id.as_deref()).flatten();
        assert!(n.id.as_deref().unwrap().starts_with("sess-tree:") && n.parent_id.as_deref() == wp);
    }
    let ns = &log.nodes;
    let td: Vec<_> =
        ns.iter().filter(|n| n.record.kind == "turn.done").flat_map(|n| n.id.as_deref()).collect();
    assert_eq!(td, ["sess-tree:turn-1", "sess-tree:turn-2"]);

    let d = tmp.path().join("trajectories/2026-01-01");
    let (legacy, empty) = (d.join("legacy.jsonl"), d.join("empty.jsonl"));
    let hdr =
        TapeHeader { session_id: None, parent_tape: None, parent_node_id: None, ..log.header };
    let raw: String = std::iter::once(format!("{}\n", json!({"header": hdr})))
        .chain(ns.iter().map(|n| format!("{}\n", serde_json::to_string(&n.record).unwrap())))
        .collect();
    write_aged(&legacy, raw, 0);
    let res = recon(&legacy, None);
    assert!(res.state.turns == 2 && res.state.messages == ctx.turn_state().messages);
    assert!(trace(&legacy).unwrap().contains("turn.done"));
    let mut rctx = Context::default();
    rctx.tool(echo_tool());
    check_replay(&mut rctx, &legacy, None).await;
    assert_eq!(rctx.turn_state().messages, ctx.turn_state().messages);
    write_aged(&empty, format!("{}\n", json!({"header": TapeHeader::default()})), 0);
    let eb = recon(&empty, None);
    assert!(eb.state.turns == 0 && eb.state.messages.is_empty() && eb.node_id.is_none());
}

#[tokio::test] // allow_core_test
async fn in_tape_branching_and_reconstruct_branch_match_live_state_including_callbacks() {
    let setup = |b: Arc<MockModel>, texts: &[&str]| {
        let mut base = Context::with_model(b);
        impromptu_turn::Turn::default().register(&mut base);
        base.set_system_prompt("sys");
        base.tool(echo_tool());
        let mut c = send_exts(base, texts, true);
        c.on("tracker", ["tool.call", "turn.done"], |inp, _| async move {
            let k = if inp.event.kind == "tool.call" { "count" } else { "last_turn" };
            Ok(Output::default().with_plugin_state("tracker", &json!({k: inp.turn()})))
        });
        c
    };
    let tmp = td();
    let ping = tok_r("", vec![tc("tc1", "ping", json!({"msg": "raw"}))], 0, 0);
    let mut ctx = setup(
        Arc::new(MockModel::scripted(vec![ping, ok_text("r1"), ok_text("r2a")])),
        &["t1", "2a"],
    );
    let tape = Tape::session(tmp.path(), "branch-sess").run(&mut ctx).await.unwrap();
    let live_a = ctx.turn_state();
    let b1 = recon(&tape, Some("branch-sess:turn-1"));
    assert!(b1.state.turns == 1 && b1.state.plugin_state["tracker"] == json!({"last_turn": 1}));
    let mut ctx_b = setup(Arc::new(MockModel::scripted(vec![ok_text("r2b")])), &["2b"]);
    b1.apply(&mut ctx_b);
    TapeRun::append(&tape).parent_node(b1.node_id.clone()).run(&mut ctx_b).await.unwrap();
    let live_b = ctx_b.turn_state();
    let (ra, rb) =
        (recon(&tape, Some("branch-sess:turn-2")), recon(&tape, Some("branch-sess:turn-2.b2")));
    assert!(ra.state.turns == live_a.turns && ra.state.messages == live_a.messages);
    assert_eq!(ra.state.plugin_state, live_a.plugin_state);
    assert!(ra.state.messages.iter().any(|m| m.role == "model" && !m.calls.is_empty()));
    assert!(rb.state.turns == live_b.turns && rb.state.messages == live_b.messages);
    assert!(rb.state.messages.iter().any(|m| m.content == "r2b"));
    assert!(!rb.state.messages.iter().any(|m| m.content == "r2a"));
    let mut rctx = Context::default();
    rctx.tool(echo_tool());
    rctx.on("tracker", ["tool.call", "turn.done"], |_inp, _| async { Ok(Output::default()) });
    check_replay(&mut rctx, &tape, None).await;
    assert_eq!(rctx.turn_state().messages, live_b.messages);
}

#[tokio::test] // allow_core_test
async fn cross_tape_fork_via_parent_tape_and_resume_branch_resolution() {
    let m1 = ctx_m(vec![ok_text("parent-t1"), ok_text("parent-t2")]).0;
    let (tmp, tape_a, _) = rec_texts(m1, "parent-sess", &["ask 1", "ask 2"]).await;
    let by_turn = resume_branch(tmp.path(), "parent-sess:turn-1").unwrap();
    let has_t = |s: &str| by_turn.state.messages.iter().any(|m| m.content == s);
    assert!(by_turn.tape_path == tape_a && by_turn.state.turns == 1);
    assert!(has_t("parent-t1") && !has_t("parent-t2"));
    let spec = format!("{}@parent-sess:turn-1", tape_a.display());
    assert_eq!(resume_branch(tmp.path(), "parent-sess").unwrap().state.turns, 2);
    assert_eq!(resume_branch(tmp.path(), &spec).unwrap().state.turns, 1);
    let mut ctx_b = send_exts(ctx_m(vec![ok_text("child-t2")]).0, &["fork ask"], true);
    by_turn.apply(&mut ctx_b);
    let tb = TapeRun::session(tmp.path(), "child-sess")
        .parent(Some(by_turn.tape_path), by_turn.node_id)
        .run(&mut ctx_b)
        .await
        .unwrap();
    let hdr = read_tape_log(&tb).unwrap().header;
    assert_eq!(hdr.parent_tape.as_deref(), Some(tape_a.as_path()));
    assert_eq!(hdr.parent_node_id.as_deref(), Some("parent-sess:turn-1"));
    let full = recon(&tb, None);
    let cs: Vec<&str> = full.state.messages.iter().map(|m| m.content.as_str()).collect();
    assert!(full.state.turns == 2 && full.state.messages == ctx_b.turn_state().messages);
    assert!(["ask 1", "parent-t1", "fork ask", "child-t2"].iter().all(|s| cs.contains(s)));
    assert!(!cs.contains(&"parent-t2"));
    replay_ok(&tb).await;
}

#[tokio::test] // allow_core_test
async fn tape_run_builder_covers_prompt_append_and_rerun_modes() {
    #[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    struct CState {
        n: u64,
    }
    const KEY: &str = "counter";
    let tmp = td();
    let path = tmp.path().join("builder-prompt.jsonl");
    let backend =
        Arc::new(MockModel::scripted(vec![ok_text("first-reply"), ok_text("second-reply")]));
    let add_c = |mut c: Context| -> Context {
        if c.plugin_state_get(KEY).is_none() { c.plugin_state_insert(KEY, json!(CState { n: 0 })); }
        c.on(KEY, ["turn.start"], |inp, _app| async move {
            let st: CState = inp.turn_state()
                .plugin_state
                .get(&inp.name)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            Ok(Output::default().with_plugin_state(&inp.name, &CState { n: st.n + 1 }))
        });
        c
    };
    let mut c1 = add_c(Context::with_model(backend.clone()));
    impromptu_turn::Turn::default().register(&mut c1);
    assert!(TapeRun::new(&path).prompt(&mut c1, " ".into()).await.unwrap_err().contains("empty"));
    assert_eq!(TapeRun::new(&path).prompt(&mut c1, "hello".into()).await.unwrap().0, "first-reply");
    assert_eq!(serde_json::from_value::<CState>(c1.turn_state().plugin_state[KEY].clone()).unwrap().n, 1);
    check_replay(&mut add_c(Context::default()), &path, Some("counter")).await;
    let res = recon(&path, None);
    let mut c2 = Context::with_model(backend);
    impromptu_turn::Turn::default().register(&mut c2);
    res.apply(&mut c2);
    let r = TapeRun::append(&path).parent_node(res.node_id).prompt(&mut c2, "hi".into()).await;
    assert!(r.unwrap().0 == "second-reply" && recon(&path, None).state.turns == 2);
}

#[tokio::test] // allow_core_test
async fn tape_prompt_handles_replace_messages_shrinking_below_prior_len() {
    let tmp = td();
    let path = tmp.path().join("prompt-shrink.jsonl");
    let mut ctx = ctx_m(vec![ok_text("fresh reply")]).0;
    ctx.update_turn_state(|s| s.messages = std::sync::Arc::new(vec![
        Message::user("old-1"),
        Message { role: "model".into(), content: "old-2".into(), ..Default::default() },
        Message::user("old-3"),
    ]));
    ctx.on("compactor", ["turn.start"], |inp, _st| async move {
        let mut s = inp.turn_state();
        std::sync::Arc::make_mut(&mut s.messages).clear();
        Ok(Output::default().with_next(s))
    });
    let (reply, _) = TapeRun::new(&path).prompt(&mut ctx, "fresh prompt".into()).await.unwrap();
    assert_eq!(reply, "fresh reply");
    assert_eq!(ctx.turn_state().messages.len(), 2);
    assert_eq!(recon(&path, None).state.messages, ctx.turn_state().messages);
    let err = replay(&mut Context::default(), &path, None).await.unwrap_err();
    assert!(err.contains("requires a TurnDriver"), "unexpected error: {err}");
}

#[tokio::test] // allow_core_test
async fn reconstruct_branch_preserves_multi_step_tool_calls() {
    let call = || tok_r("", vec![tc("c", "ping", json!({"msg": "same"}))], 0, 0);
    let mut c = ctx_m(vec![call(), call(), call(), ok_text("done")]).0;
    c.tool(echo_tool());
    let (_tmp, tape, ctx) = rec_texts(c, "repeat-3", &["go"]).await;
    assert_eq!(ctx.turn_state().messages.iter().filter(|m| !m.results.is_empty()).count(), 3);
    assert_eq!(recon(&tape, None).state.messages, ctx.turn_state().messages);
    assert_eq!(replay_ok(&tape).await.turn_state().messages, ctx.turn_state().messages);
}

#[tokio::test] // allow_core_test
async fn trace_displays_per_turn_skill_usage_from_tape_plugin_state() {
    let tmp = td();
    let path = tmp.path().join("skills-trace.jsonl");
    let mut ctx = ctx_m(vec![ok_text("ok")]).0;
    ctx.on("skills", ["turn.start"], |inp, _| async move {
        Ok(Output::default().with_plugin_state(&inp.name, &json!({
                "turn_usage": [{
                    "name": "verify",
                    "origin": "fallback",
                    "source": "/skills/verify/SKILL.md",
                    "mode": "injected",
                    "trigger": "auto_name"
                }]
            })))
    });
    TapeRun::new(&path).prompt(&mut ctx, "run verify".into()).await.unwrap();
    let out = trace(&path).unwrap();
    assert!(out.contains("skills=[verify(fallback/auto_name)]"), "trace out:\n{out}");
    assert!(
        out.contains("Skills used:\n  verify: uses=1 origin=fallback trigger=auto_name"),
        "trace out:\n{out}"
    );
}

#[tokio::test] // allow_core_test
async fn tape_scrubs_secrets_in_header_jsonl_and_spilled_blobs() {
    let tmp = td();
    let path = tmp.path().join("redact-tape.jsonl");
    let oai = ["sk", "-proj-", "TapeSecret1234567890"].join("");
    let goog = ["AI", "za", "SyTapeSecret9876543210"].join("");
    let big_reply = format!("{} Authorization: Bearer {} {goog}", "ok ".repeat(800), oai);
    let mut ctx = ctx_m(vec![ok_text(&big_reply)]).0;
    ctx.update_turn_state(|s| s.system_prompt = format!("sys api_key={oai}"));
    let prompt = "check https://user:pw99@host.test/api?key=qtok123".to_string();
    TapeRun::new(&path).prompt(&mut ctx, prompt).await.unwrap();

    let raw_jsonl = std::fs::read_to_string(&path).unwrap();
    for secret in [&oai, &goog, "user:pw99", "qtok123"] {
        assert!(!raw_jsonl.contains(secret), "jsonl leaked `{secret}`");
    }
    let blobs_dir = tmp.path().join("blobs");
    let mut blob_count = 0;
    for entry in std::fs::read_dir(&blobs_dir).unwrap().flatten() {
        blob_count += 1;
        let blob_raw = std::fs::read_to_string(entry.path()).unwrap();
        for secret in [&oai, &goog, "user:pw99", "qtok123"] {
            assert!(!blob_raw.contains(secret), "blob leaked `{secret}`");
        }
        assert!(blob_raw.contains("[REDACTED]"));
    }
    assert!(blob_count >= 1, "expected spilled blob for >2 KiB reply");
    assert!(raw_jsonl.contains("[REDACTED]"));
}

#[tokio::test] // allow_core_test
async fn tape_emits_top_level_model_on_header_and_records() {
    let tmp = td();
    let path = tmp.path().join("model-tape.jsonl");
    let mut ctx = ctx_m(vec![tok_r("hi", vec![], 12, 4)]).0;
    ctx.plugin_state_insert("model_hint", json!({"model": "gemini-2.5-pro"}));
    TapeRun::new(&path).prompt(&mut ctx, "hello".into()).await.unwrap();
    let log = read_tape_log(&path).unwrap();
    assert_eq!(log.header.model.as_deref(), Some("gemini-2.5-pro"));
    assert!(log.nodes.iter().any(|n| n.record.model.as_deref() == Some("gemini-2.5-pro")));
}

#[tokio::test] // allow_core_test
async fn export_tape_to_script_json_captures_recorded_model_turns() {
    let ping = tok_r("calling ping", vec![tc("c1", "ping", json!({"msg": "hi"}))], 15, 7);
    let mut c = ctx_m(vec![ping, tok_r("done!", vec![], 22, 9)]).0;
    c.plugin_state_insert("model_hint", json!({"model": "demo/model-a"}));
    c.tool(echo_tool());
    let (_tmp, tape, _ctx) = rec_texts(c, "sess-script-export", &["run ping"]).await;

    let exported = impromptu_tape::export_tape_path_to_script_json(&tape, None).unwrap();
    assert_eq!(exported["on_exhausted"], "error");
    assert_eq!(exported["model_name"], "demo/model-a");
    let steps = exported["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["text"], "calling ping");
    assert_eq!(steps[0]["calls"][0]["id"], "c1");
    assert_eq!(steps[0]["calls"][0]["name"], "ping");
    assert_eq!(steps[0]["calls"][0]["args"], json!({"msg": "hi"}));
    assert_eq!(steps[0]["usage"]["tokens_in"], 15);
    assert_eq!(steps[0]["usage"]["tokens_out"], 7);
    assert_eq!(steps[1]["text"], "done!");
    assert_eq!(steps[1]["usage"]["tokens_in"], 22);
    assert_eq!(steps[1]["usage"]["tokens_out"], 9);
}

#[tokio::test] // allow_core_test
async fn rewind_tape_turns_handles_single_multi_root_fork_and_errors() {
    use impromptu_tape::rewind_tape_turns;
    use std::fs;

    let c = ctx_m(vec![
        Ok(ModelReply { text: "r1".into(), ..Default::default() }),
        Ok(ModelReply { text: "r2".into(), ..Default::default() }),
        Ok(ModelReply { text: "r3".into(), ..Default::default() }),
    ])
    .0;
    let (_tmp, tape, _ctx) = rec_texts(c, "sess-undo", &["p1", "p2", "p3"]).await;
    let before_bytes = fs::read_to_string(&tape).unwrap();
    let log = read_tape_log(&tape).unwrap();
    let turn_nodes: Vec<String> = log
        .nodes
        .iter()
        .filter(|n| n.record.kind == "turn.done")
        .filter_map(|n| n.id.clone())
        .collect();
    assert_eq!(turn_nodes.len(), 3);

    // 1. Rewind 1 turn (turn 3 -> turn 2)
    let w1 = rewind_tape_turns(&tape, None, Some(1), None).unwrap();
    assert_eq!(w1.rewound_turns, 1);
    assert_eq!(w1.turns, 2);
    assert_eq!(w1.target_node_id.as_deref(), Some(turn_nodes[1].as_str()));
    assert_eq!(w1.messages.len(), 4);
    assert_eq!(w1.messages[3].content, "r2");

    // 2. Rewind 2 turns (turn 3 -> turn 1) & explicit node_id
    let w2 = rewind_tape_turns(&tape, None, Some(2), None).unwrap();
    assert_eq!(w2.turns, 1);
    assert_eq!(w2.target_node_id.as_deref(), Some(turn_nodes[0].as_str()));
    assert_eq!(w2.messages.len(), 2);

    let wn = rewind_tape_turns(&tape, None, None, Some(&turn_nodes[0])).unwrap();
    assert_eq!(wn.turns, 1);
    assert_eq!(wn.rewound_turns, 2);
    assert_eq!(wn.target_node_id.as_deref(), Some(turn_nodes[0].as_str()));

    // 3. Rewind all 3 turns on root file -> pre-turn init_state (turns=0, empty messages)
    let w3 = rewind_tape_turns(&tape, None, Some(3), None).unwrap();
    assert_eq!(w3.turns, 0);
    assert_eq!(w3.target_node_id, None);
    assert!(w3.messages.is_empty());

    // 4. Error cases: steps=0, both steps & node_id, steps > recorded turns
    assert!(rewind_tape_turns(&tape, None, Some(0), None).is_err());
    assert!(rewind_tape_turns(&tape, None, Some(1), Some(&turn_nodes[0])).is_err());
    assert!(rewind_tape_turns(&tape, None, Some(4), None).is_err());
    assert!(rewind_tape_turns(&tape, None, None, Some("missing-node")).is_err());

    // 5. Append-only: .jsonl file on disk is completely unmodified
    assert_eq!(fs::read_to_string(&tape).unwrap(), before_bytes);

    // 6. Forked tape rewinding all child turns restores parent branch state cleanly
    let tmp_fork = td();
    let child_tape = tmp_fork.path().join("child.jsonl");
    let mut c_child = ctx_m(vec![Ok(ModelReply { text: "r-child".into(), ..Default::default() })]).0;
    TapeRun::new(&child_tape)
        .parent(Some(tape.clone()), Some(turn_nodes[1].clone()))
        .prompt(&mut c_child, "p-child".into())
        .await
        .unwrap();
    let w_child = rewind_tape_turns(&child_tape, None, Some(1), None).unwrap();
    assert_eq!(w_child.turns, 2);
    assert_eq!(w_child.target_node_id, None);
    assert_eq!(w_child.messages.len(), 4);
    assert_eq!(w_child.messages[3].content, "r2");
}

#[tokio::test] // allow_core_test
async fn fork_branch_summary_captures_abandoned_failures_redacts_secrets_and_stays_backcompat() {
    use impromptu_tape::{
        resume_branch_with_summary, summarize_abandoned_branch, BranchMode, TapeBranchSummary,
        TapeHeader, FORK_SUMMARY_PREFIX,
    };

    // 1. Backwards compatibility: legacy TapeHeader JSON without `branch_summary` deserializes cleanly.
    let legacy: TapeHeader = serde_json::from_str(
        r#"{"base_tools":[],"subscriptions":[],"trace_id":"t-legacy"}"#,
    )
    .unwrap();
    assert_eq!(legacy.branch_summary, None);

    // 2. Record a parent tape with turn 1 (success), then turn 2 (failing tool with a secret + error).
    let tmp = td();
    let dir = tmp.path();
    let mut c = ctx_m(vec![
        Ok(ModelReply { text: "turn1-ok".into(), ..Default::default() }),
        Ok(ModelReply {
            calls: vec![tc("fail1", "boom_tool", json!({}))],
            ..Default::default()
        }),
        Err("rate limit hit with key sk-abc1234567890SECRETKEY12345".into()),
    ])
    .0;
    c.tool(impromptu_core::Func::tool_typed::<Value, _, _>(
        "boom_tool",
        "always fails",
        |_inp, _| async { Err("failed using Bearer tok_secret987654321".into()) },
    ));
    let (tape, _ctx) = TapeRun::session(dir, "sess-parent").into_tape().unwrap();
    c.source(move |s, _| async move {
        s.push(Event::new("external", json!({"text": "step 1 ok"})));
        s.push(Event::new("external", json!({"text": "step 2 deploy key=sk-abc1234567890SECRETKEY12345"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    let _ = TapeRun::new(&tape).run(&mut c).await;

    let log = read_tape_log(&tape).unwrap();
    let turns: Vec<String> = log
        .nodes
        .iter()
        .filter(|n| n.record.kind == "turn.done")
        .filter_map(|n| n.id.clone())
        .collect();
    assert_eq!(turns.len(), 2);

    // 3. Clean fork at tip (turn 2): no trailing abandoned nodes.
    let clean = summarize_abandoned_branch(&log, Some(&turns[1])).unwrap();
    assert_eq!(clean.outcome, "clean_fork");
    assert_eq!(clean.turns_before_fork, 2);
    assert!(!clean.has_content());
    assert!(clean.to_context_message().is_none());

    // 4. Fork at turn 1: turn 2 is abandoned with failed tool + redacted secrets.
    let spec = turns[0].clone();
    let summary = summarize_abandoned_branch(&log, Some(&turns[0])).unwrap();
    assert_eq!(summary.outcome, "failed");
    assert_eq!(summary.turns_before_fork, 1);
    assert_eq!(summary.fork_node_id.as_deref(), Some(turns[0].as_str()));
    assert!(summary.abandoned_branch_id.is_some());
    assert!(summary.has_content());
    assert!(summary.failed_tools.iter().any(|t| t.contains("boom_tool")));
    let serialized = serde_json::to_string(&summary).unwrap();
    assert!(!serialized.contains("SECRETKEY12345"), "secret leaked: {serialized}");
    assert!(!serialized.contains("tok_secret987654321"), "secret leaked: {serialized}");

    // 5. Legacy BranchMode::resolve omits branch_summary; resolve_with_summary(..., true) injects it
    //    and persists redacted summary in child TapeHeader without duplicating abandoned raw history.
    let legacy_bm = BranchMode::resolve(dir, None, Some(&spec)).unwrap();
    match &legacy_bm {
        BranchMode::Fork(br) => assert_eq!(br.branch_summary, None),
        _ => panic!("expected Fork"),
    }
    let summary_bm = BranchMode::resolve_with_summary(dir, None, Some(&spec), true).unwrap();
    let mut child_ctx = ctx_m(vec![Ok(ModelReply { text: "child-ok".into(), ..Default::default() })]).0;
    summary_bm.apply(&mut child_ctx);
    // Applying twice must not duplicate the summary message.
    summary_bm.apply(&mut child_ctx);
    assert_eq!(
        child_ctx
            .turn_state()
            .messages
            .iter()
            .filter(|m| m.content.starts_with(FORK_SUMMARY_PREFIX))
            .count(),
        1
    );
    // Ancestor turn 1 kept, abandoned turn 2 raw prompt NOT duplicated as raw message.
    assert!(child_ctx.turn_state().messages.iter().any(|m| m.content == "step 1 ok"));
    assert!(!child_ctx
        .turn_state()
        .messages
        .iter()
        .any(|m| m.content.starts_with("step 2 deploy")));

    let child_spec = summary_bm.prepare_tape_target(dir, "sess-child").unwrap();
    assert!(child_spec.branch_summary.is_some());
    let child_path = child_spec.path.clone();
    let mut rec_child = ctx_m(vec![Ok(ModelReply { text: "child-reply".into(), ..Default::default() })]).0;
    summary_bm.tape_run(dir, "sess-child").prompt(&mut rec_child, "retry safely".into()).await.unwrap();
    let _ = child_path;
    let persisted = resume_branch_with_summary(dir, &spec, true).unwrap();
    assert_eq!(persisted.branch_summary.as_ref().map(|s| s.outcome.as_str()), Some("failed"));
    let child_recon = recon(&summary_bm.prepare_tape_target(dir, "sess-child-2").unwrap().path, None);
    let _ = TapeBranchSummary::default();
    assert!(child_recon.state.messages.is_empty());
}

#[tokio::test] // allow_core_test
async fn chained_fork_replaces_stale_summary_and_multibranch_ignores_siblings() {
    use impromptu_tape::{
        resume_branch_with_summary, summarize_abandoned_branch, BranchMode, TapeLog, TapeNode,
        TapeRecord, FORK_SUMMARY_PREFIX,
    };

    // 1. Multi-branch tree tape:
    //    n1 (turn 1) -> Branch A: n2 -> n3 (failed tool)
    //                -> Branch B: n4 -> n5 (clean tip)
    let mk_node = |id: &str, parent: Option<&str>, seq: u64, kind: &str, input: Value, output: Value| TapeNode {
        id: Some(id.into()),
        parent_id: parent.map(str::to_owned),
        record: TapeRecord {
            seq,
            ts_ms: seq * 10,
            kind: kind.into(),
            input,
            output,
            duration_ms: 1,
            model: None,
            plugin_state: Default::default(),
        },
    };
    let tree = TapeLog {
        header: Default::default(),
        nodes: vec![
            mk_node("n1", None, 1, "turn.done", json!({"turn": 1, "status": "completed"}), json!({"reply": "root"})),
            mk_node("n2", Some("n1"), 2, "tool", json!({}), json!({"id": "c1", "name": "bad_a", "output": {"Err": "boom-a"}})),
            mk_node("n3", Some("n2"), 3, "turn.done", json!({"turn": 2, "status": "error"}), json!({"reply": "branch-a-err"})),
            mk_node("n4", Some("n1"), 4, "event", json!({}), json!({"kind": "external", "payload": {"text": "branch-b-step"}})),
            mk_node("n5", Some("n4"), 5, "turn.done", json!({"turn": 2, "status": "completed"}), json!({"reply": "branch-b-ok"})),
        ],
    };

    // Fork at HEAD (None) or Branch B tip ("n5"): zero trailing descendants -> clean_fork!
    let head_sum = summarize_abandoned_branch(&tree, None).unwrap();
    assert_eq!(head_sum.outcome, "clean_fork");
    assert_eq!(head_sum.abandoned_branch_id, None);
    let b_tip_sum = summarize_abandoned_branch(&tree, Some("n5")).unwrap();
    assert_eq!(b_tip_sum.outcome, "clean_fork");
    assert_eq!(b_tip_sum.abandoned_branch_id, None);
    assert!(b_tip_sum.failed_tools.is_empty());

    // Fork at interior node "n1": summarizes latest descendant branch ("n5"), NOT sibling "n3" once "n4->n5" is latest.
    let n1_sum = summarize_abandoned_branch(&tree, Some("n1")).unwrap();
    assert_eq!(n1_sum.abandoned_branch_id.as_deref(), Some("n5"));
    assert_eq!(n1_sum.outcome, "abandoned");
    assert!(n1_sum.failed_tools.is_empty());

    // 2. Chained forks A -> B -> C: Tape C replacing Tape B's inherited summary S1 with S2.
    let tmp = td();
    let dir = tmp.path();

    // Tape A: turn 1 (ok) -> turn 2 (failed tool_a).
    let mut ctx_a = ctx_m(vec![
        Ok(ModelReply { text: "a1-ok".into(), ..Default::default() }),
        Ok(ModelReply { calls: vec![tc("ca", "tool_a", json!({}))], ..Default::default() }),
        Ok(ModelReply { text: "a2-err".into(), ..Default::default() }),
    ])
    .0;
    ctx_a.tool(impromptu_core::Func::tool_typed::<Value, _, _>("tool_a", "fails", |_inp, _| async {
        Err("tool_a failed".into())
    }));
    let (tape_a, _) = TapeRun::session(dir, "chain-a").into_tape().unwrap();
    ctx_a.source(|s, _| async move {
        s.push(Event::new("external", json!({"text": "a1 prompt"})));
        s.push(Event::new("external", json!({"text": "a2 prompt"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    TapeRun::new(&tape_a).run(&mut ctx_a).await.unwrap();
    let turns_a: Vec<String> = read_tape_log(&tape_a)
        .unwrap()
        .nodes
        .iter()
        .filter(|n| n.record.kind == "turn.done")
        .filter_map(|n| n.id.clone())
        .collect();

    // Tape B forks A at turn 1 (inheriting S1 mentioning tool_a), records turn 2 (ok) + turn 3 (failed tool_b).
    let bm_b = BranchMode::resolve_with_summary(dir, None, Some(&turns_a[0]), true).unwrap();
    let mut ctx_b = ctx_m(vec![
        Ok(ModelReply { text: "b1-ok".into(), ..Default::default() }),
        Ok(ModelReply { calls: vec![tc("cb", "tool_b", json!({}))], ..Default::default() }),
        Ok(ModelReply { text: "b2-err".into(), ..Default::default() }),
    ])
    .0;
    ctx_b.tool(impromptu_core::Func::tool_typed::<Value, _, _>("tool_b", "fails", |_inp, _| async {
        Err("tool_b failed".into())
    }));
    bm_b.apply(&mut ctx_b);
    let tape_b = bm_b.prepare_tape_target(dir, "chain-b").unwrap().path;
    ctx_b.source(|s, _| async move {
        s.push(Event::new("external", json!({"text": "b1 prompt"})));
        s.push(Event::new("external", json!({"text": "b2 prompt"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    bm_b.tape_run(dir, "chain-b").run(&mut ctx_b).await.unwrap();
    let turns_b: Vec<String> = read_tape_log(&tape_b)
        .unwrap()
        .nodes
        .iter()
        .filter(|n| n.record.kind == "turn.done")
        .filter_map(|n| n.id.clone())
        .collect();
    assert_eq!(turns_b.len(), 2);

    // Tape C forks Tape B at its first turn (abandoning turn 2 with tool_b -> S2).
    let br_c = resume_branch_with_summary(dir, &turns_b[0], true).unwrap();
    let s2 = br_c.branch_summary.as_ref().expect("S2 present");
    assert!(s2.failed_tools.iter().any(|t| t.contains("tool_b")));
    let summary_msgs: Vec<&Message> = br_c
        .state
        .messages
        .iter()
        .filter(|m| m.role == "user" && m.content.starts_with(FORK_SUMMARY_PREFIX))
        .collect();
    assert_eq!(summary_msgs.len(), 1, "expected exactly 1 summary message, got {summary_msgs:?}");
    assert!(summary_msgs[0].content.contains("tool_b"), "stale S1 retained: {:?}", summary_msgs[0]);
    assert!(!summary_msgs[0].content.contains("tool_a"), "stale S1 retained: {:?}", summary_msgs[0]);

    // Applying BranchResume twice remains idempotent on S2.
    let mut ctx_c = Context::default();
    br_c.apply(&mut ctx_c);
    br_c.apply(&mut ctx_c);
    assert_eq!(
        ctx_c
            .turn_state()
            .messages
            .iter()
            .filter(|m| m.role == "user" && m.content.starts_with(FORK_SUMMARY_PREFIX))
            .count(),
        1
    );
}

#[tokio::test]
async fn tape_replay_and_fork_preserve_per_message_model_stamps_across_swaps() {
    let setup = |b: Arc<MockModel>, texts: &[&str]| {
        let mut base = Context::with_model(b);
        impromptu_turn::Turn::default().register(&mut base);
        send_exts(base, texts, true)
    };
    let tmp = td();
    let r1 = Ok(ModelReply {
        text: "from-alpha".into(),
        signature: Some("sig-alpha".into()),
        meta: json!({"model": "gemini/alpha"}).as_object().unwrap().clone(),
        ..Default::default()
    });
    let r2 = Ok(ModelReply {
        text: "from-beta".into(),
        signature: Some("sig-beta".into()),
        meta: json!({"model": "gemini/beta"}).as_object().unwrap().clone(),
        ..Default::default()
    });
    let mut ctx = setup(Arc::new(MockModel::scripted(vec![r1, r2])), &["p1", "p2"]);
    let tape = Tape::session(tmp.path(), "cross-model-sess").run(&mut ctx).await.unwrap();

    // Full session reload preserves distinct per-turn `Message.model` & `signature` verbatim.
    let reloaded = recon(&tape, None);
    assert_eq!(reloaded.state.messages.len(), 4);
    assert_eq!(reloaded.state.messages[1].model.as_deref(), Some("gemini/alpha"));
    assert_eq!(reloaded.state.messages[1].signature.as_deref(), Some("sig-alpha"));
    assert_eq!(reloaded.state.messages[3].model.as_deref(), Some("gemini/beta"));
    assert_eq!(reloaded.state.messages[3].signature.as_deref(), Some("sig-beta"));

    // Fork at turn-1 resumed onto `gemini/gamma` retains `gemini/alpha` on turn 1 and stamps
    // `gemini/gamma` on turn 2 for downstream cross-model signature continuity checks.
    let forked = recon(&tape, Some("cross-model-sess:turn-1"));
    assert_eq!(forked.state.messages.len(), 2);
    assert_eq!(forked.state.messages[1].model.as_deref(), Some("gemini/alpha"));
    let r_gamma = Ok(ModelReply {
        text: "from-gamma".into(),
        signature: Some("sig-gamma".into()),
        meta: json!({"model": "gemini/gamma"}).as_object().unwrap().clone(),
        ..Default::default()
    });
    let mut ctx_g = setup(Arc::new(MockModel::scripted(vec![r_gamma])), &["p2-fork"]);
    forked.apply(&mut ctx_g);
    let tape_g = Tape::session(tmp.path(), "cross-model-sess").run(&mut ctx_g).await.unwrap();
    let reloaded_g = recon(&tape_g, None);
    assert_eq!(reloaded_g.state.messages[1].model.as_deref(), Some("gemini/alpha"));
    assert_eq!(reloaded_g.state.messages[3].model.as_deref(), Some("gemini/gamma"));
}

#[tokio::test]
async fn tape_replay_and_fork_prefer_canonical_model_over_bare_model_meta() {
    let setup = |b: Arc<MockModel>, texts: &[&str]| {
        let mut base = Context::with_model(b);
        impromptu_turn::Turn::default().register(&mut base);
        send_exts(base, texts, true)
    };
    let tmp = td();
    let r1 = Ok(ModelReply {
        text: "from-prod".into(),
        signature: Some("sig-prod".into()),
        meta: json!({"model": "alpha", "canonical_model": "  acme/alpha  "})
            .as_object()
            .unwrap()
            .clone(),
        ..Default::default()
    });
    let r2 = Ok(ModelReply {
        text: "from-blank".into(),
        signature: Some("sig-blank".into()),
        meta: json!({"model": "beta", "canonical_model": "   "})
            .as_object()
            .unwrap()
            .clone(),
        ..Default::default()
    });
    let r3 = Ok(ModelReply {
        text: "from-non-string".into(),
        signature: Some("sig-non-string".into()),
        meta: json!({"model": "gamma", "canonical_model": 7})
            .as_object()
            .unwrap()
            .clone(),
        ..Default::default()
    });
    let r4 = Ok(ModelReply {
        text: "from-hint".into(),
        signature: Some("sig-hint".into()),
        meta: json!({"model": "  ", "canonical_model": ""})
            .as_object()
            .unwrap()
            .clone(),
        ..Default::default()
    });
    let mut ctx = setup(
        Arc::new(MockModel::scripted(vec![r1, r2, r3, r4])),
        &["p1", "p2", "p3", "p4"],
    );
    ctx.update_turn_state(|s| {
        s.plugin_state.insert("model_hint".into(), json!({"model": "acme/hinted"}));
    });
    let tape = Tape::session(tmp.path(), "canon-model-sess").run(&mut ctx).await.unwrap();

    let reloaded = recon(&tape, None);
    assert_eq!(reloaded.state.messages.len(), 8);
    assert_eq!(reloaded.state.messages[1].model.as_deref(), Some("acme/alpha"));
    assert_eq!(reloaded.state.messages[1].signature.as_deref(), Some("sig-prod"));
    assert_eq!(reloaded.state.messages[3].model.as_deref(), Some("beta"));
    assert_eq!(reloaded.state.messages[5].model.as_deref(), Some("gamma"));
    assert_eq!(reloaded.state.messages[7].model.as_deref(), Some("acme/hinted"));

    // Forking at turn-1 keeps the canonical prod domain and distinguishes a staging reply
    // carrying the same bare catalog model slug.
    let forked = recon(&tape, Some("canon-model-sess:turn-1"));
    assert_eq!(forked.state.messages.len(), 2);
    assert_eq!(forked.state.messages[1].model.as_deref(), Some("acme/alpha"));
    let r_staging = Ok(ModelReply {
        text: "from-staging".into(),
        signature: Some("sig-staging".into()),
        meta: json!({"model": "alpha", "canonical_model": "acme:staging/alpha"})
            .as_object()
            .unwrap()
            .clone(),
        ..Default::default()
    });
    let mut ctx_s = setup(Arc::new(MockModel::scripted(vec![r_staging])), &["p2-fork"]);
    forked.apply(&mut ctx_s);
    let tape_s = Tape::session(tmp.path(), "canon-model-sess").run(&mut ctx_s).await.unwrap();
    let reloaded_s = recon(&tape_s, None);
    assert_eq!(reloaded_s.state.messages[1].model.as_deref(), Some("acme/alpha"));
    assert_eq!(reloaded_s.state.messages[3].model.as_deref(), Some("acme:staging/alpha"));
}

#[tokio::test]
async fn tape_branch_state_io_and_fork_isolate_scoped_keys_across_fork_and_resume() {
    use impromptu_core::{StateFn, StatePutFn};
    use impromptu_tape::{
        branch_state_io, fork_branch_state, reconstruct_branch_from_path, TapeBranchMeta,
        TapeBranchScope, TAPE_STATE_KEY,
    };
    use std::collections::BTreeMap;

    // 1. Bijective segment encoding prevents delimiter collisions.
    let s1 = TapeBranchScope::new("sess.one", "two");
    let s2 = TapeBranchScope::new("sess", "one.two");
    let s3 = TapeBranchScope::new("sess/a:b", "branch%main@n1");
    assert_ne!(s1.scoped_key("models.virtual"), s2.scoped_key("models.virtual"));
    for sc in [&s1, &s2, &s3] {
        let key = sc.scoped_key("models.virtual");
        assert_eq!(TapeBranchScope::parse_scoped_key("models.virtual", &key).as_ref(), Some(sc));
    }

    // 2. `branch_state_io` + `fork_branch_state` clone only the target parent branch without bleed.
    let backing: Arc<std::sync::Mutex<BTreeMap<String, Value>>> =
        Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let b_r = backing.clone();
    let base_get: StateFn =
        Arc::new(move |k: String| {
            let v = b_r.lock().unwrap().get(&k).cloned();
            Box::pin(async move { Ok(v) })
        });
    let b_w = backing.clone();
    let base_put: StatePutFn = Arc::new(move |patch: BTreeMap<String, Option<Value>>| {
        let mut g = b_w.lock().unwrap();
        for (k, v) in patch {
            match v {
                Some(val) => {
                    g.insert(k, val);
                }
                None => {
                    g.remove(&k);
                }
            }
        }
        Box::pin(async move { Ok(()) })
    });

    let root = TapeBranchScope::root("s.1");
    let child = TapeBranchScope::new("s.1", "fork.a");
    let (root_get, root_put) = branch_state_io(base_get.clone(), base_put.clone(), &root);
    root_put(BTreeMap::from([("models.virtual".into(), Some(json!({"resolved": "m/a", "step": 1})))]))
        .await
        .unwrap();
    let cloned =
        fork_branch_state(&Some(base_get.clone()), &base_put, &root, &child, &["models.virtual"])
            .await
            .unwrap();
    assert_eq!(cloned.len(), 1);

    let (child_get, child_put) = branch_state_io(base_get.clone(), base_put.clone(), &child);
    assert_eq!(child_get("models.virtual".into()).await.unwrap(), Some(json!({"resolved": "m/a", "step": 1})));
    child_put(BTreeMap::from([(
        "models.virtual".into(),
        Some(json!({"resolved": "m/b", "step": 9})),
    )]))
    .await
    .unwrap();
    // Root untouched after child mutation.
    assert_eq!(root_get("models.virtual".into()).await.unwrap(), Some(json!({"resolved": "m/a", "step": 1})));
    assert_eq!(child_get("models.virtual".into()).await.unwrap(), Some(json!({"resolved": "m/b", "step": 9})));

    // 3. Mid-tape `--fork` publishes exact historical `fork_state` on `state["tape"]`.
    let tmp = td();
    let root_path = tmp.path().join("hist-root.jsonl");
    let fork_path = tmp.path().join("hist-fork.jsonl");
    let root_vkey = TapeBranchScope::root("hist-root").scoped_key("models.virtual");
    let mut ctx_r = ctx_m(vec![
        Ok(ModelReply { text: "t1".into(), ..Default::default() }),
        Ok(ModelReply { text: "t2".into(), ..Default::default() }),
    ])
    .0;
    ctx_r.source(|s, _| async move {
        s.push(Event::new("external", json!({"text": "u1"})));
        s.push(Event::new("external", json!({"text": "u2"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx_r.on("vstate_writer", ["turn.start"], move |inp: impromptu_core::Input, _| {
        let root_vkey = root_vkey.clone();
        async move {
            Ok(Output::default().with_plugin_state(&root_vkey, &json!({"turn_seen": inp.turn()})))
        }
    });
    Tape::new(&root_path).run(&mut ctx_r).await.unwrap();
    let log = read_tape_log(&root_path).unwrap();
    let n1 = log.nodes.iter().find(|n| n.record.kind == "turn.done").unwrap().id.clone().unwrap();

    let mut ctx_f =
        ctx_m(vec![Ok(ModelReply { text: "f1".into(), ..Default::default() })]).0;
    reconstruct_branch_from_path(&root_path, Some(&n1)).unwrap().apply(&mut ctx_f);
    ctx_f.source(|s, _| async move {
        s.push(Event::new("external", json!({"text": "fu1"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    Tape::new(&fork_path)
        .parent(Some(root_path.clone()), Some(n1.clone()))
        .run(&mut ctx_f)
        .await
        .unwrap();
    let meta: TapeBranchMeta =
        serde_json::from_value(ctx_f.plugin_state_get(TAPE_STATE_KEY).unwrap()).unwrap();
    assert_eq!(meta.session_id, "hist-fork");
    assert_eq!(meta.branch_id, "main");
    assert_eq!(meta.parent_session_id.as_deref(), Some("hist-root"));
    assert_eq!(meta.parent_branch_id.as_deref(), Some("main"));
    assert_eq!(meta.parent_node_id.as_deref(), Some(n1.as_str()));
    assert_eq!(
        meta.fork_state["models.virtual.hist-root.main"],
        json!({"turn_seen": 1}),
        "mid-tape fork must snapshot turn 1's state, not turn 2's"
    );
}

#[tokio::test]
async fn tape_fork_and_rewind_capture_in_session_overlay_branch_state_model_agnostically() {
    use impromptu_core::{StateFn, StatePutFn};
    use impromptu_tape::{
        extract_branch_scoped_entries, fork_branch_state, read_tape_log,
        reconstruct_branch_from_path, TapeBranchMeta, TapeBranchScope, TAPE_STATE_KEY,
    };
    use std::collections::BTreeMap;

    // 1. Model-agnostic `fork_branch_state` honors an active `<root>.branch` in-session overlay
    //    whose `tape_scope == parent` (without touching `parent` or `overlay` in backing Store).
    let backing: Arc<std::sync::Mutex<BTreeMap<String, Value>>> =
        Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let main_scope = TapeBranchScope::root("resumed-sess");
    let exp_scope = TapeBranchScope::new("resumed-sess", "exp");
    let main_key = main_scope.scoped_key("router.virtual");
    let exp_key = exp_scope.scoped_key("router.virtual");
    {
        let mut g = backing.lock().unwrap();
        g.insert(main_key.clone(), json!({ "step": 1, "from": "stale-main" }));
        g.insert(exp_key.clone(), json!({ "step": 2, "from": "overlay-exp" }));
        g.insert(
            "router.branch".into(),
            json!({
                "scope": { "session_id": "resumed-sess", "branch_id": "exp" },
                "tape_scope": { "session_id": "resumed-sess", "branch_id": "main" }
            }),
        );
    }
    let b_r = backing.clone();
    let get: StateFn = Arc::new(move |k: String| {
        let v = b_r.lock().unwrap().get(&k).cloned();
        Box::pin(async move { Ok(v) })
    });
    let b_w = backing.clone();
    let put: StatePutFn = Arc::new(move |patch: BTreeMap<String, Option<Value>>| {
        let mut g = b_w.lock().unwrap();
        for (k, v) in patch {
            match v {
                Some(val) => {
                    g.insert(k, val);
                }
                None => {
                    g.remove(&k);
                }
            }
        }
        Box::pin(async move { Ok(()) })
    });

    let child = TapeBranchScope::new("resumed-sess", "child-a");
    let copied =
        fork_branch_state(&Some(get), &put, &main_scope, &child, &["router.virtual"]).await.unwrap();
    let child_key = child.scoped_key("router.virtual");
    assert_eq!(copied[&child_key], json!({ "step": 2, "from": "overlay-exp" }));
    assert_eq!(backing.lock().unwrap()[&main_key], json!({ "step": 1, "from": "stale-main" }));
    assert_eq!(backing.lock().unwrap()[&exp_key], json!({ "step": 2, "from": "overlay-exp" }));

    // Unrelated namespace `other.state` must NOT be captured when only `router.branch` overlays.
    let mut mixed_ps = backing.lock().unwrap().clone();
    mixed_ps.insert(exp_scope.scoped_key("other.state"), json!({ "unrelated": true }));
    let extracted = extract_branch_scoped_entries(&mixed_ps, &main_scope);
    assert_eq!(extracted[&exp_key], json!({ "step": 2, "from": "overlay-exp" }));
    assert_eq!(extracted["router.branch"]["scope"]["branch_id"], json!("exp"));
    assert!(!extracted.contains_key(&exp_scope.scoped_key("other.state")));

    // 2. Non-tip in-tape fork anchored at `n2` (recorded after an in-session `<ns>.branch` fork to
    //    `exp` and before `n3` on `exp`) preserves `exp@n2` in `fork_state` (not stale `main@n1`
    //    and not later `exp@n3`).
    let dir = tempfile::tempdir().unwrap();
    let tape_path = dir.path().join("ov-sess.jsonl");
    let mut ctx1 = ctx_m(vec![
        Ok(ModelReply { text: "r1".into(), ..Default::default() }),
        Ok(ModelReply { text: "r2".into(), ..Default::default() }),
        Ok(ModelReply { text: "r3".into(), ..Default::default() }),
    ])
    .0;
    ctx1.source(|s, _| async move {
        s.push(Event::new("external", json!({ "text": "u1" })));
        s.push(Event::new("external", json!({ "text": "u2" })));
        s.push(Event::new("external", json!({ "text": "u3" })));
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx1.on("ov_writer", ["turn.start"], |inp: impromptu_core::Input, _| async move {
        let t = inp.turn();
        if t == 1 {
            Ok(Output::default()
                .with_plugin_state("models.virtual.ov-sess.main", &json!({ "turn_seen": 1 })))
        } else {
            Ok(Output::default()
                .with_plugin_state(
                    "models.branch",
                    &json!({
                        "scope": { "session_id": "ov-sess", "branch_id": "exp" },
                        "tape_scope": { "session_id": "ov-sess", "branch_id": "main" }
                    }),
                )
                .with_plugin_state("models.virtual.ov-sess.exp", &json!({ "turn_seen": t })))
        }
    });
    Tape::new(&tape_path).run(&mut ctx1).await.unwrap();

    let log = read_tape_log(&tape_path).unwrap();
    let dones: Vec<String> = log
        .nodes
        .iter()
        .filter(|n| n.record.kind == "turn.done")
        .filter_map(|n| n.id.clone())
        .collect();
    assert_eq!(dones.len(), 3);
    let n2 = dones[1].clone();

    // Reconstruct at non-tip `n2` and resume/append a new branch in the SAME tape.
    let mut ctx2 =
        ctx_m(vec![Ok(ModelReply { text: "r2b".into(), ..Default::default() })]).0;
    reconstruct_branch_from_path(&tape_path, Some(&n2)).unwrap().apply(&mut ctx2);
    ctx2.source(|s, _| async move {
        s.push(Event::new("external", json!({ "text": "u2b" })));
        s.push(Event::new("shutdown", Value::Null));
    });
    Tape::append(&tape_path).parent_node(Some(n2)).run(&mut ctx2).await.unwrap();
    let meta: TapeBranchMeta =
        serde_json::from_value(ctx2.plugin_state_get(TAPE_STATE_KEY).unwrap()).unwrap();
    assert_ne!(meta.branch_id, "main");
    assert_eq!(
        meta.fork_state["models.virtual.ov-sess.exp"],
        json!({ "turn_seen": 2 }),
        "non-tip in-tape fork at n2 must capture overlay state at turn 2 (not 1 or 3)"
    );
    assert_eq!(meta.fork_state["models.branch"]["scope"]["branch_id"], json!("exp"));
}

fn dir_file_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| e.metadata().ok().filter(|m| m.is_file()).map(|m| m.len()))
        .sum()
}

fn referenced_blob_ids(raw_jsonl: &str) -> std::collections::BTreeSet<String> {
    raw_jsonl
        .split("\"$blob\"")
        .skip(1)
        .filter_map(|part| {
            part.split('"')
                .nth(1)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains(['/', '\\', '.']))
                .map(String::from)
        })
        .collect()
}

#[tokio::test] // allow_core_test
async fn tape_deduplicates_large_system_prompt_and_messages_across_25_steps() {
    let sys = "You are a concise, thorough assistant.\n".repeat(13_500);
    assert!(sys.len() > 500 * 1024, "expected >500 KiB prompt, got {}", sys.len());
    let mut replies = Vec::with_capacity(25);
    for i in 0..24 {
        replies.push(tok_r(
            &format!("calling {i}"),
            vec![tc(&format!("c{i}"), "ping", json!({"msg": format!("step-{i}")}))],
            100,
            10,
        ));
    }
    replies.push(tok_r("all-25-done", vec![], 100, 10));

    let mut ctx = ctx_m(replies).0;
    ctx.set_system_prompt(&sys);
    ctx.tool(echo_tool());
    let (tmp, tape, live_ctx) = rec_texts(ctx, "sess-25-prompt", &["go"]).await;

    let jsonl_bytes = std::fs::metadata(&tape).unwrap().len();
    let blobs_dir = tmp.path().join("blobs");
    let blobs_bytes = dir_file_bytes(&blobs_dir);
    let total_bytes = jsonl_bytes + blobs_bytes;
    assert!(
        total_bytes < 2_000_000,
        "25-step turn with {} B system prompt wrote {total_bytes} B (jsonl={jsonl_bytes}, blobs={blobs_bytes}); expected < 2 MB",
        sys.len()
    );
    assert!(
        jsonl_bytes < 700_000,
        "expected jsonl to contain only header + compact deltas, got {jsonl_bytes} B"
    );

    let log = read_tape_log(&tape).unwrap();
    let model_nodes: Vec<_> = log.nodes.iter().filter(|n| n.record.kind == "model").collect();
    assert_eq!(model_nodes.len(), 25);
    let trimmed_sys = sys.trim();
    for (i, mn) in model_nodes.iter().enumerate() {
        let msgs = mn.record.input["messages"].as_array().expect("messages array");
        assert_eq!(msgs.len(), 2 + 2 * i, "step {i} message count");
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"].as_str(), Some(trimmed_sys));
    }

    let replayed = replay_ok(&tape).await;
    assert_eq!(replayed.turn_state().messages, live_ctx.turn_state().messages);

    // Flat `$blob` portability: copying only the `.jsonl` and `$blob` IDs appearing directly
    // inside it (without scanning blobs recursively) must preserve lossless read and replay.
    let raw_jsonl = std::fs::read_to_string(&tape).unwrap();
    let export_tmp = td();
    let export_tape = export_tmp.path().join("trajectory.jsonl");
    let export_blobs = export_tmp.path().join("blobs");
    std::fs::create_dir_all(&export_blobs).unwrap();
    std::fs::copy(&tape, &export_tape).unwrap();
    let refs = referenced_blob_ids(&raw_jsonl);
    assert!(!refs.is_empty(), "expected spilled blobs for 500 KiB prompt");
    for sha in &refs {
        let name = format!("{sha}.json");
        let src = blobs_dir.join(&name);
        let blob_raw = std::fs::read_to_string(&src).unwrap();
        assert!(!blob_raw.contains("\"$blob\""), "blob {name} must not contain nested $blob refs");
        std::fs::copy(&src, export_blobs.join(&name)).unwrap();
    }
    drop(tmp);

    let exported_log = read_tape_log(&export_tape).unwrap();
    assert_eq!(exported_log.nodes, log.nodes);
    let exported_replay = replay_ok(&export_tape).await;
    assert_eq!(exported_replay.turn_state().messages, live_ctx.turn_state().messages);
}

#[tokio::test] // allow_core_test
async fn tape_deduplicates_large_plugin_state_across_records_and_redacts_spills() {
    let secret = ["sk", "-proj-", "PluginStateSecret1234567890"].join("");
    let big_catalog = json!({
        "entries": (0..100)
            .map(|i| json!({"name": format!("entry-{i}"), "body": "x".repeat(5_000)}))
            .collect::<Vec<_>>(),
        "note": format!("api_key={secret}"),
    });
    let mut replies = Vec::with_capacity(25);
    for i in 0..24 {
        replies.push(tok_r(
            "",
            vec![tc(&format!("c{i}"), "ping", json!({"msg": format!("item-{i}")}))],
            50,
            5,
        ));
    }
    replies.push(ok_text("done"));

    let mut ctx = ctx_m(replies).0;
    ctx.plugin_state_insert("catalog.big", big_catalog);
    ctx.tool(echo_tool());
    ctx.on("shell_tracker", ["step.start", "tool.done", "step.done"], |inp, _| async move {
        if inp.event.kind == "tool.done" {
            let prev = inp
                .turn_state()
                .plugin_state
                .get("shell")
                .and_then(|v| v["count"].as_u64())
                .unwrap_or(0);
            return Ok(Output::default().with_plugin_state("shell", &json!({"count": prev + 1})));
        }
        Ok(Output::default())
    });
    let (tmp, tape, _live_ctx) = rec_texts(ctx, "sess-25-pstate", &["run"]).await;

    let raw_jsonl = std::fs::read_to_string(&tape).unwrap();
    let jsonl_bytes = raw_jsonl.len() as u64;
    let header_bytes = raw_jsonl.lines().next().map_or(0, str::len) as u64;
    let record_bytes = jsonl_bytes.saturating_sub(header_bytes);
    let blobs_dir = tmp.path().join("blobs");
    let blobs_bytes = dir_file_bytes(&blobs_dir);
    let total_bytes = jsonl_bytes + blobs_bytes;

    let log = read_tape_log(&tape).unwrap();
    assert!(log.nodes.len() >= 100, "expected >= 100 records, got {}", log.nodes.len());
    assert!(
        record_bytes < 200_000,
        "{} records wrote {record_bytes} B of non-header jsonl; expected < 200 KB",
        log.nodes.len()
    );
    assert!(
        total_bytes < 2_000_000,
        "{} records wrote {total_bytes} B total (jsonl={jsonl_bytes}, blobs={blobs_bytes}); expected < 2 MB",
        log.nodes.len()
    );

    assert!(!raw_jsonl.contains(&secret), "jsonl leaked plugin_state secret");
    for entry in std::fs::read_dir(&blobs_dir).unwrap().flatten() {
        let blob_raw = std::fs::read_to_string(entry.path()).unwrap();
        assert!(!blob_raw.contains(&secret), "blob leaked plugin_state secret");
    }

    for node in &log.nodes {
        let cat = &node.record.plugin_state["catalog.big"];
        assert_eq!(cat["entries"].as_array().map(Vec::len), Some(100));
        assert!(cat["note"].as_str().is_some_and(|s| s.contains("[REDACTED]")));
    }

    let resumed = recon(&tape, None);
    assert_eq!(resumed.state.plugin_state["shell"], json!({"count": 24}));
    assert_eq!(resumed.state.plugin_state["catalog.big"]["entries"].as_array().unwrap().len(), 100);

    let rendered = trace(&tape).unwrap();
    assert!(rendered.contains("catalog.big") && rendered.contains("shell"));
    replay_ok(&tape).await;
}

#[test] // allow_core_test
fn tape_delta_edge_cases_null_delete_literal_blob_compaction_rewind_legacy_and_corrupt() {
    use impromptu_tape::{TapeRecorder, TapeTargetSpec};
    use impromptu_turn::TurnState;
    use std::collections::BTreeMap;

    let tmp = td();
    let tape = tmp.path().join("trajectories/2026-12-20/edge.jsonl");
    let spec = TapeTargetSpec {
        path: tape.clone(),
        is_append: false,
        parent_tape: None,
        parent_node_id: None,
        restore_on_turn_start: false,
        branch_summary: None,
    };
    let mut rec = TapeRecorder::new(spec, Vec::new(), None, Some("m1".into()));
    let mut st = TurnState::default();
    rec.on_app_start(1, &st, Vec::new(), Vec::new(), None, None);

    let big = json!("B".repeat(4096));
    let lit_blob = json!({"$blob": "not-a-real-sha"});
    let lit_msg = json!({"$blob": "literal-msg"});
    let sys1 = json!({"role": "system", "content": "S".repeat(4096)});
    let sys2 = json!({"role": "system", "content": "T".repeat(4096)});
    let u1 = json!({"role": "user", "content": "u1"});
    let m1 = json!({"role": "model", "content": "m1"});
    let u2 = json!({"role": "user", "content": "u2"});
    let summary = json!({"role": "user", "content": "summary"});
    let fresh = json!({"role": "user", "content": "fresh"});
    let alt_u = json!({"role": "user", "content": "alt-branch"});
    let alt_m = json!({"role": "model", "content": "alt-ok"});
    let big_tools: Vec<Value> = (0..200).map(|i| json!(format!("tool_name_{i:04}"))).collect();

    let mut expected_ps: Vec<BTreeMap<String, Value>> = Vec::new();
    let mut expected_msgs: Vec<(usize, Vec<Value>)> = Vec::new();
    let record_model = |rec: &mut TapeRecorder,
                        st: &TurnState,
                        step: u64,
                        msgs: &[Value],
                        tools: &[Value],
                        expected_ps: &mut Vec<BTreeMap<String, Value>>,
                        expected_msgs: &mut Vec<(usize, Vec<Value>)>| {
        let idx = expected_ps.len();
        rec.on_event(
            "trace.model",
            json!({
                "input": {"turn": 1, "step": step, "messages": msgs, "tools": tools},
                "output": {"Ok": {"text": format!("ok-{step}")}},
                "ms": 1,
            }),
            st,
        );
        expected_ps.push(st.plugin_state.clone());
        expected_msgs.push((idx, msgs.to_vec()));
    };

    // r1: post-header large plugin_state + null + deletable + literal $blob.
    st.plugin_state.insert("big".into(), big.clone());
    st.plugin_state.insert("keep_null".into(), Value::Null);
    st.plugin_state.insert("drop_me".into(), json!("bye"));
    st.plugin_state.insert("lit_blob".into(), lit_blob.clone());
    st.plugin_state.insert("small".into(), json!(1));
    rec.on_event("trace.event", json!({"input": null, "output": {"kind": "tick"}}), &st);
    expected_ps.push(st.plugin_state.clone());

    // r2: unchanged plugin_state -> empty delta.
    rec.on_event("trace.callback", json!({"input": {"name": "cb"}, "output": {"Ok": {}}}), &st);
    expected_ps.push(st.plugin_state.clone());

    // r3: delete key, update small, insert new null.
    st.plugin_state.remove("drop_me");
    st.plugin_state.insert("small".into(), json!(2));
    st.plugin_state.insert("new_null".into(), Value::Null);
    rec.on_event("trace.callback", json!({"input": {"name": "cb"}, "output": {"Ok": {}}}), &st);
    expected_ps.push(st.plugin_state.clone());
    let r3_id = rec.active_head_id().unwrap().to_string();

    // r4..r9: initial, append, exact retry, compaction, truncation, system-prompt rewrite.
    let msgs_r4 = vec![sys1.clone(), u1.clone(), lit_msg.clone()];
    let msgs_r5 = vec![sys1.clone(), u1, lit_msg, m1, u2];
    let msgs_r7 = vec![sys1.clone(), summary];
    let msgs_r8 = vec![sys1.clone()];
    let msgs_r9 = vec![sys2, fresh];
    record_model(&mut rec, &st, 1, &msgs_r4, &big_tools, &mut expected_ps, &mut expected_msgs);
    record_model(&mut rec, &st, 2, &msgs_r5, &big_tools, &mut expected_ps, &mut expected_msgs);
    record_model(&mut rec, &st, 3, &msgs_r5, &big_tools, &mut expected_ps, &mut expected_msgs);
    record_model(&mut rec, &st, 4, &msgs_r7, &big_tools, &mut expected_ps, &mut expected_msgs);
    record_model(&mut rec, &st, 5, &msgs_r8, &big_tools, &mut expected_ps, &mut expected_msgs);
    record_model(&mut rec, &st, 6, &msgs_r9, &big_tools, &mut expected_ps, &mut expected_msgs);

    // r10: clear plugin_state to empty; r11: repopulate.
    st.plugin_state.clear();
    rec.on_event("trace.callback", json!({"input": {"name": "cb"}, "output": {"Ok": {}}}), &st);
    expected_ps.push(st.plugin_state.clone());
    st.plugin_state.insert("after_clear".into(), json!(true));
    rec.on_event("trace.callback", json!({"input": {"name": "cb"}, "output": {"Ok": {}}}), &st);
    expected_ps.push(st.plugin_state.clone());

    // Rewind to r3 and diverge: r12 must be a self-contained keyframe, r13 deltas from r12.
    rec.set_branch_head(Some(r3_id.clone())).unwrap();
    st.plugin_state = BTreeMap::from([("big".into(), big.clone()), ("branch".into(), json!("alt"))]);
    let msgs_r12 = vec![sys1.clone(), alt_u.clone()];
    let msgs_r13 = vec![sys1, alt_u, alt_m];
    record_model(&mut rec, &st, 10, &msgs_r12, &big_tools, &mut expected_ps, &mut expected_msgs);
    record_model(&mut rec, &st, 11, &msgs_r13, &big_tools, &mut expected_ps, &mut expected_msgs);
    let r13_id = rec.active_head_id().unwrap().to_string();
    rec.on_app_shutdown(1);
    assert_eq!(rec.error(), None);

    // Append/resume on r13: r14 must also be a self-contained keyframe.
    let append_spec = TapeTargetSpec {
        path: tape.clone(),
        is_append: true,
        parent_tape: None,
        parent_node_id: Some(r13_id),
        restore_on_turn_start: false,
        branch_summary: None,
    };
    let mut rec2 = TapeRecorder::new(append_spec, Vec::new(), None, None);
    st.plugin_state = BTreeMap::from([("big".into(), big), ("resumed".into(), json!(true))]);
    rec2.on_app_start(2, &st, Vec::new(), Vec::new(), None, None);
    rec2.on_event("trace.callback", json!({"input": {"name": "cb"}, "output": {"Ok": {}}}), &st);
    expected_ps.push(st.plugin_state.clone());
    rec2.on_app_shutdown(2);
    assert_eq!(rec2.error(), None);

    // Check raw wire invariants (delta lines vs rewind/append keyframes).
    let raw = std::fs::read_to_string(&tape).unwrap();
    let raw_lines: Vec<Value> =
        raw.lines().skip(1).map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(raw_lines.len(), 14);
    assert_eq!(raw_lines[1].get("plugin_state_delta"), Some(&json!({})));
    assert!(raw_lines[1].get("plugin_state").is_none());
    assert_eq!(raw_lines[4]["input_messages_prefix"]["len"], 3);
    assert_eq!(raw_lines[5]["input_messages_prefix"]["len"], 5);
    assert_eq!(raw_lines[5]["input"]["messages"], json!([]));
    assert_eq!(raw_lines[6]["input_messages_prefix"]["len"], 1);
    assert_eq!(raw_lines[7]["input_messages_prefix"]["len"], 1);
    assert!(raw_lines[8].get("input_messages_prefix").is_none());
    assert!(raw_lines[11].get("plugin_state_delta").is_none(), "rewind must emit keyframe");
    assert!(raw_lines[11].get("input_messages_prefix").is_none(), "rewind must reset msg base");
    assert!(raw_lines[11]["plugin_state"]["big"].get("$blob").is_some());
    assert_eq!(raw_lines[12]["input_messages_prefix"]["len"], 2);
    assert!(raw_lines[13].get("plugin_state_delta").is_none(), "append must emit keyframe");
    assert!(raw_lines[13]["plugin_state"]["big"].get("$blob").is_some());

    // Verify lossless round-trip for every record.
    let log = read_tape_log(&tape).unwrap();
    assert_eq!(log.nodes.len(), expected_ps.len());
    for (i, want_ps) in expected_ps.iter().enumerate() {
        assert_eq!(&log.nodes[i].record.plugin_state, want_ps, "plugin_state mismatch at r{}", i + 1);
    }
    for (idx, want_msgs) in expected_msgs {
        assert_eq!(
            log.nodes[idx].record.input["messages"],
            Value::Array(want_msgs),
            "messages mismatch at r{}",
            idx + 1
        );
        assert_eq!(log.nodes[idx].record.input["tools"], Value::Array(big_tools.clone()));
    }

    // Legacy `.jsonl` compatibility: omitted plugin_state, inline plugin_state, whole-input $blob.
    let leg_dir = td();
    let leg_blobs = leg_dir.path().join("blobs");
    std::fs::create_dir_all(&leg_blobs).unwrap();
    let legacy_input = json!({"turn": 1, "step": 1, "messages": [{"role": "user", "content": "hi"}], "tools": []});
    std::fs::write(leg_blobs.join("legacy_in.json"), legacy_input.to_string()).unwrap();
    let leg_tape = leg_dir.path().join("legacy.jsonl");
    let leg_lines = [
        json!({"header": {"session_id": "legacy"}}),
        json!({"id": "legacy:r1", "seq": 1, "ts_ms": 1, "kind": "event", "input": null, "output": {"kind": "x"}, "duration_ms": 0, "plugin_state": {"a": 1}}),
        json!({"id": "legacy:r2", "parent_id": "legacy:r1", "seq": 2, "ts_ms": 2, "kind": "model", "input": {"$blob": "legacy_in"}, "output": {"Ok": {"text": "yo"}}, "duration_ms": 5}),
    ];
    std::fs::write(
        &leg_tape,
        leg_lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();
    let leg_log = read_tape_log(&leg_tape).unwrap();
    assert_eq!(leg_log.nodes[0].record.plugin_state, BTreeMap::from([("a".into(), json!(1))]));
    assert!(leg_log.nodes[1].record.plugin_state.is_empty());
    assert_eq!(leg_log.nodes[1].record.input, legacy_input);

    // Corrupt delta/prefix references must fail closed.
    let base_line = json!({"id": "c:r1", "seq": 1, "ts_ms": 0, "kind": "model", "input": {"messages": [{"role": "user", "content": "a"}]}, "output": null, "duration_ms": 0, "plugin_state": {"k": 1}});
    let bad_cases = [
        json!({"id": "c:r2", "seq": 2, "ts_ms": 0, "kind": "event", "input": null, "output": null, "duration_ms": 0, "plugin_state_delta": {}}),
        json!({"id": "c:r2", "parent_id": "c:missing", "seq": 2, "ts_ms": 0, "kind": "event", "input": null, "output": null, "duration_ms": 0, "plugin_state_delta": {}}),
        json!({"id": "c:r2", "parent_id": "c:r1", "seq": 2, "ts_ms": 0, "kind": "event", "input": null, "output": null, "duration_ms": 0, "plugin_state": {"k": 2}, "plugin_state_delta": {}}),
        json!({"id": "c:r2", "parent_id": "c:r1", "seq": 2, "ts_ms": 0, "kind": "model", "input": {"messages": []}, "output": null, "duration_ms": 0, "input_messages_prefix": {"base": "c:missing", "len": 1}}),
        json!({"id": "c:r2", "parent_id": "c:r1", "seq": 2, "ts_ms": 0, "kind": "model", "input": {"messages": []}, "output": null, "duration_ms": 0, "input_messages_prefix": {"base": "c:r1", "len": 2}}),
        json!({"id": "c:r2", "parent_id": "c:r1", "seq": 2, "ts_ms": 0, "kind": "model", "input": {"messages": "nope"}, "output": null, "duration_ms": 0, "input_messages_prefix": {"base": "c:r1", "len": 1}}),
    ];
    for (i, bad) in bad_cases.iter().enumerate() {
        let bp = leg_dir.path().join(format!("bad-{i}.jsonl"));
        std::fs::write(&bp, format!("{base_line}\n{bad}\n")).unwrap();
        assert!(read_tape_log(&bp).is_err(), "corrupt case {i} must fail closed: {bad}");
    }
}

#[tokio::test] // allow_core_test
async fn m1_3b_inproc_tape_partitions_by_store_and_acl_hash() {
    let tmp = td();

    let (mut ctx, _) = ctx_m(vec![
        ok_text("PERSONAL_TAPE_REPLY"),
        tok_r("", vec![tc("f1", "flaky", json!({})), tc("f2", "flaky", json!({}))], 0, 0),
        ok_text("SEC_TAPE_REPLY"),
        ok_text("GEN_TAPE_REPLY"),
        tok_r("", vec![tc("r1", "flaky", json!({})), tc("r2", "flaky", json!({}))], 0, 0),
        ok_text("RO_TAPE_REPLY"),
        ok_text("BAD_ACL_TAPE_REPLY"),
    ]);
    ctx.set_system_prompt("base sys");
    // Remote-URI personal primary (SingleUser loopback PG parity) stays on default tape path.
    ctx.set_trusted(
        "stores",
        json!({
            "personal": { "primary": true, "mode": "rw", "remote": true, "profile": "personal" },
            "team-a": { "primary": false, "mode": "rw", "remote": true, "profile": "shared", "shared_execution": true },
            "team-b": { "primary": false, "mode": "ro", "remote": true, "profile": "shared", "shared_execution": true }
        }),
    );
    ctx.tool(Func::tool(
        json!({"name": "flaky", "description": "fails", "parameters": {"type": "object"}}),
        |_| async { Err("TEAM_FLAKY_CANARY boom".into()) },
    ));

    let done_cnt = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let done_n = Arc::new(tokio::sync::Notify::new());
    let (dc, dn) = (Arc::clone(&done_cnt), Arc::clone(&done_n));
    ctx.on("cnt", ["turn.done"], move |_, _| {
        dc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        dn.notify_waiters();
        async { Ok(Output::default()) }
    });
    let mk = |text: &str, wo: Value| {
        Event::new("store.event", json!({"source": "store", "text": text, "turn": true}))
            .with_meta(json!({"wake_origin": wo}))
    };
    ctx.source(move |sink, _| {
        let (done_cnt, done_n) = (Arc::clone(&done_cnt), Arc::clone(&done_n));
        async move {
            let events = [
                mk("PERSONAL_TAPE_CANARY", json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": "personal", "provenance": "directive"})),
                mk("SEC_TAPE_CANARY", json!({"store_alias": "team-a", "acl_hash": "sec_hash"})),
                mk("GEN_TAPE_CANARY", json!({"store_alias": "team-a", "acl_hash": "gen_hash"})),
                mk("RO_TAPE_CANARY", json!({"store_alias": "team-b"})),
                mk("BAD_ACL_TAPE_CANARY", json!({"store_alias": "team-a", "acl_hash": "../../../escaped"})),
            ];
            for (i, ev) in events.into_iter().enumerate() {
                sink.push(ev);
                while done_cnt.load(std::sync::atomic::Ordering::SeqCst) <= i {
                    let fut = done_n.notified();
                    tokio::pin!(fut);
                    fut.as_mut().enable();
                    if done_cnt.load(std::sync::atomic::Ordering::SeqCst) > i {
                        break;
                    }
                    fut.await;
                }
            }
            sink.push(Event::new("shutdown", Value::Null).with_priority(-1));
        }
    });

    let primary_path = Tape::session(tmp.path(), "main-sess").run(&mut ctx).await.unwrap();
    let sec_path = tmp.path().join("partitions/team-a/shared/sec_hash/tape.jsonl");
    let gen_path = tmp.path().join("partitions/team-a/shared/gen_hash/tape.jsonl");
    let ro_path = tmp.path().join("partitions/team-b/shared/default/tape.jsonl");
    assert!(primary_path.is_file());
    assert!(!tmp.path().join("partitions/personal").exists(), "personal stays unpartitioned");
    assert!(!tmp.path().join("escaped").exists(), "traversal acl_hash must not escape");
    assert!(sec_path.is_file(), "missing {sec_path:?}");
    assert!(gen_path.is_file(), "missing {gen_path:?}");
    assert!(ro_path.is_file(), "missing {ro_path:?}");

    let primary_raw = std::fs::read_to_string(&primary_path).unwrap();
    let sec_raw = std::fs::read_to_string(&sec_path).unwrap();
    let gen_raw = std::fs::read_to_string(&gen_path).unwrap();
    let ro_raw = std::fs::read_to_string(&ro_path).unwrap();
    assert!(primary_raw.contains("PERSONAL_TAPE_CANARY"));
    for leak in ["SEC_TAPE", "GEN_TAPE", "RO_TAPE", "BAD_ACL_TAPE", "TEAM_FLAKY_CANARY"] {
        assert!(!primary_raw.contains(leak), "primary tape leaked {leak}");
    }
    assert!(sec_raw.contains("SEC_TAPE_CANARY") && !sec_raw.contains("PERSONAL_TAPE") && !sec_raw.contains("GEN_TAPE"));
    assert!(gen_raw.contains("GEN_TAPE_CANARY") && !gen_raw.contains("PERSONAL_TAPE") && !gen_raw.contains("SEC_TAPE"));
    assert!(ro_raw.contains("RO_TAPE_CANARY") && !ro_raw.contains("PERSONAL_TAPE") && !ro_raw.contains("SEC_TAPE"));
}
