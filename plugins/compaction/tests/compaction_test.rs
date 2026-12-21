//! Behavioral tests for `compaction` (`step.start` / `step.done` proactive compaction +
//! `model.error` retry + `StatePatch`).

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
#[path = "../../../plugins/turn/tests/common/mod.rs"]
mod common;

use common::{reply_text, MockModel};
use impromptu_compaction::{
    handle_model_error, handle_step_done, handle_step_start, CompactionConfig,
    DEFAULT_COMPACT_TOKENS,
};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{Message, ModelReply, ToolCall, ToolResult};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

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
fn register_compaction_handlers(ctx: &mut Context, cfg: CompactionConfig) {
    let cfg = Arc::new(cfg);
    let c1 = Arc::clone(&cfg);
    ctx.on("compaction", ["step.start"], move |inp, _st| {
        let cfg = Arc::clone(&c1);
        async move {
            Ok(match handle_step_start(&cfg, &inp.event.payload, &inp.turn_state())? { Some(p) => Output::default().with_patch(p), None => Output::default() })
        }
    });
    ctx.on("compaction", ["step.done"], move |inp, _st| async move {
        Ok(match handle_step_done(&inp.event.payload, &inp.turn_state()) { Some(p) => Output::default().with_patch(p), None => Output::default() })
    });
    ctx.on("compaction", ["model.error"], move |inp, _st| {
        let cfg = Arc::clone(&cfg);
        async move {
            let (patch, retry) = handle_model_error(&cfg, &inp.event.payload, &inp.turn_state())?;
            let o = Output::default().with_retry(retry);
            Ok(match patch { Some(p) => o.with_patch(p), None => o })
        }
    });
}
fn scripted_ctx(
    replies: Vec<Result<ModelReply, String>>,
    comp: CompactionConfig,
    initial: Vec<Message>,
    prompt: &str,
) -> (Context, Arc<Mutex<Vec<Vec<Message>>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&seen);
    let q = Arc::new(Mutex::new(replies.into_iter()));
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |m| {
        s2.lock().unwrap().push(m.to_vec());
        q.lock().unwrap().next().unwrap_or_else(|| reply_text("ok"))
    })));
    impromptu_turn::Turn::default().register(&mut ctx);
    impromptu_turn::TurnRetry::default().register(&mut ctx);
    register_compaction_handlers(&mut ctx, comp);
    ctx.tool(Func::tool(
        json!({"name": "noop", "description": "n", "parameters": {"type": "object"}}),
        |i| async move { Ok(Output::text(i.event.payload["out"].as_str().unwrap_or("ok"))) },
    ));
    let msgs = initial;
    let sys_n = msgs.iter().take_while(|m| m.role == "system").count();
    if sys_n > 0 {
        ctx.set_system_prompt(msgs[0].content.clone());
    }
    let last_u = prompt.to_string();
    ctx.update_turn_state(|s| s.messages = Arc::new(msgs));
    ctx.source(move |s, _| {
        let p = last_u.clone();
        async move {
            s.push(Event::new("external", json!({"source": "cli", "text": p})));
            s.push(Event::new("shutdown", Value::Null));
        }
    });
    (ctx, seen)
}
fn tc_reply(id: &str, out: &str, ti: u64) -> Result<ModelReply, String> {
    let meta = if ti > 0 {
        [("tokens_in".into(), json!(ti))].into_iter().collect()
    } else {
        Default::default()
    };
    Ok(ModelReply {
        calls: vec![ToolCall { id: id.into(), name: "noop".into(), args: json!({"out": out}), signature: None }],
        meta,
        ..Default::default()
    })
}
fn ti_reply(ti: u64) -> Result<ModelReply, String> {
    let meta = if ti > 0 {
        [("tokens_in".into(), json!(ti))].into_iter().collect()
    } else {
        Default::default()
    };
    Ok(ModelReply { text: "ok".into(), meta, ..Default::default() })
}

#[tokio::test] // allow_core_test
async fn proactive_compaction_archives_segments_and_caches_watermark() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("hist.jsonl");
    let mut t1 = vec![
        Message { role: "system".into(), content: "sys".into(), ..Default::default() },
        Message::user("dir"),
    ];
    for i in 0..8 {
        t1.extend(tp(i, 2500));
    }
    let orig_len = t1.len();
    let (mut ctx, seen) = scripted_ctx(
        vec![tc_reply("n1", &"x".repeat(100), 0), ti_reply(0)],
        CompactionConfig {
            model: Some("m".into()),
            threshold_tokens: Some(600),
            local_history_path: Some(hist),
            write_segments: true,
            strategy: impromptu_compaction::CompactionStrategy::StructuredCheckpoint,
            ..Default::default()
        },
        t1,
        "next",
    );
    ctx.run().await.unwrap();
    let seg = tmp.path().join("hist.segments.jsonl");
    assert!(seg.exists());
    let seg_line = std::fs::read_to_string(&seg).unwrap();
    assert_eq!(seg_line.lines().count(), 1);
    let seg_json: Value = serde_json::from_str(seg_line.lines().next().unwrap()).unwrap();
    assert_eq!(seg_json["messages"].as_array().unwrap().len(), orig_len);
    let reqs = seen.lock().unwrap();
    let first = &reqs[0];
    assert!(first
        .iter()
        .any(|m| m.content.contains("<checkpoint_summary>")
            && m.content.contains("### User Directives")));
    assert_eq!(reqs[1].len(), first.len() + 2);
}

#[tokio::test] // allow_core_test
async fn proactive_compaction_scales_tier1_and_tier2_when_api_tokens_exceed_raw_bytes_estimate() {
    let mut m = Vec::new();
    for i in 0..6 {
        m.extend(tp(i, 40));
    }
    let (mut ctx, seen) = scripted_ctx(
        vec![tc_reply("n1", &"x".repeat(40), 2_000), ti_reply(0)],
        CompactionConfig {
            model: Some("m".into()),
            threshold_tokens: Some(1_000),
            ..Default::default()
        },
        m,
        "hello",
    );
    ctx.run().await.unwrap();
    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0].iter().all(|msg| !msg.content.contains("<checkpoint_summary>")));
    assert!(
        reqs[1].len() < reqs[0].len() + 2
            && reqs[1].iter().any(|msg| msg.content.contains("<checkpoint_summary>"))
    );
}

#[tokio::test] // allow_core_test
async fn proactive_compaction_cooldown_prevents_zero_progress_segment_storm_across_growing_steps() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("storm.jsonl");
    let (mut ctx, seen) = scripted_ctx(
        vec![tc_reply("n1", "short", 1_500), ti_reply(1_500)],
        CompactionConfig {
            model: Some("m".into()),
            threshold_tokens: Some(800),
            local_history_path: Some(hist),
            write_segments: true,
            ..Default::default()
        },
        long_chat(8, 220),
        "next",
    );
    ctx.run().await.unwrap();
    let seg = tmp.path().join("storm.segments.jsonl");
    assert_eq!(std::fs::read_to_string(&seg).unwrap().lines().count(), 1);
    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].len(), reqs[0].len() + 2);
}

#[tokio::test] // allow_core_test
async fn compaction_recovers_from_400_via_model_error_retry_and_state_patch() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&seen);
    let fail = Arc::new(Mutex::new(Some("HTTP 400: prompt is too long".to_string())));
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |m| {
        s2.lock().unwrap().push(m.len());
        if let Some(e) = fail.lock().unwrap().take() {
            Err(e)
        } else {
            reply_text("recovered")
        }
    })));
    impromptu_turn::Turn::default().register(&mut ctx);
    impromptu_turn::TurnRetry::default().register(&mut ctx);
    register_compaction_handlers(
        &mut ctx,
        CompactionConfig { threshold_tokens: Some(DEFAULT_COMPACT_TOKENS), ..Default::default() },
    );
    let mut m = long_chat(4, 50);
    let last_u = m.pop().unwrap();
    ctx.update_turn_state(|s| s.messages = Arc::new(m));
    ctx.source(move |s, _| {
        let last_u = last_u.clone();
        async move {
            s.push(Event::new("external", json!({"source": "cli", "text": last_u.content})));
            s.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();
    let st = &ctx.turn_state();
    let lens = seen.lock().unwrap();
    assert!(
        lens.len() == 2 && lens[1] < lens[0] && st.messages.last().unwrap().content == "recovered"
    );
}

#[tokio::test] // allow_core_test
async fn compaction_isolates_state_and_history_across_spawned_children() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("parent.jsonl");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&seen);
    let m = Arc::new(MockModel::dynamic(move |msgs| {
        let has_marker =
            msgs.iter().any(|x| x.role == "user" && x.content.contains("[Compacted history]"));
        s2.lock().unwrap().push((msgs.len(), has_marker));
        reply_text("done")
    }));
    let mut parent = Context::with_model(m);
    impromptu_turn::Turn::default().register(&mut parent);
    register_compaction_handlers(
        &mut parent,
        CompactionConfig {
            threshold_tokens: Some(600),
            local_history_path: Some(hist),
            write_segments: true,
            ..Default::default()
        },
    );
    parent.update_turn_state(|s| s.messages = Arc::new(long_chat(14, 160)));
    let mut child = parent.fork();
    child.set_turn_state(Default::default());
    let mut deep_child = parent.fork();
    deep_child.update_turn_state(|s| { s.plugin_state.clear(); s.messages = Arc::new(long_chat(14, 160)); });
    deep_child.plugin_state_insert("compaction.spawn_depth", json!(1));
    deep_child.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "child turn"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    parent.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "parent turn"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    parent.run().await.unwrap();
    let _ = impromptu_turn::run_single_turn_prompt(&mut child, "fresh child turn").await.unwrap();
    {
        let calls = seen.lock().unwrap();
        assert!(calls[0].1 && !calls[1].1 && calls[1].0 == 1);
    }
    assert!(tmp.path().join("parent.segments.jsonl").exists());

    let seg_before = std::fs::read_to_string(tmp.path().join("parent.segments.jsonl")).unwrap();
    deep_child.run().await.unwrap();
    let seg_after = std::fs::read_to_string(tmp.path().join("parent.segments.jsonl")).unwrap();
    assert_eq!(seg_before, seg_after);
    assert!(tmp.path().join("parent.d1.segments.jsonl").exists());
}

#[tokio::test] // allow_core_test
async fn emergency_400_retry_persists_across_multi_step_tool_loop_and_anchors_compacted_tokens() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("emerg.jsonl");
    let total_calls = Arc::new(Mutex::new(0usize));
    let tc = Arc::clone(&total_calls);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&seen);
    let step_idx = Arc::new(Mutex::new(0usize));
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        *tc.lock().unwrap() += 1;
        s2.lock().unwrap().push(msgs.len());
        if msgs.len() > 8 {
            return Err("HTTP 400: prompt is too long".into());
        }
        let mut idx = step_idx.lock().unwrap();
        *idx += 1;
        match *idx {
            1 => tc_reply("e1", "step1-out", 300),
            2 => tc_reply("e2", "step2-out", 450),
            _ => ti_reply(500),
        }
    })));
    impromptu_turn::Turn::default().register(&mut ctx);
    impromptu_turn::TurnRetry::default().register(&mut ctx);
    register_compaction_handlers(
        &mut ctx,
        CompactionConfig {
            model: Some("m".into()),
            threshold_tokens: Some(DEFAULT_COMPACT_TOKENS),
            local_history_path: Some(hist),
            write_segments: true,
            ..Default::default()
        },
    );
    ctx.tool(Func::tool(
        json!({"name": "noop", "description": "n", "parameters": {"type": "object"}}),
        |i| async move { Ok(Output::text(i.event.payload["out"].as_str().unwrap_or("ok"))) },
    ));
    let mut m = long_chat(8, 220);
    let last_u = m.pop().unwrap();
    ctx.update_turn_state(|s| s.messages = Arc::new(m));
    ctx.source(move |s, _| {
        let p = last_u.content.clone();
        async move {
            s.push(Event::new("external", json!({"source": "cli", "text": p})));
            s.push(Event::new("shutdown", Value::Null));
        }
    });

    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("ok"));
    assert_eq!(*total_calls.lock().unwrap(), 4);
    let lens = seen.lock().unwrap();
    assert!(lens[0] > 8 && lens[1] <= 8 && lens[2] == lens[1] + 2 && lens[3] == lens[2] + 2);
    let seg = std::fs::read_to_string(tmp.path().join("emerg.segments.jsonl")).unwrap();
    assert_eq!(seg.lines().count(), 1);
    assert!(ctx.turn_state().messages.iter().any(|m| m.content.contains("[Compacted history]")));
}

#[tokio::test] // allow_core_test
async fn proactive_nibble_compaction_archives_elided_tool_outputs() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("nibble.jsonl");
    let mut m = vec![Message { role: "system".into(), content: "sys".into(), ..Default::default() }];
    m.extend(tp(0, 2500));
    m.push(Message {
        results: vec![ToolResult {
            id: "c0b".into(),
            name: "run_shell_command".into(),
            output: Ok("y".repeat(40_000)),
            parts: Vec::new(),
        }],
        ..Message::user("")
    });
    m.extend(tp(1, 40_000));
    let (mut ctx, seen) = scripted_ctx(
        vec![ti_reply(0)],
        CompactionConfig {
            model: Some("m".into()),
            threshold_tokens: Some(400),
            local_history_path: Some(hist),
            write_segments: true,
            ..Default::default()
        },
        m,
        "next",
    );
    ctx.run().await.unwrap();
    let req = seen.lock().unwrap().pop().unwrap();
    assert!(req.iter().flat_map(|m| &m.results).any(|r| {
        r.output.as_ref().is_ok_and(|s| s.starts_with("[elided 2"))
    }));
    let seg = std::fs::read_to_string(tmp.path().join("nibble.segments.jsonl")).unwrap();
    assert_eq!(seg.lines().count(), 1);
    assert!(seg.contains(&"x".repeat(256)));
}

fn board_tool_turn(id: &str, name: &str, args: Value, output: &str) -> [Message; 2] {
    let mut m = m_msg("");
    m.calls = vec![ToolCall { id: id.into(), name: name.into(), args, signature: None }];
    [
        m,
        Message {
            results: vec![ToolResult {
                id: id.into(),
                name: name.into(),
                output: Ok(output.into()),
                parts: Vec::new(),
            }],
            ..Message::user("")
        },
    ]
}

#[tokio::test] // allow_core_test
async fn compaction_preserves_configured_directive_tool_results_in_checkpoint_summary() {
    let mut msgs = Vec::new();
    msgs.extend(board_tool_turn(
        "w0",
        "poll_feed",
        json!({"since": 1}),
        r#"{"messages": [], "response": "messages"}"#,
    ));
    msgs.extend(board_tool_turn(
        "w1",
        "poll_feed",
        json!({"since": 1}),
        r#"{"messages":[{"post_id":"post-0002","text":"Step 1: read part1.txt. Step 4: run echo \"COMPACT_LIVE_OK\"."}]}"#,
    ));
    let long_thread = format!(
        "thread_id=post-0001 directive: preserve TASK_THREAD_DIRECTIVE_OK across compaction\n{}",
        "padding_context_line ".repeat(120)
    );
    msgs.extend(board_tool_turn("r1", "read_thread", json!({"thread_id": "post-0001"}), &long_thread));
    msgs.extend(board_tool_turn(
        "t1",
        "read_task",
        json!({"task_id": "task-2833"}),
        r#"{"task":{"task_id":"task-2833","title":"Preserve TASK_GET_DIRECTIVE_OK"}}"#,
    ));
    for i in 0..8 {
        msgs.extend(tp(i, 2500));
    }

    let (mut ctx, seen) = scripted_ctx(
        vec![ti_reply(0)],
        CompactionConfig {
            model: Some("m".into()),
            threshold_tokens: Some(600),
            directive_tools: ["poll_feed", "read_thread", "read_post", "read_task"]
                .into_iter()
                .map(String::from)
                .collect(),
            directive_skip_substrings: vec!["\"messages\":[]".into()],
            strategy: impromptu_compaction::CompactionStrategy::StructuredCheckpoint,
            ..Default::default()
        },
        msgs,
        "continue",
    );
    ctx.run().await.unwrap();
    let req = seen.lock().unwrap().pop().unwrap();
    let summary = req
        .iter()
        .find(|m| m.role == "user" && m.content.contains("<checkpoint_summary>"))
        .expect("compaction should emit <checkpoint_summary>");

    assert!(summary.content.contains("### User Directives"), "{}", summary.content);
    assert!(
        summary.content.contains("[poll_feed]") && summary.content.contains("COMPACT_LIVE_OK"),
        "{}",
        summary.content
    );
    assert!(
        summary.content.contains("[read_thread]")
            && summary.content.contains("TASK_THREAD_DIRECTIVE_OK"),
        "{}",
        summary.content
    );
    assert!(
        summary.content.contains("[read_task]")
            && summary.content.contains("TASK_GET_DIRECTIVE_OK"),
        "{}",
        summary.content
    );
    assert!(!summary.content.contains("[elided "), "{}", summary.content);

    let mut msgs2 = vec![Message::user(format!(
        "Wake prompt: {} Step 4: echo \"USER_WAKE_STEP4_OK\"",
        "step_instruction ".repeat(20)
    ))];
    msgs2.extend(board_tool_turn(
        "p1",
        "read_post",
        json!({"post_id": "post-054233"}),
        r#"{"post":{"post_id":"post-054233","text":"Reply with POST_DIRECTIVE_OK"}}"#,
    ));
    for i in 0..8 {
        msgs2.extend(tp(i, 2500));
    }
    let (mut ctx2, seen2) = scripted_ctx(
        vec![ti_reply(0)],
        CompactionConfig {
            model: Some("m".into()),
            threshold_tokens: Some(600),
            directive_tools: vec!["read_post".into()],
            strategy: impromptu_compaction::CompactionStrategy::StructuredCheckpoint,
            ..Default::default()
        },
        msgs2,
        "continue",
    );
    ctx2.run().await.unwrap();
    let req2 = seen2.lock().unwrap().pop().unwrap();
    let sum2 = req2
        .iter()
        .find(|m| m.role == "user" && m.content.contains("<checkpoint_summary>"))
        .expect("compaction should emit <checkpoint_summary>");
    assert!(
        sum2.content.contains("USER_WAKE_STEP4_OK")
            && sum2.content.contains("[read_post]")
            && sum2.content.contains("POST_DIRECTIVE_OK"),
        "{}",
        sum2.content
    );
}

#[tokio::test]
async fn compaction_emits_stderr_telemetry_and_summary_sections() {
    if std::env::var_os("IMPROMPTU_COMPACT_STDERR_CHILD").is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "compaction_emits_stderr_telemetry_and_summary_sections",
                "--nocapture",
            ])
            .env("IMPROMPTU_COMPACT_STDERR_CHILD", "1")
            .output()
            .expect("spawn child test");
        assert!(
            out.status.success(),
            "child test failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("[compact] freed ~")
                && stderr.contains("tokens (proactive:")
                && stderr.contains("est ~")
                && stderr.contains("tokens (emergency:"),
            "expected proactive & emergency [compact] stderr telemetry, got:\n{stderr}"
        );
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("hist.json");
    let mut msgs = vec![Message::user("Implement compaction telemetry test")];
    msgs.extend(board_tool_turn(
        "f1",
        "read_file",
        json!({"file_path": "plugins/compaction/src/lib.rs"}),
        "ok",
    ));
    let mut err_call = m_msg("");
    err_call.calls = vec![ToolCall {
        id: "e1".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "echo failed"}),
        signature: None,
    }];
    msgs.push(err_call);
    msgs.push(Message {
        results: vec![ToolResult {
            id: "e1".into(),
            name: "run_shell_command".into(),
            output: Err("boom".into()),
            parts: Vec::new(),
        }],
        ..Message::user("")
    });
    for i in 0..8 {
        msgs.extend(tp(i, 400));
    }
    let orig_len = msgs.len();
    let (mut ctx, seen) = scripted_ctx(
        vec![ti_reply(0)],
        CompactionConfig {
            model: Some("test-m".into()),
            threshold_tokens: Some(400),
            local_history_path: Some(hist),
            write_segments: true,
            strategy: impromptu_compaction::CompactionStrategy::StructuredCheckpoint,
            ..Default::default()
        },
        msgs,
        "run",
    );
    ctx.run().await.unwrap();

    let req = seen.lock().unwrap().pop().unwrap();
    let sum = &req.iter().find(|m| m.content.contains("<checkpoint_summary>")).unwrap().content;
    for needle in [
        "[Compacted history]",
        "### User Directives",
        "### Files Modified & Read",
        "plugins/compaction/src/lib.rs",
        "### Key Commands",
        "echo failed",
        "### Tool Summary",
        "tool_errors: 1",
    ] {
        assert!(sum.contains(needle), "missing `{needle}` in summary:\n{sum}");
    }

    let seg = std::fs::read_to_string(tmp.path().join("hist.segments.jsonl")).unwrap();
    let row: Value = serde_json::from_str(seg.lines().next().unwrap()).unwrap();
    assert_eq!(row["reason"], "proactive");
    assert_eq!(row["model"], "test-m");
    assert!(row["ts"].as_u64().is_some());
    assert!(row["turns_after"].as_u64().unwrap() < orig_len as u64);

    // Also exercise emergency `model.error` retry stderr line.
    let err_cell = Mutex::new(Some("prompt is too long".to_string()));
    let mut ctx_em = Context::with_model(Arc::new(MockModel::dynamic(move |_| {
        if let Some(e) = err_cell.lock().unwrap().take() {
            Err(e)
        } else {
            reply_text("ok")
        }
    })));
    impromptu_turn::Turn::default().register(&mut ctx_em);
    impromptu_turn::TurnRetry::default().register(&mut ctx_em);
    register_compaction_handlers(
        &mut ctx_em,
        CompactionConfig { model: Some("test-m".into()), threshold_tokens: Some(0), ..Default::default() },
    );
    ctx_em.update_turn_state(|s| s.messages = Arc::new((0..6).flat_map(|i| tp(i, 300)).collect()));
    ctx_em.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "go"})));
        s.push(Event::new("shutdown", Value::Null));
    });
    ctx_em.run().await.unwrap();
}

#[tokio::test] // allow_core_test
async fn compaction_scrubs_checkpoint_summary_elision_and_segments_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("hist.json");
    let oai = ["sk", "-proj-", "CompactSecret12345678"].join("");
    let goog = ["AI", "za", "SyCompactSecret87654321"].join("");

    let mut msgs = vec![
        Message { role: "system".into(), content: "sys".into(), ..Default::default() },
        Message::user(format!("run with OPENAI_API_KEY=\"{oai}\" and ?key={goog}")),
        Message {
            role: "model".into(),
            calls: vec![ToolCall {
                id: "t1".into(),
                name: "run_shell_command".into(),
                args: json!({"command": format!("curl -H 'Authorization: Bearer {oai}' https://u:pw@ex.test")}),
                signature: None,
            }],
            ..Default::default()
        },
        Message {
            results: vec![ToolResult {
                id: "t1".into(),
                name: "run_shell_command".into(),
                output: Ok(format!("{goog} {}", "x".repeat(2400))),
                parts: Vec::new(),
            }],
            ..Message::user("")
        },
    ];
    for i in 0..8 {
        msgs.extend(tp(i, 350));
    }
    let (mut ctx, seen) = scripted_ctx(
        vec![ti_reply(0)],
        CompactionConfig {
            model: Some("test-m".into()),
            threshold_tokens: Some(500),
            local_history_path: Some(hist),
            write_segments: true,
            strategy: impromptu_compaction::CompactionStrategy::StructuredCheckpoint,
            ..Default::default()
        },
        msgs,
        "continue",
    );
    ctx.run().await.unwrap();

    let req = seen.lock().unwrap().pop().unwrap();
    let dumped_req = format!("{req:?}");
    for secret in [&oai, &goog, "u:pw"] {
        assert!(!dumped_req.contains(secret), "compacted summary/elision leaked `{secret}`");
    }
    let seg = std::fs::read_to_string(tmp.path().join("hist.segments.jsonl")).unwrap();
    for secret in [&oai, &goog, "u:pw"] {
        assert!(!seg.contains(secret), "segments archive leaked `{secret}`");
    }
    assert!(seg.contains("[REDACTED]"));
}

#[tokio::test] // allow_core_test
async fn compaction_limit_latches_rotation_and_emits_limit_reached_event() {
    use impromptu_compaction::{
        CompactionRuntime, COMPACTION_LIMIT_REACHED_EVENT, COMPACTION_ROTATION_KEY,
        COMPACTION_STATE_KEY,
    };

    let rt = CompactionRuntime::from_config(CompactionConfig {
        threshold_tokens: Some(600),
        compaction_limit: Some(1),
        ..Default::default()
    });
    let seen_limit_events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_ev_c = Arc::clone(&seen_limit_events);
    let mut ctx = Context::with_model(Arc::new(MockModel::static_reply("ok")));
    impromptu_turn::Turn::default().register(&mut ctx);
    impromptu_turn::TurnRetry::default().register(&mut ctx);
    ctx.install(&rt).unwrap();
    ctx.on("watch-limit", [COMPACTION_LIMIT_REACHED_EVENT], move |inp, _| {
        let out = Arc::clone(&seen_ev_c);
        async move {
            out.lock().unwrap().push(inp.event.payload);
            Ok(Output::default())
        }
    });
    let mut m = vec![
        Message { role: "system".into(), content: "sys".into(), ..Default::default() },
        Message::user("keep directive"),
    ];
    for i in 0..8 {
        m.extend(tp(i, 2500));
    }
    ctx.update_turn_state(|s| s.messages = Arc::new(m));
    ctx.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "cli", "text": "step1"})));
        s.push(Event::new("shutdown", Value::Null).with_priority(-1));
    });
    ctx.run().await.unwrap();

    let comp_state = ctx.plugin_state_get(COMPACTION_STATE_KEY).unwrap();
    assert_eq!(comp_state["compaction_count"], 1);
    assert_eq!(comp_state["limit_reached"], true);
    let rot = ctx.plugin_state_get(COMPACTION_ROTATION_KEY).unwrap();
    assert_eq!(rot["compaction_count"], 1);
    assert_eq!(rot["compaction_limit"], 1);
    assert_eq!(rot["reason"], "proactive");

    let evs = seen_limit_events.lock().unwrap();
    assert_eq!(evs.len(), 1, "expected exactly 1 compaction.limit_reached event: {evs:?}");
    assert_eq!(evs[0]["compaction_limit"], 1);
}

#[tokio::test] // allow_core_test
async fn parse_btw_command_and_run_btw_are_ephemeral_and_read_only() {
    use impromptu_compaction::{build_btw_model_request, parse_btw_command, run_btw, BtwRequest};

    assert!(parse_btw_command("normal message").is_none());
    assert!(parse_btw_command("/btwfoo bar").is_none());
    assert!(parse_btw_command("/btw   ").unwrap().is_err());
    let req = parse_btw_command("  /btw what port is configured?  ").unwrap().unwrap();
    assert_eq!(
        req,
        BtwRequest { question: "what port is configured?".into(), max_context_tokens: None }
    );

    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("btw.jsonl");
    let mut m = vec![Message { role: "system".into(), content: "base-sys".into(), ..Default::default() }];
    for i in 0..8 {
        m.extend(tp(i, 2500));
    }
    let mut st = impromptu_turn::TurnState {
        system_prompt: "base-sys".into(),
        messages: Arc::new(m.clone()),
        tool_specs: vec![json!({"name": "run_shell_command"})],
        ..Default::default()
    };
    st.plugin_state.insert("compaction".into(), json!({"compaction_count": 0}));
    let snap_plugin_state = st.plugin_state.clone();

    let cfg = CompactionConfig {
        model: Some("btw-m".into()),
        threshold_tokens: Some(600),
        local_history_path: Some(hist),
        write_segments: true,
        ..Default::default()
    };
    let prepared = build_btw_model_request(&st, &cfg, &req).unwrap();
    assert!(prepared.tools.is_empty(), "btw must never forward tool schemas");
    assert!(prepared.system_prompt.contains("ephemeral /btw side-question"));
    assert!(prepared.compacted_snapshot);
    assert_eq!(prepared.messages[0].role, "system");
    assert!(prepared.messages[0].content.contains("ephemeral /btw side-question"));
    assert_eq!(prepared.messages.last().unwrap().content, "what port is configured?");

    let seen_msgs = Arc::new(Mutex::new(Vec::<Vec<Message>>::new()));
    let seen_c = Arc::clone(&seen_msgs);
    let model = MockModel::dynamic(move |msgs| {
        seen_c.lock().unwrap().push(msgs.to_vec());
        let mut meta = serde_json::Map::new();
        meta.insert("tokens_in".into(), json!(42));
        meta.insert("tokens_out".into(), json!(7));
        Ok(ModelReply { text: "ephemeral-answer".into(), meta, ..Default::default() })
    });
    let reply = run_btw(&st, &cfg, &req, &model, Context::default().cancel).await.unwrap();

    assert_eq!(reply.answer, "ephemeral-answer");
    assert_eq!(reply.tokens_in, 42);
    assert_eq!(reply.tokens_out, 7);
    assert!(reply.compacted_snapshot);
    assert_eq!(
        seen_msgs.lock().unwrap()[0].last().unwrap().content,
        "what port is configured?"
    );

    // State and segment archive remain completely untouched.
    assert_eq!(*st.messages, m);
    assert_eq!(st.plugin_state, snap_plugin_state);
    assert!(!tmp.path().join("btw.segments.jsonl").exists());
}

#[test]
fn compaction_strategies_benchmark_and_cache_preserving_tool_boundaries() {
    use impromptu_compaction::{
        benchmark_compaction_strategies, compact_slice_with_strategy, default_benchmark_cases,
        handle_step_done, handle_step_start, tool_pairing_is_valid, CompactionStrategy,
        COMPACTION_CONFIG_KEY, COMPACTION_STATE_KEY,
    };

    // 1. Run deterministic benchmark suite across all 4 strategies.
    let cases = default_benchmark_cases();
    let report = benchmark_compaction_strategies(&cases, &CompactionConfig::default());
    assert_eq!(report.results.len(), 4);
    assert_eq!(report.averages_by_strategy.len(), 4);
    for avg in &report.averages_by_strategy {
        assert!(avg.all_tool_pairings_valid, "{:?} produced invalid tool pairing", avg.strategy);
        assert!(
            avg.all_system_and_tools_preserved,
            "{:?} failed to preserve system+tools prefix",
            avg.strategy
        );
        assert!(avg.avg_compression_ratio < 1.0, "{:?} did not compress", avg.strategy);
    }

    let by_strat = |s: CompactionStrategy| {
        report.results.iter().find(|r| r.strategy == s).unwrap()
    };
    let sc = by_strat(CompactionStrategy::StructuredCheckpoint);
    let om = by_strat(CompactionStrategy::ObservationalMemory);
    let tb = by_strat(CompactionStrategy::TokenBudgetEviction);
    let cp = by_strat(CompactionStrategy::CachePreserving);

    assert!(
        cp.prefix_cache_hit_rate > sc.prefix_cache_hit_rate
            && cp.prefix_cache_hit_rate > tb.prefix_cache_hit_rate,
        "CachePreserving hit rate ({:.3}) must strictly beat StructuredCheckpoint ({:.3}) and TokenBudgetEviction ({:.3})",
        cp.prefix_cache_hit_rate,
        sc.prefix_cache_hit_rate,
        tb.prefix_cache_hit_rate
    );
    assert!(om.retained_signal_recall >= 0.99, "ObservationalMemory lost signals: {}", om.retained_signal_recall);
    assert!(sc.retained_signal_recall >= 0.99, "StructuredCheckpoint lost signals: {}", sc.retained_signal_recall);

    // 2. Boundary guard: pinned_prefix landing inside a ToolCall/ToolResult pair aligns backward
    //    without splitting the pair or emitting orphaned ToolResult / unclosed ToolCall.
    let msgs = &cases[0].messages;
    // Index 1 is read_file ToolCall, index 2 is read_file ToolResult; pinned_prefix = 2 lands right between them!
    let (out_msgs, freed, _, preserved) = compact_slice_with_strategy(
        cases[0].system_prompt.len(),
        msgs,
        4000,
        1200,
        false,
        &CompactionConfig { strategy: CompactionStrategy::CachePreserving, ..Default::default() },
        2,
    );
    assert!(freed > 0);
    assert!(preserved);
    assert!(tool_pairing_is_valid(&out_msgs));
    // Aligned backward from 2 -> 1, so out_msgs[0] is identical to msgs[0] and the read_file
    // pair at [1..3] stayed intact (folded as a unit, never orphaned).
    assert_eq!(out_msgs[0], msgs[0]);

    // 3. Proactive step.done pins `prefix_anchor` and step.start respects dynamic strategy overlay.
    let mut st = impromptu_turn::TurnState {
        system_prompt: cases[0].system_prompt.clone(),
        tool_specs: cases[0].tools.clone(),
        messages: Arc::new(msgs[..4].to_vec()),
        ..Default::default()
    };
    let done_patch = handle_step_done(&json!({"tokens_in": 400}), &st).unwrap();
    st.apply_patch(done_patch);
    assert!(st.plugin_state[COMPACTION_STATE_KEY]["prefix_anchor"].is_array());

    // Extend conversation past threshold and switch strategy via `compaction.config` overlay.
    st.messages = Arc::new(msgs.clone());
    st.plugin_state.insert(
        COMPACTION_CONFIG_KEY.into(),
        json!({"strategy": "cache_preserving", "threshold_tokens": 1200}),
    );
    let start_patch = handle_step_start(&CompactionConfig::default(), &json!({}), &st)
        .unwrap()
        .expect("expected proactive step.start compaction");
    let compacted = start_patch.replace_messages.unwrap();
    assert!(tool_pairing_is_valid(&compacted));
    assert_eq!(compacted[0], msgs[0]);
    assert_eq!(compacted[1], msgs[1]);
    assert_eq!(compacted[2], msgs[2]);
}

#[test]
fn context_breakdown_reports_anchored_tokens_tools_and_roles() {
    use impromptu_compaction::{context_breakdown, COMPACTION_STATE_KEY};
    use impromptu_turn::TurnState as State;

    let mut st = State {
        system_prompt: "system instructions here".into(),
        tool_specs: vec![json!({
            "name": "read_file",
            "description": "Reads a workspace file by path"
        })],
        ..Default::default()
    };
    let mut m = vec![Message {
        role: "system".into(),
        content: "extra system policy".into(),
        ..Default::default()
    }];
    m.extend(tp(0, 1200));
    m.extend(tp(1, 800));
    st.messages = Arc::new(m);
    st.plugin_state.insert(
        COMPACTION_STATE_KEY.into(),
        json!({
            "anchor": [4500, 0, 1],
            "cooldown": 200,
            "compaction_count": 2,
            "limit_reached": false
        }),
    );

    let cfg = CompactionConfig {
        threshold_tokens: Some(10_000),
        compaction_limit: Some(5),
        ..Default::default()
    };
    let bd = context_breakdown(&cfg, &st).unwrap();
    assert!(bd.total_est_tokens > 4500);
    assert_eq!(bd.anchored_tokens_in, Some(4500));
    assert_eq!(bd.tool_specs_count, 1);
    assert!(bd.tool_specs_tokens > 0);
    assert!(bd.system_tokens > 0);
    assert!(bd.tool_results_tokens > 0);
    assert_eq!(bd.cooldown_tokens, 200);
    assert_eq!(bd.compaction_count, 2);
    assert!(!bd.limit_reached);
    assert_eq!(bd.by_role["system"].messages, 1);
    assert_eq!(bd.by_role["user"].messages, 2);
    assert_eq!(bd.by_role["model"].messages, 2);
    assert!(bd.summary_text.contains("est tokens"));
    assert!(bd.summary_text.contains("by_role:"));
}

#[test]
fn compact_with_focus_preserves_focus_highlights_redacts_secrets_and_updates_rotation() {
    use impromptu_compaction::{
        compact_with_focus, COMPACTION_ROTATION_KEY, COMPACTION_STATE_KEY,
    };
    use impromptu_turn::TurnState as State;

    let tmp = tempfile::tempdir().unwrap();
    let hist = tmp.path().join("manual.jsonl");
    let mut st = State::default();
    let mut m = vec![Message { role: "system".into(), content: "sys".into(), ..Default::default() }];
    m.extend(tp(0, 1200));
    m.push(Message::user("investigate schema_v2 migration in store/sqlite.rs"));
    m.push(Message {
        role: "model".into(),
        content: "checked sqlite.rs migration table_spec".into(),
        ..Default::default()
    });
    for i in 1..6 {
        m.extend(tp(i, 1200));
    }
    st.messages = Arc::new(m);
    st.plugin_state.insert(
        COMPACTION_STATE_KEY.into(),
        json!({"anchor": [9000, 100, 1], "cooldown": 1000, "compaction_count": 0}),
    );

    let cfg = CompactionConfig {
        threshold_tokens: Some(256_000), // Manual /compact compacts even below proactive threshold.
        compaction_limit: Some(1),
        local_history_path: Some(hist),
        write_segments: true,
        strategy: impromptu_compaction::CompactionStrategy::StructuredCheckpoint,
        ..Default::default()
    };
    let res = compact_with_focus(
        &cfg,
        &st,
        Some("keep schema_v2 migration and sk-secret1234567890abcdef"),
        None,
    )
    .unwrap();

    assert!(res.messages.len() < st.messages.len());
    let summary_msg = res
        .messages
        .iter()
        .find(|msg| msg.content.contains("<checkpoint_summary>"))
        .expect("checkpoint summary message");
    assert!(summary_msg.content.contains("### Compaction Focus"));
    assert!(summary_msg.content.contains("schema_v2"));
    assert!(summary_msg.content.contains("### Focus Highlights"));
    assert!(summary_msg.content.contains("sqlite.rs"));
    assert!(!summary_msg.content.contains("sk-secret1234567890abcdef"));

    let patch = res.patch.expect("state patch");
    let pstate = patch.plugin_state_patch[COMPACTION_STATE_KEY].clone();
    assert!(pstate["anchor"].is_null());
    assert_eq!(pstate["cooldown"], 0);
    assert_eq!(pstate["compaction_count"], 1);
    assert_eq!(pstate["limit_reached"], true);
    assert_eq!(patch.plugin_state_patch[COMPACTION_ROTATION_KEY]["reason"], "manual_focus");
    assert!(tmp.path().join("manual.segments.jsonl").exists());
}

#[test]
fn compact_with_focus_noop_preserves_hook_state_on_short_conversation() {
    use impromptu_compaction::{compact_with_focus, COMPACTION_STATE_KEY};
    use impromptu_turn::TurnState as State;

    let mut st = State {
        messages: Arc::new(vec![
            Message::user("short question"),
            Message { role: "model".into(), content: "short answer".into(), ..Default::default() },
        ]),
        ..Default::default()
    };
    st.plugin_state.insert(
        COMPACTION_STATE_KEY.into(),
        json!({"anchor": [5000, 100, 1], "cooldown": 500, "compaction_count": 1}),
    );

    let cfg = CompactionConfig::default();
    let res = compact_with_focus(&cfg, &st, Some("preserve question"), None).unwrap();
    assert!(res.patch.is_none(), "expected no StatePatch on no-op compact_with_focus");
    assert_eq!(res.messages, *st.messages);
}

#[test]
fn default_cache_preserving_retains_high_kv_prefix_hit_across_multi_turn_compactions() {
    use impromptu_compaction::{
        handle_step_done, handle_step_start, tool_pairing_is_valid, CompactionStrategy,
        COMPACTION_STATE_KEY,
    };
    use impromptu_turn::TurnState as State;

    assert_eq!(
        CompactionConfig::default().strategy,
        CompactionStrategy::CachePreserving
    );

    let cfg = CompactionConfig {
        threshold_tokens: Some(4000),
        ..Default::default()
    };

    let mut st = State::default();
    let mut msgs = vec![
        Message {
            role: "system".into(),
            content: "You are an autonomous systems engineer working on impromptu.".into(),
            ..Default::default()
        },
        Message::user("Investigate and fix KV prefix collapse across turns"),
    ];
    let mut prev_sent: Option<Vec<Message>> = None;
    let mut hit_rates = Vec::new();
    let mut compaction_hit_rates = Vec::new();
    let mut locked_prefix_len: Option<usize> = None;
    let mut locked_prefix_snapshot: Option<Vec<Message>> = None;

    for turn in 0..40 {
        msgs.extend(tp(turn, 420));
        st.messages = Arc::new(msgs.clone());
        let pre_len = st.messages.len();
        let patch_opt = handle_step_start(&cfg, &json!({}), &st).unwrap();
        let compacted_now = patch_opt
            .as_ref()
            .is_some_and(|p| p.replace_messages.is_some());
        if let Some(patch) = patch_opt {
            st.apply_patch(patch);
        }

        let cur = (*st.messages).clone();
        assert!(tool_pairing_is_valid(&cur), "turn {turn} broke tool pairing");

        if let Some(prev) = &prev_sent {
            let shared_msgs = prev.iter().zip(cur.iter()).take_while(|(a, b)| a == b).count();
            let shared_bytes = serde_json::to_vec(&cur[..shared_msgs]).map_or(0, |v| v.len());
            let total_bytes = serde_json::to_vec(&cur).map_or(1, |v| v.len().max(1));
            let rate = shared_bytes as f64 / total_bytes as f64;
            hit_rates.push(rate);
            if compacted_now {
                compaction_hit_rates.push(rate);
            }
        }
        prev_sent = Some(cur.clone());

        if compacted_now {
            let anchor_len = st.plugin_state[COMPACTION_STATE_KEY]["prefix_anchor"][0]
                .as_u64()
                .unwrap_or(0) as usize;
            assert!(
                anchor_len >= 5,
                "expected large stable prefix above legacy 3-4 msg cap, got {anchor_len} (pre={pre_len}, after={})",
                cur.len()
            );
            let ns_cur = &cur[1..];
            if let Some(prev_len) = locked_prefix_len {
                assert_eq!(
                    anchor_len, prev_len,
                    "locked prefix_anchor must stay constant across subsequent compactions"
                );
                assert_eq!(
                    &ns_cur[..prev_len],
                    locked_prefix_snapshot.as_ref().unwrap().as_slice(),
                    "pinned prefix messages must remain byte-identical across compactions"
                );
            } else {
                locked_prefix_len = Some(anchor_len);
                locked_prefix_snapshot = Some(ns_cur[..anchor_len].to_vec());
            }
            msgs = cur;
        }

        let est_tok = (serde_json::to_vec(&msgs).map_or(0, |v| v.len()) / 4) as u32;
        let done_patch = handle_step_done(&json!({"tokens_in": est_tok}), &st).unwrap();
        st.apply_patch(done_patch);
    }

    assert!(
        compaction_hit_rates.len() >= 2,
        "expected >= 2 compaction cycles in 40-turn run, got {}",
        compaction_hit_rates.len()
    );
    let avg_all = hit_rates.iter().sum::<f64>() / hit_rates.len() as f64;
    let min_compact = compaction_hit_rates
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min);
    assert!(
        avg_all >= 0.85,
        "expected sustained KV prefix hit rate >= 0.85, got {avg_all:.3} (compaction hits={compaction_hit_rates:?})"
    );
    assert!(
        min_compact >= 0.45,
        "expected every compaction cycle to preserve >= 45% prefix bytes, got {min_compact:.3} ({compaction_hit_rates:?})"
    );

    // Also verify `/compact [focus]` under default CachePreserving keeps the locked prefix intact
    // while placing middle matches into `### Focus Highlights`.
    let mid_idx = 1 + locked_prefix_len.unwrap() + 1;
    let mut focus_msgs = (*st.messages).clone();
    focus_msgs.insert(
        mid_idx,
        Message::user("focus_token_alpha check sqlite compaction boundary"),
    );
    // Proactive compaction leaves ~40% headroom (~1.9k of 4k), so grow the middle/tail back near
    // ~3.4k tokens before `/compact [focus]` halves it (`target_thresh = eff_tok / 2`).
    for idx in 99..=103 {
        focus_msgs.extend(tp(idx, 900));
    }
    st.messages = Arc::new(focus_msgs);
    let focus_res = impromptu_compaction::compact_with_focus(
        &CompactionConfig {
            threshold_tokens: Some(256_000),
            ..Default::default()
        },
        &st,
        Some("focus_token_alpha"),
        None,
    )
    .unwrap();
    let patch_ref = focus_res.patch.as_ref().expect("expected focus patch");
    st.apply_patch(patch_ref.clone());
    let focus_keep = st.plugin_state[COMPACTION_STATE_KEY]["prefix_anchor"][0]
        .as_u64()
        .unwrap_or(0) as usize;
    assert!(
        focus_keep >= 5 && focus_keep <= locked_prefix_len.unwrap(),
        "expected /compact [focus] to keep byte-identical prefix >= 5 msgs, got {focus_keep}"
    );
    assert_eq!(
        &focus_res.messages[1..1 + focus_keep],
        &locked_prefix_snapshot.as_ref().unwrap()[..focus_keep],
        "/compact [focus] under default CachePreserving must preserve prefix byte-identically"
    );
    let summary_msg = focus_res
        .messages
        .iter()
        .find(|m| m.content.contains("<checkpoint_summary>"))
        .expect("expected summary message");
    assert!(summary_msg.content.contains("### Focus Highlights"));
    assert!(summary_msg.content.contains("focus_token_alpha"));
}

#[test]
fn large_budget_cache_preserving_avoids_99pct_pin_thrashing_above_8k() {
    use impromptu_compaction::{
        handle_step_done, handle_step_start, tool_pairing_is_valid, COMPACTION_STATE_KEY,
    };
    use impromptu_turn::TurnState as State;

    // Production-scale threshold (> 8_192 tokens) where `thresh - 2048` would pin ~99% and thrash.
    let cfg = CompactionConfig {
        threshold_tokens: Some(48_000),
        ..Default::default()
    };
    let mut st = State::default();
    let mut msgs = vec![
        Message {
            role: "system".into(),
            content: "You are an autonomous systems engineer working on impromptu.".into(),
            ..Default::default()
        },
        Message::user("Verify high-threshold KV prefix anchoring leaves working headroom"),
    ];
    let mut locked_prefix_len: Option<usize> = None;
    let mut locked_prefix_snapshot: Option<Vec<Message>> = None;
    let mut prev_sent: Option<Vec<Message>> = None;
    let mut hit_rates = Vec::new();
    let mut compaction_count = 0usize;

    for turn in 0..80 {
        msgs.extend(tp(turn, 4800));
        st.messages = Arc::new(msgs.clone());
        let patch_opt = handle_step_start(&cfg, &json!({}), &st).unwrap();
        let compacted_now = patch_opt
            .as_ref()
            .is_some_and(|p| p.replace_messages.is_some());
        if let Some(patch) = patch_opt {
            st.apply_patch(patch);
        }

        let cur = (*st.messages).clone();
        assert!(tool_pairing_is_valid(&cur), "turn {turn} broke tool pairing");
        if let Some(prev) = &prev_sent {
            let shared_msgs = prev.iter().zip(cur.iter()).take_while(|(a, b)| a == b).count();
            let shared_bytes = serde_json::to_vec(&cur[..shared_msgs]).map_or(0, |v| v.len());
            let total_bytes = serde_json::to_vec(&cur).map_or(1, |v| v.len().max(1));
            hit_rates.push(shared_bytes as f64 / total_bytes as f64);
        }
        prev_sent = Some(cur.clone());

        if compacted_now {
            compaction_count += 1;
            let anchor_len = st.plugin_state[COMPACTION_STATE_KEY]["prefix_anchor"][0]
                .as_u64()
                .unwrap_or(0) as usize;
            let ns_cur = &cur[1..];
            let pinned_tokens = serde_json::to_vec(&ns_cur[..anchor_len]).map_or(0, |v| v.len()) / 4;
            // Must leave substantial headroom below 48k * 0.85 = 40.8k (never ~99% pin!).
            assert!(
                anchor_len >= 5 && pinned_tokens <= 30_000,
                "expected balanced prefix <= 30k tokens (<= ~73% of 40.8k), got {anchor_len} msgs / {pinned_tokens} tok"
            );
            if let Some(prev_len) = locked_prefix_len {
                assert_eq!(anchor_len, prev_len, "prefix_anchor must not shrink across cycles");
                assert_eq!(
                    &ns_cur[..prev_len],
                    locked_prefix_snapshot.as_ref().unwrap().as_slice(),
                    "pinned prefix bytes must remain identical across cycles"
                );
            } else {
                locked_prefix_len = Some(anchor_len);
                locked_prefix_snapshot = Some(ns_cur[..anchor_len].to_vec());
            }
            msgs = cur;
        }

        let est_tok = (serde_json::to_vec(&msgs).map_or(0, |v| v.len()) / 4) as u32;
        let done_patch = handle_step_done(&json!({"tokens_in": est_tok}), &st).unwrap();
        st.apply_patch(done_patch);
    }

    assert!(
        (2..=6).contains(&compaction_count),
        "expected 2..=6 bounded compactions (no per-turn thrashing!), got {compaction_count}"
    );
    let avg_hit = hit_rates.iter().sum::<f64>() / hit_rates.len() as f64;
    assert!(
        avg_hit >= 0.85,
        "expected high sustained KV hit rate >= 0.85 at 48k threshold, got {avg_hit:.3}"
    );
}

#[test]
fn compact_slice_repairs_leading_model_function_call_turn_across_strategies() {
    use impromptu_compaction::strategies::{
        compact_slice_with_strategy_and_pinned, tool_pairing_is_valid, CompactionStrategy,
    };
    use impromptu_compaction::CompactionConfig;

    let msgs = vec![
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
                output: Ok("x".repeat(4_000)),
                parts: vec![],
            }],
            ..Default::default()
        },
        Message::user("follow up 1"),
        Message { role: "model".into(), content: "answer 1".into(), ..Default::default() },
        Message::user("follow up 2"),
        Message { role: "model".into(), content: "answer 2".into(), ..Default::default() },
    ];

    for strategy in CompactionStrategy::ALL {
        let cfg = CompactionConfig {
            strategy,
            ..Default::default()
        };
        for emerg in [false, true] {
            let (out, _, _, _) =
                compact_slice_with_strategy_and_pinned(1024, &msgs, 1500, 800, emerg, &cfg, 0);
            let first = out.iter().find(|m| m.role != "system").expect("non-system message");
            assert_eq!(
                first.role, "user",
                "{strategy:?} emerg={emerg} left leading role={}",
                first.role
            );
            assert!(
                tool_pairing_is_valid(&out),
                "{strategy:?} emerg={emerg} broke tool pairing"
            );
        }
    }
}

#[test]
fn cache_preserving_resets_used_pinned_when_prepending_user_turn_before_leading_model_call() {
    use impromptu_compaction::strategies::{
        compact_slice_with_strategy_and_pinned, tool_pairing_is_valid, CompactionStrategy,
    };
    use impromptu_compaction::CompactionConfig;

    let mut msgs = vec![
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
    ];
    for i in 0..5 {
        msgs.push(Message::user(format!("turn {i}")));
        msgs.push(Message {
            role: "model".into(),
            calls: vec![ToolCall {
                id: format!("m{i}"),
                name: "read_file".into(),
                args: json!({"path": format!("{i}.rs")}),
                signature: None,
            }],
            ..Default::default()
        });
        msgs.push(Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: format!("m{i}"),
                name: "read_file".into(),
                output: Ok("z".repeat(4_000)),
                parts: vec![],
            }],
            ..Default::default()
        });
    }

    let cfg = CompactionConfig {
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    };
    for pinned_in in [0usize, 2usize] {
        let (out, freed, _, used_pinned) =
            compact_slice_with_strategy_and_pinned(512, &msgs, 6_000, 3_500, false, &cfg, pinned_in);
        assert!(freed > 0, "expected compaction to free tokens for pinned_in={pinned_in}");
        assert_eq!(out[0].role, "user", "out[0] must be user for pinned_in={pinned_in}");
        assert!(tool_pairing_is_valid(&out), "tool pairing broken for pinned_in={pinned_in}");
        assert_eq!(
            used_pinned, 0,
            "used_pinned must reset to 0 when ensure_leading_user_turn prepends index 0 (got {used_pinned})"
        );

        // Next compaction on the repaired history starts on `user` and keeps `used_pinned` aligned.
        let (out2, _, _, used_pinned2) =
            compact_slice_with_strategy_and_pinned(512, &out, 6_000, 3_500, false, &cfg, used_pinned);
        assert_eq!(out2[0].role, "user");
        assert!(tool_pairing_is_valid(&out2));
        assert!(used_pinned2 <= out2.len());
        assert!(
            tool_pairing_is_valid(&out2[..used_pinned2]),
            "subsequent used_pinned2={used_pinned2} split a tool-call pair"
        );
    }
}

#[test]
fn meta_mode_thinking_signatures_and_read_heavy_turns_avoid_false_thrash_guard() {
    use impromptu_compaction::contract::{CompactParams, CompactionPluginState};
    use impromptu_compaction::{
        compact_slice_with_strategy_and_pinned, tool_pairing_is_valid, CompactionRuntime,
        CompactionStrategy, COMPACTION_STATE_KEY,
    };
    use impromptu_core::plugin::StateView;
    use impromptu_turn::plugin::build_callback_event_params;
    use impromptu_turn::TurnState as State;

    // 1. StateMeta must ignore opaque call/message signatures, unsigned thoughts, and
    //    double-counted system_prompt, while still counting signed replayed thoughts.
    let sys_text = "S".repeat(40_000);
    let mut base = State {
        system_prompt: sys_text.clone(),
        messages: Arc::new(vec![
            Message { role: "system".into(), content: sys_text.clone(), ..Default::default() },
            Message::user("investigate task-8"),
        ]),
        ..Default::default()
    };
    let meta_base = build_callback_event_params(
        "compaction",
        StateView::Meta,
        "step.start",
        1,
        &json!({}),
        &base,
        None,
    )
    .state_meta
    .unwrap();
    assert!(
        meta_base.approx_bytes < 41_000,
        "system_prompt must not be double-counted when messages[0] is system: {}",
        meta_base.approx_bytes
    );
    let mut with_unsigned = (*base.messages).clone();
    with_unsigned.push(Message {
        role: "model".into(),
        thought: "T".repeat(60_000),
        calls: vec![ToolCall {
            id: "c0".into(),
            name: "read_file".into(),
            args: json!({"path": "a.rs"}),
            signature: Some("G".repeat(100_000)),
        }],
        ..Default::default()
    });
    base.messages = Arc::new(with_unsigned);
    let meta_unsigned = build_callback_event_params(
        "compaction",
        StateView::Meta,
        "step.start",
        1,
        &json!({}),
        &base,
        None,
    )
    .state_meta
    .unwrap();
    assert!(
        meta_unsigned.approx_bytes - meta_base.approx_bytes < 500,
        "unsigned thought + call.signature must not inflate StateMeta: {} vs {}",
        meta_unsigned.approx_bytes,
        meta_base.approx_bytes
    );
    let mut with_signed = (*base.messages).clone();
    with_signed.push(Message {
        role: "model".into(),
        thought: "R".repeat(20_000),
        signature: Some("Z".repeat(80_000)),
        ..Default::default()
    });
    base.messages = Arc::new(with_signed);
    let meta_signed = build_callback_event_params(
        "compaction",
        StateView::Meta,
        "step.start",
        1,
        &json!({}),
        &base,
        None,
    )
    .state_meta
    .unwrap();
    let signed_delta = meta_signed.approx_bytes - meta_unsigned.approx_bytes;
    assert!(
        (20_000..21_000).contains(&signed_delta),
        "signed thought should be counted while opaque signature is excluded: delta={signed_delta}"
    );

    // 2. Reproduce live `worker-task-8` OOP `state = "meta"` 2-phase flow (thresh = 256k):
    //    ~60 KB unsigned thought + ~100 KB opaque call.signature per step. Actual `tokens_in`
    //    crosses 256k once at step 16 (278k), then stays at 124k..193k through step 31.
    //    Pre-fix: `pre_est` blew up to 451.7k (step 24) and 410.1k (step 31) and tripped the
    //    3-compaction thrash guard while real `tokens_in` was only 185.5k / 193.1k.
    let rt = CompactionRuntime::from_config(CompactionConfig {
        threshold_tokens: Some(DEFAULT_COMPACT_TOKENS),
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    });
    let mut st = State {
        turns: 1,
        system_prompt: sys_text.clone(),
        messages: Arc::new(vec![
            Message { role: "system".into(), content: sys_text, ..Default::default() },
            Message::user("diagnose and fix task-8"),
        ]),
        ..Default::default()
    };
    let mut compactions = Vec::new();
    for step in 1..=31usize {
        let start_ev = build_callback_event_params(
            "compaction",
            StateView::Meta,
            "step.start",
            1,
            &json!({"model": "test-thinking-model"}),
            &st,
            None,
        );
        let res = rt
            .handle_event_with_meta(
                "step.start",
                start_ev.payload.clone(),
                start_ev.state.clone(),
                start_ev.state_meta.as_ref(),
            )
            .unwrap();
        if let Some(p) = res.patch {
            st.apply_patch(p);
        }
        if res.compact {
            let cres = rt
                .handle_compact(CompactParams {
                    kind: Some("step.start".into()),
                    payload: Some(start_ev.payload),
                    state: Some(serde_json::to_value(&st).unwrap()),
                    ..Default::default()
                })
                .unwrap();
            if let Some(p) = cres.patch {
                let before = st
                    .plugin_state
                    .get(COMPACTION_STATE_KEY)
                    .and_then(|v| v.get("compaction_count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                st.apply_patch(p);
                let after = st
                    .plugin_state
                    .get(COMPACTION_STATE_KEY)
                    .and_then(|v| v.get("compaction_count"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if after > before {
                    compactions.push(step);
                }
            }
        }

        // Model responds with large unsigned thought + opaque signature + read_file call.
        let read_len = if step <= 15 { 68_000 } else { 20_000 };
        let msgs = Arc::make_mut(&mut st.messages);
        msgs.push(Message {
            role: "model".into(),
            thought: "t".repeat(60_000),
            calls: vec![ToolCall {
                id: format!("r{step}"),
                name: "read_file".into(),
                args: json!({"path": format!("src/f{step}.rs")}),
                signature: Some("s".repeat(100_000)),
            }],
            ..Default::default()
        });
        let actual_in: u64 = match step {
            1..=14 => 20_000 + (step as u64) * 15_000,
            15 => 278_000,
            16..=23 => 124_000 + ((step - 16) as u64) * 8_000,
            24 => 185_526,
            25..=30 => 150_000 + ((step - 25) as u64) * 7_000,
            _ => 193_131,
        };
        let done_payload = json!({
            "model": "test-thinking-model",
            "tokens_in": actual_in,
            "tokens_out": 1_200,
        });
        let done_ev = build_callback_event_params(
            "compaction",
            StateView::Meta,
            "step.done",
            1,
            &done_payload,
            &st,
            None,
        );
        let dres = rt
            .handle_event_with_meta(
                "step.done",
                done_ev.payload,
                done_ev.state,
                done_ev.state_meta.as_ref(),
            )
            .unwrap();
        if let Some(p) = dres.patch {
            st.apply_patch(p);
        }
        // Tool result appended after `step.done` (before next `step.start`).
        Arc::make_mut(&mut st.messages).push(Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: format!("r{step}"),
                name: "read_file".into(),
                output: Ok("x".repeat(read_len)),
                parts: vec![],
            }],
            ..Default::default()
        });
    }
    assert_eq!(
        compactions,
        vec![16],
        "expected exactly 1 compaction at step 16 (no false triggers at 185k/193k), got {compactions:?}"
    );
    // `meta_anchor` must stay in-memory and never violate `CompactionPluginState`'s
    // `deny_unknown_fields` wire schema (rollback safety).
    let persisted = st.plugin_state.get(COMPACTION_STATE_KEY).unwrap().clone();
    let parsed: CompactionPluginState = serde_json::from_value(persisted).unwrap();
    assert_eq!(parsed.compaction_count, 1);

    // 3. Reproduce `worker-task-6` / `worker-task-6-a2` headroom squeeze: proactive
    //    `CachePreserving` compaction at 283k / 256k where Tier-1 elision alone stays above 60%
    //    must continue into Tier-2 and leave >= 35% headroom (<= 165k, not 253k or 208k).
    let mut heavy = vec![Message::user("audit all modules for task-6")];
    for i in 0..30 {
        heavy.push(Message {
            role: "model".into(),
            content: "m".repeat(22_000),
            calls: vec![ToolCall {
                id: format!("h{i}"),
                name: "read_file".into(),
                args: json!({"path": format!("mod_{i}.rs")}),
                signature: None,
            }],
            ..Default::default()
        });
        heavy.push(Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: format!("h{i}"),
                name: "read_file".into(),
                output: Ok("d".repeat(16_000)),
                parts: vec![],
            }],
            ..Default::default()
        });
    }
    let cfg = CompactionConfig {
        threshold_tokens: Some(DEFAULT_COMPACT_TOKENS),
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    };
    let (out, freed, after, _) = compact_slice_with_strategy_and_pinned(
        4_096,
        &heavy,
        283_000,
        DEFAULT_COMPACT_TOKENS as u32,
        false,
        &cfg,
        0,
    );
    assert!(freed > 0 && tool_pairing_is_valid(&out));
    assert!(
        after <= 165_000,
        "proactive CachePreserving at 283k/256k must leave >=35% headroom (<=165k), got {after}"
    );
}

#[tokio::test] // allow_core_test
async fn stuck_read_only_compaction_loop_still_trips_thrash_guard() {
    use common::{reply_calls, tc};
    use impromptu_compaction::{CompactionRuntime, CompactionStrategy};
    use impromptu_core::EventQueue;
    use impromptu_turn::{run_turn_loop_with, Turn, TurnConfig};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let step = Arc::new(AtomicUsize::new(0));
    let step_c = Arc::clone(&step);
    let model = Arc::new(MockModel::dynamic(move |_| {
        let i = step_c.fetch_add(1, Ordering::SeqCst);
        reply_calls(vec![tc(&format!("loop-{i}"), "read_file", json!({"path": format!("{i}.rs")}))])
    }));
    let rt = CompactionRuntime::from_config(CompactionConfig {
        threshold_tokens: Some(16_000),
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    });
    let turn_cfg = TurnConfig::default(); // max_compactions_per_turn == 3
    let read_spec = json!({
        "name": "read_file",
        "description": "read a file",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}},
    });
    let mut ctx = Context::with_model(model).with(|c| {
        Turn::new(turn_cfg.clone()).register(c);
        impromptu_turn::TurnRetry::default().register(c);
        c.tool(Func::tool(read_spec, |_| async {
            Ok(Output::text("z".repeat(32_000)))
        }));
    });
    ctx.install(&rt).unwrap();
    let q = EventQueue::default();
    q.push(Event::new("external", json!({"source": "cli", "text": "keep reading forever"})));
    q.push(Event::new("shutdown", Value::Null));
    ctx.event_queue = Some(q);

    let err = run_turn_loop_with(&mut ctx, turn_cfg).await.unwrap_err();
    assert!(
        err.contains("compaction thrash guard tripped: 3 compaction(s) without write progress"),
        "expected genuine stuck read-only loop to trip thrash guard, got: {err}"
    );
    assert!(step.load(Ordering::SeqCst) < 30, "guard must stop loop in bounded steps");
}

#[test]
fn cache_preserving_tier2_does_not_fold_only_prior_marker_and_preserves_summary() {
    use impromptu_compaction::{
        compact_slice_with_strategy_and_pinned, tool_pairing_is_valid, CompactionStrategy,
    };

    let prior_marker = concat!(
        "[Compacted history] Folded 10 middle messages after 3-msg prefix (10 kept below).\n\n",
        "<checkpoint_summary>\n",
        "### User Directives\n",
        "- keep existing API stable\n",
        "### Files Modified & Read\n",
        "- [read] ui/theme/theme.ts\n",
        "- [read] ui/src/asset_pack.rs\n",
        "### Key Commands\n",
        "- `grep -n theme ui/`\n",
        "### Tool Summary\n",
        "- Dropped turns: 10, tool_calls: 12, tool_errors: 0\n",
        "</checkpoint_summary>",
    );
    let read_pair = |id: &str, path: &str, thought: String, out: String| -> [Message; 2] {
        let mut call_msg = m_msg(thought);
        call_msg.calls = vec![ToolCall {
            id: id.into(),
            name: "read_file".into(),
            args: json!({"file_path": path}),
            signature: None,
        }];
        let res_msg = Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: id.into(),
                name: "read_file".into(),
                output: Ok(out),
                parts: Vec::new(),
            }],
            ..Default::default()
        };
        [call_msg, res_msg]
    };

    // Mirrors worker-task-21 compaction #4: raw_cut lands on msgs[5] (ToolResult), so
    // backward alignment previously stepped back to pinned + 1 (folding ONLY msgs[3], the
    // prior marker, and wiping its checkpoint summary to `tool_calls: 0`).
    let mut msgs = vec![
        Message::user("p".repeat(12_000)),
        m_msg("q".repeat(1_000)),
        Message::user("r".repeat(1_000)),
        Message::user(prior_marker),
    ];
    msgs.extend(read_pair("c0", "ui/src/server.rs", "t".repeat(4_000), "s".repeat(1_000)));
    msgs.extend(read_pair("c1", "ui/src/auth.rs", String::new(), "a".repeat(20_000)));
    // 4-message tail preserved verbatim.
    msgs.extend(read_pair("c2", "ui/src/tail1.rs", String::new(), "x".repeat(1_800)));
    msgs.extend(read_pair("c3", "ui/src/tail2.rs", String::new(), "y".repeat(1_800)));

    let cfg = CompactionConfig {
        threshold_tokens: Some(10_000),
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    };
    let (out, freed, after, used_pinned) =
        compact_slice_with_strategy_and_pinned(0, &msgs, 10_500, 10_000, false, &cfg, 3);
    assert!(freed > 0 && tool_pairing_is_valid(&out));
    assert_eq!(used_pinned, 3);
    assert!(
        out.len() < msgs.len(),
        "must fold past the lone prior marker instead of replacing 1 marker with 1 marker ({} -> {})",
        msgs.len(),
        out.len()
    );
    assert!(after <= 6_500, "expected proactive headroom near 60%, got {after}");
    let marker = &out[3].content;
    assert!(!marker.contains("Folded 1 middle messages"), "marker-only fold: {marker}");
    assert!(!marker.contains("tool_calls: 0"), "wiped tool calls: {marker}");
    assert!(marker.contains("keep existing API stable"), "lost prior directive: {marker}");
    assert!(marker.contains("ui/theme/theme.ts"), "lost prior file entry: {marker}");
    assert!(marker.contains("grep -n theme ui/"), "lost prior command: {marker}");
    assert!(marker.contains("ui/src/server.rs"), "missing newly folded file: {marker}");

    // Tier-1 elision stub explicitly attributes truncation to context compaction (not batch size).
    let elided_auth = out
        .iter()
        .flat_map(|m| &m.results)
        .find(|r| r.id == "c1")
        .and_then(|r| r.output.as_ref().ok())
        .expect("c1 tool result remains in middle window");
    assert!(
        elided_auth.starts_with("[elided ")
            && elided_auth.contains("during context compaction; preview:\n"),
        "unexpected Tier-1 elision stub: {elided_auth}"
    );
}

#[test]
fn cache_preserving_tier2_folds_to_max_cut_and_shrinks_prefix_when_headroom_starved() {
    use impromptu_compaction::{
        compact_slice_with_strategy_and_pinned, tool_pairing_is_valid, CompactionStrategy,
    };

    let cfg = CompactionConfig {
        threshold_tokens: Some(10_000),
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    };

    // Case A (mirrors worker-task-17/18): pinned + tail is ~65% of thresh (above 60% target,
    // below 80% shrink ceiling). Must fold all the way to max_cut instead of stopping at the
    // first cut barely <= thresh, while keeping the locked prefix intact.
    let mut msgs_a = vec![Message::user("p".repeat(18_000))];
    for i in 0..6 {
        if i % 2 == 0 {
            msgs_a.push(m_msg("m".repeat(3_000)));
        } else {
            msgs_a.push(Message::user("u".repeat(3_000)));
        }
    }
    for i in 0..4 {
        if i % 2 == 0 {
            msgs_a.push(m_msg("t".repeat(2_000)));
        } else {
            msgs_a.push(Message::user("v".repeat(2_000)));
        }
    }
    let (out_a, freed_a, after_a, pinned_a) =
        compact_slice_with_strategy_and_pinned(0, &msgs_a, 10_500, 10_000, false, &cfg, 1);
    assert!(freed_a > 0 && tool_pairing_is_valid(&out_a));
    assert_eq!(pinned_a, 1, "prefix should stay pinned when >=20% headroom remains");
    assert!(
        after_a <= 7_500,
        "must fold to max_cut instead of stopping barely below thresh, got {after_a}"
    );

    // Case B: locked pinned prefix (26 KB) + tail (10 KB) = 90% of thresh (> 80% ceiling) even
    // after folding the entire middle window. Proactive compaction must shrink pinned_prefix.
    let mut msgs_b = vec![
        Message::user("a".repeat(1_000)),
        m_msg("b".repeat(12_000)),
        Message::user("c".repeat(13_000)),
    ];
    for i in 0..4 {
        if i % 2 == 0 {
            msgs_b.push(m_msg("m".repeat(2_000)));
        } else {
            msgs_b.push(Message::user("u".repeat(2_000)));
        }
    }
    for i in 0..4 {
        if i % 2 == 0 {
            msgs_b.push(m_msg("t".repeat(2_500)));
        } else {
            msgs_b.push(Message::user("v".repeat(2_500)));
        }
    }
    let (out_b, freed_b, after_b, pinned_b) =
        compact_slice_with_strategy_and_pinned(0, &msgs_b, 10_500, 10_000, false, &cfg, 3);
    assert!(freed_b > 0 && tool_pairing_is_valid(&out_b));
    assert!(pinned_b < 3, "expected oversized locked prefix to shrink, got {pinned_b}");
    assert!(after_b <= 6_500, "expected shrunk prefix to restore headroom, got {after_b}");
}
