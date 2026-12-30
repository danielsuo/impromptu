//! Behavioral tests for `compaction` (`step.start` / `step.done` proactive compaction +
//! `model.error` retry + `StatePatch`).

use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
#[path = "../../../packages/turn/tests/common/mod.rs"]
mod common;
mod turn_bridge;

use common::{reply_text, MockModel};
use impromptu_compaction::{
    handle_model_error, handle_step_done, handle_step_start, CompactionConfig,
    DEFAULT_COMPACT_TOKENS,
};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_core::agent::{Message, ToolCall, ToolResult};
use impromptu_turn::ModelReply;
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
fn to_comp_state(st: &impromptu_turn::TurnState) -> impromptu_compaction::TurnState {
    serde_json::from_value(serde_json::to_value(st).unwrap()).unwrap()
}
fn to_turn_state(st: &impromptu_compaction::TurnState) -> impromptu_turn::TurnState {
    serde_json::from_value(serde_json::to_value(st).unwrap()).unwrap()
}
fn to_turn_msgs(msgs: &[Message]) -> Vec<impromptu_turn::Message> {
    serde_json::from_value(serde_json::to_value(msgs).unwrap()).unwrap()
}
fn to_comp_msgs(msgs: &[impromptu_turn::Message]) -> Vec<Message> {
    serde_json::from_value(serde_json::to_value(msgs).unwrap()).unwrap()
}
fn to_turn_patch(p: impromptu_compaction::StatePatch) -> impromptu_turn::StatePatch {
    serde_json::from_value(serde_json::to_value(p).unwrap()).unwrap()
}
fn register_compaction_handlers(ctx: &mut Context, cfg: CompactionConfig) {
    let cfg = Arc::new(cfg);
    let c1 = Arc::clone(&cfg);
    ctx.on("compaction", ["step.start"], move |inp, _st| {
        let cfg = Arc::clone(&c1);
        async move {
            Ok(match handle_step_start(&cfg, &inp.event.payload, &to_comp_state(&inp.turn_state()))? { Some(p) => Output::default().with_patch(to_turn_patch(p)), None => Output::default() })
        }
    });
    ctx.on("compaction", ["step.done"], move |inp, _st| async move {
        Ok(match handle_step_done(&inp.event.payload, &to_comp_state(&inp.turn_state())) { Some(p) => Output::default().with_patch(to_turn_patch(p)), None => Output::default() })
    });
    ctx.on("compaction", ["model.error"], move |inp, _st| {
        let cfg = Arc::clone(&cfg);
        async move {
            let (patch, retry) = handle_model_error(&cfg, &inp.event.payload, &to_comp_state(&inp.turn_state()))?;
            let o = Output::default().with_retry(retry);
            Ok(match patch { Some(p) => o.with_patch(to_turn_patch(p)), None => o })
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
        s2.lock().unwrap().push(to_comp_msgs(m));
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
    ctx.update_turn_state(|s| s.messages = Arc::new(to_turn_msgs(&msgs)));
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
    ctx.update_turn_state(|s| s.messages = Arc::new(to_turn_msgs(&m)));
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
    parent.update_turn_state(|s| s.messages = Arc::new(to_turn_msgs(&long_chat(14, 160))));
    let mut child = parent.fork();
    child.set_turn_state(Default::default());
    let mut deep_child = parent.fork();
    deep_child.update_turn_state(|s| { s.plugin_state.clear(); s.messages = Arc::new(to_turn_msgs(&long_chat(14, 160))); });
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
    ctx.update_turn_state(|s| s.messages = Arc::new(to_turn_msgs(&m)));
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
        json!({"file_path": "packages/compaction/src/lib.rs"}),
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
        "packages/compaction/src/lib.rs",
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
    ctx_em.update_turn_state(|s| s.messages = Arc::new(to_turn_msgs(&(0..6).flat_map(|i| tp(i, 300)).collect::<Vec<_>>())));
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
    turn_bridge::install_compaction(&mut ctx, &rt);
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
    ctx.update_turn_state(|s| s.messages = Arc::new(to_turn_msgs(&m)));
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
    let mut st = impromptu_compaction::TurnState {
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
    use impromptu_compaction::TurnState as State;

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
    use impromptu_compaction::TurnState as State;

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
    use impromptu_compaction::TurnState as State;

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
    use impromptu_compaction::TurnState as State;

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

    for turn in 0..55 {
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
        "expected >= 2 compaction cycles in 55-turn run, got {}",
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
    use impromptu_compaction::TurnState as State;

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
    use impromptu_compaction::TurnState as State;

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
        &to_turn_state(&base),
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
        &to_turn_state(&base),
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
        &to_turn_state(&base),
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
        threshold_tokens: Some(256_000),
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
            &to_turn_state(&st),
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
            &to_turn_state(&st),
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
        threshold_tokens: Some(256_000),
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    };
    let (out, freed, after, _) = compact_slice_with_strategy_and_pinned(
        4_096,
        &heavy,
        283_000,
        256_000,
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
    turn_bridge::install_compaction(&mut ctx, &rt);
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
        "- [read] clients/web/theme/theme.ts\n",
        "- [read] clients/web/src/asset_pack.rs\n",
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

    // Mirrors worker-task-21 compaction #4 (sized for the 40% proactive target / 12.5%
    // post-prefix cap): raw_cut lands on msgs[5] (ToolResult), so backward alignment previously
    // stepped back to pinned + 1 (folding ONLY msgs[3], the prior marker, and wiping its
    // checkpoint summary to `tool_calls: 0`).
    let mut msgs = vec![
        Message::user("p".repeat(7_500)),
        m_msg("q".repeat(1_000)),
        Message::user("r".repeat(1_000)),
        Message::user(prior_marker),
    ];
    msgs.extend(read_pair("c0", "clients/web/src/server.rs", "t".repeat(4_000), "s".repeat(500)));
    msgs.extend(read_pair("c1", "clients/web/src/auth.rs", String::new(), "a".repeat(28_000)));
    // 4-message tail preserved verbatim.
    msgs.extend(read_pair("c2", "clients/web/src/tail1.rs", String::new(), "x".repeat(300)));
    msgs.extend(read_pair("c3", "clients/web/src/tail2.rs", String::new(), "y".repeat(300)));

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
    assert!(after <= 4_500, "expected proactive headroom near 40%, got {after}");
    let marker = &out[3].content;
    assert!(!marker.contains("Folded 1 middle messages"), "marker-only fold: {marker}");
    assert!(!marker.contains("tool_calls: 0"), "wiped tool calls: {marker}");
    assert!(marker.contains("keep existing API stable"), "lost prior directive: {marker}");
    assert!(marker.contains("clients/web/theme/theme.ts"), "lost prior file entry: {marker}");
    assert!(marker.contains("grep -n theme ui/"), "lost prior command: {marker}");
    assert!(marker.contains("clients/web/src/server.rs"), "missing newly folded file: {marker}");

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

#[test]
fn multi_hundred_turn_lead_trunk_is_append_only_with_wide_hysteresis_and_high_cache_hit() {
    use impromptu_compaction::{
        handle_step_done, handle_step_start_for_role, tool_pairing_is_valid, COMPACTION_STATE_KEY,
    };
    use impromptu_compaction::TurnState as State;
    use std::collections::BTreeMap;

    // Simulate a standing `lead` trunk with ~20k-token fixed system+tools floor and 512k
    // role threshold across 300 realistic turns (~2.2k tokens appended per turn => ~660k total).
    let sys_content = format!("Role: lead.\n{}", "S".repeat(40_000));
    let tool_specs = vec![json!({
        "name": "node_get",
        "description": "T".repeat(40_000),
        "parameters": {"type": "object", "properties": {"id": {"type": "string"}}}
    })];
    let tools_bytes = serde_json::to_vec(&tool_specs).unwrap().len();
    let cfg = CompactionConfig {
        role_thresholds: BTreeMap::from([("lead".to_string(), 512_000)]),
        ..Default::default()
    };

    let mut st = State {
        system_prompt: sys_content.clone(),
        tool_specs: tool_specs.clone(),
        ..Default::default()
    };
    let mut msgs = vec![
        Message { role: "system".into(), content: sys_content.clone(), ..Default::default() },
        Message::user("Initial standing lead bootstrap"),
    ];
    let mut prev_sent: Option<Vec<Message>> = None;
    let mut prev_tools = tool_specs.clone();
    let mut compaction_turns = Vec::new();
    let mut total_in_bytes: u128 = 0;
    let mut total_cached_bytes: u128 = 0;
    let mut locked_prefix: Option<Vec<Message>> = None;

    for turn in 0..300usize {
        msgs.push(Message::user(format!("wake {turn}: {}", "w".repeat(1_200))));
        msgs.extend(tp(turn, 6_000));
        st.messages = Arc::new(msgs.clone());
        st.turns = (turn + 1) as u64;

        let patch_opt = handle_step_start_for_role(&cfg, &json!({}), &st, Some("lead")).unwrap();
        let compacted = patch_opt.as_ref().is_some_and(|p| p.replace_messages.is_some());
        if let Some(patch) = patch_opt {
            st.apply_patch(patch);
        }
        let cur = (*st.messages).clone();
        assert!(tool_pairing_is_valid(&cur), "turn {turn} broke tool pairing");
        assert_eq!(st.tool_specs, prev_tools, "tool_specs mutated on turn {turn}");
        assert_eq!(cur[0].content, sys_content, "system prompt mutated on turn {turn}");

        let cur_bytes: usize =
            tools_bytes + cur.iter().map(|m| serde_json::to_vec(m).unwrap().len()).sum::<usize>();
        if let Some(prev) = &prev_sent {
            let shared_msgs = prev.iter().zip(cur.iter()).take_while(|(a, b)| a == b).count();
            if !compacted {
                assert_eq!(
                    shared_msgs,
                    prev.len(),
                    "non-compaction turn {turn} mutated historical prefix at index {shared_msgs}"
                );
            }
            let shared_bytes: usize = tools_bytes
                + cur[..shared_msgs]
                    .iter()
                    .map(|m| serde_json::to_vec(m).unwrap().len())
                    .sum::<usize>();
            total_in_bytes += cur_bytes as u128;
            total_cached_bytes += shared_bytes as u128;
        }
        prev_sent = Some(cur.clone());
        prev_tools = st.tool_specs.clone();

        if compacted {
            compaction_turns.push(turn);
            let after_tok = cur_bytes / 4;
            assert!(
                after_tok <= 230_000,
                "expected deep ~40% drop below 512k on turn {turn}, got ~{after_tok} tok"
            );
            let anchor_len = st.plugin_state[COMPACTION_STATE_KEY]["prefix_anchor"][0]
                .as_u64()
                .unwrap_or(0) as usize;
            assert!(anchor_len >= 5, "expected preserved prefix, got {anchor_len}");
            let snap = cur[1..1 + anchor_len].to_vec();
            if let Some(ref prev_snap) = locked_prefix {
                assert_eq!(&snap, prev_snap, "pinned prefix mutated across compactions");
            } else {
                locked_prefix = Some(snap);
            }
        }

        // Append assistant reply before `step.done` (matching turn engine semantics).
        let tokens_in = (cur_bytes / 4) as u64;
        msgs = cur;
        msgs.push(m_msg(format!("ack {turn}: {}", "r".repeat(600))));
        st.messages = Arc::new(msgs.clone());
        if let Some(dp) = handle_step_done(&json!({"tokens_in": tokens_in}), &st) {
            st.apply_patch(dp);
        }
    }

    assert_eq!(
        compaction_turns.len(),
        1,
        "expected exactly 1 rare compaction across 300 turns, got {compaction_turns:?}"
    );
    assert!(
        compaction_turns[0] >= 180,
        "expected >= 180 append-only turns before first compaction, got {compaction_turns:?}"
    );
    let hit_rate = total_cached_bytes as f64 / total_in_bytes as f64;
    assert!(
        hit_rate >= 0.97,
        "expected >= 97% byte-level prefix cache hit rate on lead trunk, got {:.4}",
        hit_rate
    );
}

#[test]
fn wide_hysteresis_prevents_190k_215k_oscillation_and_bounds_small_pinned_suffix() {
    use impromptu_compaction::{
        compact_slice_with_strategy_and_pinned, handle_step_done, handle_step_start,
        tool_pairing_is_valid, CompactionStrategy, COMPACTION_STATE_KEY,
    };
    use impromptu_compaction::TurnState as State;

    // 1. All four strategies must drop deeply (~40% of 200k) instead of trimming 215k -> 189k.
    for strategy in CompactionStrategy::ALL {
        let cfg = CompactionConfig {
            threshold_tokens: Some(200_000),
            strategy,
            ..Default::default()
        };
        let mut msgs = vec![
            Message { role: "system".into(), content: "S".repeat(32_000), ..Default::default() },
            Message::user("start"),
        ];
        // ~188k of non-elidable conversation turns + 8k sys + 12k tools = ~208k > 200k.
        for i in 0..94 {
            msgs.push(m_msg(format!("m{i} {}", "a".repeat(4_000))));
            msgs.push(Message::user(format!("u{i} {}", "b".repeat(4_000))));
        }
        let mut st = State {
            tool_specs: vec![json!({"name": "t", "description": "D".repeat(48_000)})],
            messages: Arc::new(msgs),
            ..Default::default()
        };
        let p = handle_step_start(&cfg, &json!({}), &st)
            .unwrap()
            .expect("expected compaction above 200k");
        assert!(p.replace_messages.is_some(), "{strategy:?} must compact");
        st.apply_patch(p);
        let after_tok = (48_000 + serde_json::to_vec(&*st.messages).unwrap().len()) / 4;
        assert!(
            after_tok <= 90_000,
            "{strategy:?} left narrow hysteresis: {after_tok} tok (expected <= 90k for 200k thresh)"
        );
        assert!(tool_pairing_is_valid(&st.messages));

        // Adding another ~26k tokens (mirroring 189k -> 215k) must stay strictly append-only.
        let mut next_msgs = (*st.messages).clone();
        next_msgs.push(m_msg("reply"));
        st.messages = Arc::new(next_msgs.clone());
        if let Some(dp) = handle_step_done(&json!({"tokens_in": after_tok}), &st) {
            st.apply_patch(dp);
        }
        if strategy != CompactionStrategy::CachePreserving {
            // `handle_step_done` must NOT re-lock a 4-msg prefix after a marker-at-0 compaction.
            assert!(
                st.plugin_state[COMPACTION_STATE_KEY]["prefix_anchor"].is_null(),
                "{strategy:?} must not re-lock prefix_anchor after compaction_count > 0"
            );
        }
        for i in 0..13 {
            next_msgs.push(Message::user(format!("f{i} {}", "c".repeat(4_000))));
            next_msgs.push(m_msg(format!("g{i} {}", "d".repeat(4_000))));
        }
        st.messages = Arc::new(next_msgs);
        let p2 = handle_step_start(&cfg, &json!({}), &st).unwrap();
        assert!(
            p2.as_ref().is_none_or(|sp| sp.replace_messages.is_none()),
            "{strategy:?} re-compacted immediately after +26k tokens"
        );
    }

    // 2. When `pinned_prefix` is already small (e.g. 5 msgs / ~5k tok on a 200k threshold),
    // CachePreserving caps the uncached post-prefix span to ~thresh/8 (25k) instead of leaving
    // 100k+ uncached messages behind the middle marker.
    let cfg = CompactionConfig { threshold_tokens: Some(200_000), ..Default::default() };
    let mut small_pin_msgs = vec![Message::user("root")];
    for i in 0..100 {
        small_pin_msgs.push(m_msg(format!("m{i} {}", "a".repeat(4_000))));
        small_pin_msgs.push(Message::user(format!("u{i} {}", "b".repeat(4_000))));
    }
    let (out, freed, after, used_pinned) = compact_slice_with_strategy_and_pinned(
        40_000,
        &small_pin_msgs,
        215_000,
        200_000,
        false,
        &cfg,
        5,
    );
    assert!(freed > 0 && tool_pairing_is_valid(&out));
    assert_eq!(used_pinned, 5);
    assert_eq!(&out[..5], &small_pin_msgs[..5]);
    assert!(
        after <= 45_000,
        "expected small-pinned compaction to cap uncached post-prefix span, got {after}"
    );
}

#[test]
fn oversized_tail_tool_output_elides_without_collapsing_prefix_or_breaking_pairing() {
    use impromptu_compaction::{
        compact_slice_with_strategy_and_pinned, handle_model_error, tool_pairing_is_valid,
    };
    use impromptu_compaction::TurnState as State;

    let cfg = CompactionConfig { threshold_tokens: Some(200_000), ..Default::default() };
    // Build a 10-msg (~60k tok) locked prefix, a ~100k middle, and a 4-msg tail containing two
    // 280 KB (~70k tok) tool outputs (one already seen, one trailing unseen).
    let mut msgs = vec![Message::user("root")];
    for i in 0..9 {
        if i % 2 == 0 {
            msgs.push(m_msg("p".repeat(26_000)));
        } else {
            msgs.push(Message::user("q".repeat(26_000)));
        }
    }
    for i in 0..20 {
        msgs.push(Message::user(format!("mid{i} {}", "m".repeat(10_000))));
        msgs.push(m_msg(format!("ans{i} {}", "n".repeat(10_000))));
    }
    msgs.extend(tp(100, 280_000)); // already-seen oversized tail output
    msgs.extend(tp(101, 280_000)); // trailing unseen tail output
    let prefix_snap = msgs[..10].to_vec();

    let (out, freed, after, used_pinned) =
        compact_slice_with_strategy_and_pinned(0, &msgs, 300_000, 200_000, false, &cfg, 10);
    assert!(freed > 0 && tool_pairing_is_valid(&out));
    assert_eq!(used_pinned, 10, "oversized seen tail output must not collapse pinned prefix");
    assert_eq!(&out[..10], prefix_snap.as_slice());
    assert!(after <= 160_000, "expected result under 80% ceiling, got {after}");
    let r100 = out.iter().flat_map(|m| &m.results).find(|r| r.id == "c100").unwrap();
    let r101 = out.iter().flat_map(|m| &m.results).find(|r| r.id == "c101").unwrap();
    assert!(r100.output.as_ref().unwrap().starts_with("[elided "));
    assert_eq!(r101.output.as_ref().unwrap().len(), 280_000, "unseen result fits after shedding seen");

    // Emergency overflow from a single gigantic trailing tool output (1.2 MB) still recovers and
    // preserves tool-call/tool-response pairing.
    let mut emerg_msgs = vec![
        Message { role: "system".into(), content: "sys".into(), ..Default::default() },
        Message::user("fetch huge"),
    ];
    emerg_msgs.extend(tp(200, 1_200_000));
    let st = State { messages: Arc::new(emerg_msgs), ..Default::default() };
    let (patch, retry) = handle_model_error(
        &cfg,
        &json!({"model": "m-200k", "error": "prompt is too long: 300000 tokens > 200000 maximum"}),
        &st,
    )
    .unwrap();
    assert!(retry, "expected reactive retry after eliding gigantic trailing tool output");
    let replaced = patch.unwrap().replace_messages.unwrap();
    assert!(tool_pairing_is_valid(&replaced));
    assert!(serde_json::to_vec(&replaced).unwrap().len() < 16_000);

    // Starved single huge message at index 0 (cannot shrink pinned=1) falls back cleanly.
    let mut huge_head = vec![Message::user("h".repeat(36_000))];
    for i in 0..8 {
        huge_head.push(if i % 2 == 0 { m_msg("m".repeat(500)) } else { Message::user("u".repeat(500)) });
    }
    let small_cfg = CompactionConfig { threshold_tokens: Some(10_000), ..Default::default() };
    let (fb_out, fb_freed, fb_after, fb_pinned) =
        compact_slice_with_strategy_and_pinned(0, &huge_head, 10_500, 10_000, false, &small_cfg, 1);
    assert!(fb_freed > 0 && tool_pairing_is_valid(&fb_out));
    assert_eq!(fb_pinned, 0, "starved index-0 pinned prefix must fall back to full drop");
    assert!(fb_after <= 4_000, "expected deep fallback drop, got {fb_after}");
}

#[test]
fn default_compact_threshold_is_512k_and_clamps_to_model_context_window() {
    use impromptu_compaction::{handle_step_start, COMPACTION_STATE_KEY};
    use impromptu_compaction::TurnState as State;

    assert_eq!(DEFAULT_COMPACT_TOKENS, 512_000);

    let cfg = CompactionConfig::default();
    let mut msgs = vec![
        Message { role: "system".into(), content: "S".repeat(16_000), ..Default::default() },
        Message::user("start"),
    ];
    for i in 0..16 {
        msgs.extend(tp(i, 40_000)); // ~16 * 10.5k = ~170k tokens
    }
    let mut st = State { messages: Arc::new(msgs), ..Default::default() };

    // 1. Default (512k) and 1M-context model stay uncompacted at ~175k.
    let p_def = handle_step_start(&cfg, &json!({}), &st).unwrap();
    assert!(p_def.as_ref().is_none_or(|p| p.replace_messages.is_none()));
    assert_eq!(
        p_def.unwrap().plugin_state_patch[COMPACTION_STATE_KEY]["last_thresh"].as_u64(),
        Some(512_000)
    );

    st.plugin_state.insert(
        "models.active".into(),
        json!({"model": "m-1m", "context_tokens": 1_000_000}),
    );
    let p_1m = handle_step_start(&cfg, &json!({"model": "m-1m"}), &st).unwrap();
    assert!(p_1m.as_ref().is_none_or(|p| p.replace_messages.is_none()));
    assert_eq!(
        p_1m.unwrap().plugin_state_patch[COMPACTION_STATE_KEY]["last_thresh"].as_u64(),
        Some(512_000)
    );

    // 2. Smaller-context model (128k) clamps 512k -> 0.55 * 128k = 70_400 and triggers compaction.
    st.plugin_state.insert(
        "models.active".into(),
        json!({"model": "m-128k", "context_tokens": 128_000}),
    );
    let p_128k = handle_step_start(&cfg, &json!({"model": "m-128k"}), &st).unwrap().unwrap();
    assert!(p_128k.replace_messages.is_some(), "128k model must clamp 512k and compact");
    assert_eq!(
        p_128k.plugin_state_patch[COMPACTION_STATE_KEY]["last_thresh"].as_u64(),
        Some(70_400)
    );

    // 3. model_hint.context_window also clamps cleanly without exceeding window.
    st.plugin_state.remove("models.active");
    st.plugin_state.insert(
        "model_hint".into(),
        json!({"model": "m-200k", "context_window": 200_000}),
    );
    let p_200k = handle_step_start(&cfg, &json!({"model": "m-200k"}), &st).unwrap().unwrap();
    assert!(p_200k.replace_messages.is_some(), "200k context_window must clamp 512k -> 110k");
    assert_eq!(
        p_200k.plugin_state_patch[COMPACTION_STATE_KEY]["last_thresh"].as_u64(),
        Some(110_000)
    );
}

#[test]
fn choose_cache_preserving_prefix_preserves_75pct_and_advances_marker_across_compactions() {
    use impromptu_compaction::{
        compact_slice_with_strategy_and_pinned, handle_step_done, handle_step_start,
        tool_pairing_is_valid, COMPACTION_STATE_KEY,
    };
    use impromptu_compaction::TurnState as State;

    // 1. Bloated seen-tool tail (~100k across multiple 40KB tool outputs) behind a ~410k cached
    //    prefix at 512k must NOT collapse prefix to index 1 (23.9k); it must preserve >=75% of
    //    post-compaction tokens as the byte-identical prefix.
    let cfg = CompactionConfig::default();
    let sys_bytes = 96_000usize; // ~24k tokens (matches empirical system+tools floor)
    let mut msgs = vec![Message::user("start worker task")];
    for i in 0..38 {
        msgs.extend(tp(i, 40_000)); // ~10.3k tokens per turn * 38 = ~391k tokens
    }
    // Bloated seen tail (last 4 msgs: 2 tool pairs of 40KB + 8KB each = ~25k; add large assistant prose
    // so tail exceeds 40KB + 40KB + 30KB = ~110k bytes in last 4 msgs).
    for i in 38..40 {
        msgs.push(Message {
            role: "model".into(),
            content: "x".repeat(40_000),
            calls: vec![ToolCall {
                id: format!("c{i}"),
                name: "run_shell_command".into(),
                args: json!({"command": "cat"}),
                ..Default::default()
            }],
            ..Default::default()
        });
        msgs.push(Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: format!("c{i}"),
                name: "run_shell_command".into(),
                output: Ok("y".repeat(48_000)),
                parts: vec![],
            }],
            ..Default::default()
        });
    }
    let pre_tok = (sys_bytes + serde_json::to_vec(&msgs).unwrap().len()) / 4;
    let (out, freed, after, used_pinned) =
        compact_slice_with_strategy_and_pinned(sys_bytes, &msgs, pre_tok as u32, 512_000, false, &cfg, 0);
    assert!(freed > 0 && tool_pairing_is_valid(&out));
    assert!(used_pinned >= 10, "expected large pinned prefix, got {used_pinned}");
    assert_eq!(&out[..used_pinned], &msgs[..used_pinned]);
    let pinned_bytes = sys_bytes + serde_json::to_vec(&out[..used_pinned]).unwrap().len();
    let total_after_bytes = sys_bytes + serde_json::to_vec(&out).unwrap().len();
    let preserved_frac = pinned_bytes as f64 / total_after_bytes as f64;
    assert!(
        preserved_frac >= 0.75,
        "expected >=75% of post-compaction prompt preserved ({pinned_bytes}/{total_after_bytes} = {preserved_frac:.3}, after={after})"
    );

    // 2. Multi-compaction tape starting with an earlier `[Compacted history]` marker at index 1
    //    (e.g., from a tiny legacy anchor) + 350k+ of new cached turns must advance `first_marker`
    //    forward instead of locking at index 1 across repeated compactions.
    let mut multi_msgs = vec![
        Message { role: "system".into(), content: "S".repeat(sys_bytes), ..Default::default() },
        Message::user("initial prompt"),
        Message::user("[Compacted history] Folded 40 older messages after 1-msg prefix.\n\n<checkpoint_summary>\nprior\n</checkpoint_summary>"),
    ];
    for i in 0..52 {
        multi_msgs.extend(tp(i, 42_000)); // ~546k tokens after the index-1 marker (> 512k threshold)
    }
    let mut st = State {
        system_prompt: "S".repeat(sys_bytes),
        messages: Arc::new(multi_msgs),
        plugin_state: std::collections::BTreeMap::from([(
            COMPACTION_STATE_KEY.into(),
            json!({"compaction_count": 1, "prefix_anchor": [1, 12345]}),
        )]),
        ..Default::default()
    };
    let p2 = handle_step_start(&cfg, &json!({}), &st).unwrap().unwrap();
    assert!(p2.replace_messages.is_some());
    st.apply_patch(p2);
    let anchor2 = st.plugin_state[COMPACTION_STATE_KEY]["prefix_anchor"][0].as_u64().unwrap() as usize;
    assert!(
        anchor2 > 10,
        "compaction #2 must advance prefix_anchor past index-1 first_marker, got {anchor2}"
    );
    let ns2 = &st.messages[1..];
    let marker2_pos = ns2
        .iter()
        .rposition(|m| m.content.starts_with("[Compacted history]"))
        .expect("expected new compaction marker");
    assert!(marker2_pos > 1, "marker must advance past index 1, got {marker2_pos}");
    let p2_bytes = sys_bytes + serde_json::to_vec(&ns2[..anchor2]).unwrap().len();
    let total2_bytes = sys_bytes + serde_json::to_vec(ns2).unwrap().len();
    assert!(
        p2_bytes as f64 / total2_bytes as f64 >= 0.75,
        "multi-compaction tape must preserve >=75% prefix ({p2_bytes}/{total2_bytes})"
    );
    assert!(handle_step_done(&json!({"tokens_in": 200_000}), &st).is_some());
}

#[test]
fn meta_step_start_and_commands_clamp_model_context_window() {
    use impromptu_compaction::commands::{compact_with_focus, context_breakdown};
    use impromptu_compaction::{CompactionRuntime, COMPACTION_STATE_KEY};
    use impromptu_core::plugin::StateView;
    use impromptu_turn::plugin::build_callback_event_params;
    use impromptu_compaction::TurnState as State;

    let mut msgs = vec![Message::user("start")];
    for i in 0..70 {
        msgs.extend(tp(i, 10_000)); // ~181k tokens
    }
    let mut st = State {
        system_prompt: "SYS".into(),
        messages: Arc::new(msgs),
        ..Default::default()
    };

    // 1. Live `models.active` + mirrored `model_hint.context_tokens = 128_000` (packages/models/src/policy.rs):
    //    `StateView::Meta` must forward `models.active`, clamp 128k -> 70_400 (`0.55 * 128k`),
    //    and arm `compact = true` so host re-invokes `step.start` with `StateView::Full`.
    st.plugin_state.insert(
        "models.active".into(),
        json!({"model": "m-128k", "context_tokens": 128_000}),
    );
    st.plugin_state.insert(
        "model_hint".into(),
        json!({"model": "m-128k", "context_tokens": 128_000}),
    );
    let pl = json!({"step": 1});
    let params = build_callback_event_params(
        "compaction",
        StateView::Meta,
        "step.start",
        1,
        &pl,
        &to_turn_state(&st),
        None,
    );
    assert!(
        params.state.as_ref().unwrap()["plugin_state"].get("models.active").is_some(),
        "StateView::Meta must forward models.active for context_window clamping"
    );
    let rt = CompactionRuntime::from_config(CompactionConfig::default());
    let res = rt
        .handle_event_with_meta(
            "step.start",
            params.payload,
            params.state,
            params.state_meta.as_ref(),
        )
        .unwrap();
    assert!(res.compact, "128k Meta gate (~175k tok > 70.4k) must arm compact=true");
    // Host `StateView::Full` follow-up compacts and latches `last_thresh = 70_400`.
    let full_params = build_callback_event_params(
        "compaction",
        StateView::Full,
        "step.start",
        1,
        &pl,
        &to_turn_state(&st),
        None,
    );
    let full_res = rt
        .handle_event_with_meta(
            "step.start",
            full_params.payload,
            full_params.state,
            full_params.state_meta.as_ref(),
        )
        .unwrap();
    let full_patch = full_res.patch.expect("full step.start must compact 128k overflow");
    assert!(full_patch.replace_messages.is_some());
    assert_eq!(
        full_patch.plugin_state_patch[COMPACTION_STATE_KEY]["last_thresh"].as_u64(),
        Some(70_400)
    );

    // `/context` and `/compact` also clamp to 70_400 instead of 512_000 / 128_000.
    let cfg = CompactionConfig::default();
    let bd = context_breakdown(&cfg, &st).unwrap();
    assert_eq!(bd.threshold_tokens, 70_400);
    let compact_res = compact_with_focus(&cfg, &st, None, None).unwrap();
    let compact_patch = compact_res.patch.expect("manual /compact must succeed");
    assert_eq!(
        compact_patch.plugin_state_patch[COMPACTION_STATE_KEY]["last_thresh"].as_u64(),
        Some(70_400)
    );

    // 2. `model_hint.context_window = 200_000` (without `models.active`) clamps to 110_000 on `StateView::Meta`.
    let mut st_200k = State {
        system_prompt: st.system_prompt.clone(),
        messages: Arc::clone(&st.messages),
        ..Default::default()
    };
    st_200k.plugin_state.insert(
        "model_hint".into(),
        json!({"model": "m-200k", "context_window": 200_000}),
    );
    let params_200k = build_callback_event_params(
        "compaction",
        StateView::Meta,
        "step.start",
        1,
        &pl,
        &to_turn_state(&st_200k),
        None,
    );
    let res_200k = rt
        .handle_event_with_meta(
            "step.start",
            params_200k.payload,
            params_200k.state,
            params_200k.state_meta.as_ref(),
        )
        .unwrap();
    assert!(res_200k.compact, "200k Meta gate (~175k tok > 110k) must arm compact=true");
    assert_eq!(context_breakdown(&cfg, &st_200k).unwrap().threshold_tokens, 110_000);

    // 3. Standalone CLI `model_hint = {"context_tokens": 18_000}` (no `models.active`, no `context_window`)
    //    must remain unclamped at 18_000 in both `StateView::Meta` and `/context`.
    let mut st_cli = State {
        system_prompt: "SYS".into(),
        messages: Arc::new(vec![Message::user("short")]),
        ..Default::default()
    };
    st_cli
        .plugin_state
        .insert("model_hint".into(), json!({"context_tokens": 18_000}));
    let params_cli = build_callback_event_params(
        "compaction",
        StateView::Meta,
        "step.start",
        1,
        &pl,
        &to_turn_state(&st_cli),
        None,
    );
    let res_cli = rt
        .handle_event_with_meta(
            "step.start",
            params_cli.payload,
            params_cli.state,
            params_cli.state_meta.as_ref(),
        )
        .unwrap();
    assert!(!res_cli.compact);
    assert_eq!(
        res_cli.patch.unwrap().plugin_state_patch[COMPACTION_STATE_KEY]["last_thresh"].as_u64(),
        Some(18_000)
    );
    assert_eq!(context_breakdown(&cfg, &st_cli).unwrap().threshold_tokens, 18_000);
}

fn elide_single_tool_output(name: &str, output: &str) -> (ToolResult, usize) {
    use impromptu_compaction::{compact_slice_with_strategy, CompactionStrategy};

    let mut msgs = vec![Message::user("start")];
    msgs.extend(board_tool_turn("c_spill", name, json!({"command": "run"}), output));
    let orig_len = serde_json::to_vec(&msgs[2].results[0]).unwrap().len();
    // Four short trailing messages keep `c_spill` inside `[0..elide_end]` so Tier-1 elides it
    // without folding it into a Tier-2 checkpoint.
    msgs.extend([m_msg("a1"), Message::user("u1"), m_msg("a2"), Message::user("u2")]);
    let raw_bytes: usize = msgs.iter().map(|m| serde_json::to_vec(m).unwrap().len()).sum();
    let eff_tok = (raw_bytes / 4) as u32;
    let cfg = CompactionConfig {
        strategy: CompactionStrategy::StructuredCheckpoint,
        ..Default::default()
    };
    let (out, freed, _, _) = compact_slice_with_strategy(0, &msgs, eff_tok, 4_000, false, &cfg, 0);
    assert!(freed > 0, "expected Tier-1 elision to free tokens (orig_len={orig_len})");
    assert_eq!(out.len(), msgs.len(), "expected Tier-1 elision without Tier-2 drop");
    (out[2].results[0].clone(), orig_len)
}

fn parse_archive_pointer(text: &str) -> (usize, u64, usize, String, usize) {
    let (_, rest) = text
        .split_once("archived_segment: line=")
        .unwrap_or_else(|| panic!("missing archived_segment pointer in:\n{text}"));
    let (line_s, rest) = rest.split_once(" ts=").expect("missing ts=");
    let (ts_s, rest) = rest.split_once(" messages=").expect("missing messages=");
    let (msgs_s, rest) =
        rest.split_once(" — inspect with read_file(file_path=").expect("missing read_file hint");
    let (quoted_path, rest) = rest.split_once(", offset=").expect("missing offset=");
    let (offset_s, _) = rest.split_once(", limit=1)").expect("missing limit=1)");
    let path: String = serde_json::from_str(quoted_path).expect("valid JSON-quoted file_path");
    (
        line_s.parse().expect("line usize"),
        ts_s.parse().expect("ts u64"),
        msgs_s.parse().expect("messages usize"),
        path,
        offset_s.parse().expect("offset usize"),
    )
}

#[test]
fn elision_preserves_spill_paths_across_modes_utf8_and_no_spill_parity() {
    use impromptu_compaction::{compact_slice_with_strategy, CompactionStrategy};

    // 1. No spill banner: exact unchanged stub format.
    let plain = "p".repeat(5_000);
    let (plain_res, plain_orig) = elide_single_tool_output("run_shell_command", &plain);
    assert_eq!(
        plain_res.output.as_deref().unwrap(),
        format!(
            "[elided {plain_orig} bytes of `run_shell_command` output during context compaction; preview:\n{}\n...]",
            "p".repeat(200)
        )
    );

    // 2. Casual prose / grep matches of `full output saved to:` are ignored.
    let prose = format!(
        "{}\nsrc/foo.rs:42: ; full output saved to: /tmp/not-a-spill.txt]\n\
         note: full output saved to: /tmp/also-not-a-spill.txt\n{}",
        "q".repeat(2_500),
        "r".repeat(2_500)
    );
    let (prose_res, prose_orig) = elide_single_tool_output("run_shell_command", &prose);
    assert_eq!(
        prose_res.output.as_deref().unwrap(),
        format!(
            "[elided {prose_orig} bytes of `run_shell_command` output during context compaction; preview:\n{}\n...]",
            "q".repeat(200)
        )
    );

    // 3. Head banner at end with 4-byte UTF-8 straddling byte 200 and UTF-8 spill path.
    let head_path = "/tmp/输出-🦀/tool-outputs/output-head.txt";
    let head_out = format!(
        "{}🦀{}\n\n... [head truncated: showing lines 1..=100 of 400 (5000 / 20000 bytes); \
         full output saved to: {head_path} — inspect with read_file(file_path=\"{head_path}\", offset=101, limit=500)]",
        "a".repeat(198),
        "b".repeat(5_000)
    );
    let (head_res, head_orig) = elide_single_tool_output("run_shell_command", &head_out);
    let head_stub = head_res.output.as_deref().unwrap();
    assert_eq!(
        head_stub,
        format!(
            "[elided {head_orig} bytes of `run_shell_command` output during context compaction; \
             full output saved to: {head_path}; preview:\n{}\n...]",
            "a".repeat(198)
        )
    );
    assert!(!head_stub.contains("offset=101"));
    assert!(serde_json::to_vec(&head_res).unwrap().len() <= 2048);

    // 4. HeadTail multi-line banner (trailing `))]`) and partial banner (trailing `)]`).
    let ht_path = "/tmp/impromptu-1000/tool-outputs/output-ht.txt";
    let ht_out = format!(
        "{}\n\n... [head+tail truncated: showing lines 1..=40 and 200..=240 of 240 \
         (159 lines / 9000 bytes omitted; full output saved to: {ht_path} — \
         inspect with read_file(file_path=\"{ht_path}\", offset=41, limit=500))]\n\n{}",
        "h".repeat(2_500),
        "t".repeat(2_500)
    );
    let (ht_res, _) = elide_single_tool_output("read_file", &ht_out);
    let ht_stub = ht_res.output.as_deref().unwrap();
    assert!(ht_stub.contains(&format!("; full output saved to: {ht_path}; preview:\n")), "{ht_stub}");
    assert!(!ht_stub.contains("offset=41"));

    let htp_path = "/tmp/impromptu-1000/tool-outputs/output-ht-partial.txt";
    let htp_out = format!(
        "{}\n\n... [head+tail truncated: partial head (2500 bytes) + tail (2500 bytes) of 20000 bytes, \
         15000 bytes omitted, total_lines=1; full output saved to: {htp_path} — \
         inspect with read_file(file_path=\"{htp_path}\", offset=1, limit=500)]\n\n{}",
        "h".repeat(2_500),
        "t".repeat(2_500)
    );
    let (htp_res, _) = elide_single_tool_output("run_shell_command", &htp_out);
    assert!(
        htp_res
            .output
            .as_deref()
            .unwrap()
            .contains(&format!("; full output saved to: {htp_path}; preview:\n"))
    );

    // 5. Long Tail banner whose path extends past the 200-byte preview.
    let tail_path = format!("/tmp/{}/output-tail.txt", "d".repeat(220));
    let tail_out = format!(
        "[tail truncated: showing lines 900..=1200 of 1200 (5000 / 30000 bytes); \
         full output saved to: {tail_path} — inspect with read_file(file_path=\"{tail_path}\", offset=1, limit=500)]\n\n{}",
        "z".repeat(5_000)
    );
    let (tail_res, _) = elide_single_tool_output("run_shell_command", &tail_out);
    let tail_stub = tail_res.output.as_deref().unwrap();
    assert!(
        tail_stub.contains(&format!("; full output saved to: {tail_path}; preview:\n")),
        "{tail_stub}"
    );
    assert!(serde_json::to_vec(&tail_res).unwrap().len() <= 2048);

    // 6. Tail-elided `Err` tool output (`include_err = true`) preserves its spill pointer.
    let err_path = "/tmp/impromptu-1000/tool-outputs/output-err.txt";
    let err_out = format!(
        "{}\n\n... [head+tail truncated: showing lines 1..=10 and 90..=100 of 100 \
         (79 lines / 8000 bytes omitted; full output saved to: {err_path} — \
         inspect with read_file(file_path=\"{err_path}\", offset=11, limit=500))]\n\n{}",
        "e".repeat(4_000),
        "f".repeat(4_000)
    );
    let mut err_call = m_msg("");
    err_call.calls = vec![ToolCall {
        id: "c_err".into(),
        name: "run_shell_command".into(),
        args: json!({"command": "fail"}),
        signature: None,
    }];
    let err_msgs = vec![
        Message::user("go"),
        err_call,
        Message {
            results: vec![ToolResult {
                id: "c_err".into(),
                name: "run_shell_command".into(),
                output: Err(err_out),
                parts: Vec::new(),
            }],
            ..Message::user("")
        },
        Message::user("next"),
    ];
    let err_eff =
        (err_msgs.iter().map(|m| serde_json::to_vec(m).unwrap().len()).sum::<usize>() / 4) as u32;
    let cfg = CompactionConfig {
        strategy: CompactionStrategy::StructuredCheckpoint,
        ..Default::default()
    };
    let (err_after, err_freed, _, _) =
        compact_slice_with_strategy(0, &err_msgs, err_eff, 600, false, &cfg, 0);
    assert!(err_freed > 0);
    let err_stub = err_after
        .iter()
        .flat_map(|m| &m.results)
        .find(|r| r.id == "c_err")
        .unwrap()
        .output
        .as_ref()
        .unwrap_err();
    assert!(
        err_stub.contains(&format!(
            "error during context compaction; full output saved to: {err_path}; preview:\n"
        )),
        "{err_stub}"
    );

    // 7. Folding an already-elided directive-tool stub keeps only its preview (not the header).
    let dir_stub = "[elided 9000 bytes of `read_board` output during context compaction; \
                    full output saved to: /tmp/dir-spill.txt; preview:\nKEEP_THIS_DIRECTIVE\n...]";
    let mut fold_msgs = vec![Message::user("init")];
    fold_msgs.extend(board_tool_turn("c_dir", "read_board", json!({}), dir_stub));
    for i in 0..4 {
        fold_msgs.extend([m_msg("x".repeat(600)), Message::user(format!("u{i} {}", "y".repeat(600)))]);
    }
    let fold_eff =
        (fold_msgs.iter().map(|m| serde_json::to_vec(m).unwrap().len()).sum::<usize>() / 4) as u32;
    let dir_cfg = CompactionConfig {
        strategy: CompactionStrategy::StructuredCheckpoint,
        directive_tools: vec!["read_board".into()],
        ..Default::default()
    };
    let (folded, _, _, _) =
        compact_slice_with_strategy(0, &fold_msgs, fold_eff, 500, true, &dir_cfg, 0);
    let summary = &folded[0].content;
    assert!(summary.contains("- [read_board] KEEP_THIS_DIRECTIVE\n"), "{summary}");
    assert!(!summary.contains("/tmp/dir-spill.txt"), "{summary}");
}

#[test]
fn elision_spill_paths_handle_wait_race_json_caps_redaction_and_reelision() {
    use impromptu_compaction::{compact_slice_with_strategy, CompactionStrategy};
    use impromptu_core::agent::Part;

    // 1. Pretty-JSON `wait_race` output with stdout + stderr spills, including `\`, `"`, and `\n`
    //    (literal backslash followed by `n`) inside the path.
    let stdout_path = r#"/tmp/dir\name/a"b/stdout-1.txt"#;
    let stderr_path = "/tmp/impromptu-1000/tool-outputs/stderr-1.txt";
    let wait_json = serde_json::to_string_pretty(&json!({
        "stdout": format!(
            "{}\n...[head+tail truncated: kept 2000+2000 of 50000 bytes; full output saved to: {stdout_path}]\n{}",
            "o".repeat(2_000),
            "o".repeat(2_000)
        ),
        "stderr": format!(
            "{}\n...[truncated: 40000B; full output saved to: {stderr_path}]\n{}",
            "e".repeat(1_000),
            "e".repeat(1_000)
        ),
    }))
    .unwrap();
    let (wait_res, _) = elide_single_tool_output("wait", &wait_json);
    let wait_stub = wait_res.output.as_deref().unwrap();
    assert!(
        wait_stub.contains(&format!(
            "; full output saved to: {stdout_path}; full output saved to: {stderr_path}; preview:\n"
        )),
        "{wait_stub}"
    );
    assert!(serde_json::to_vec(&wait_res).unwrap().len() <= 2048);

    // 2. Malformed JSON escape (`\q`) and escaped control char (`\u0000`) are skipped while a
    //    valid sibling banner is preserved.
    let bad_json = format!(
        "{{\"a\":\"{}\\n...[truncated: 9B; full output saved to: /tmp/bad\\q.txt]\\n\
         ...[truncated: 9B; full output saved to: /tmp/ctl\\u0000.txt]\\n\
         ...[truncated: 9B; full output saved to: /tmp/good.txt]\\n{}\"}}",
        "m".repeat(2_500),
        "m".repeat(2_500)
    );
    let (bad_res, _) = elide_single_tool_output("wait", &bad_json);
    let bad_stub = bad_res.output.as_deref().unwrap();
    assert!(bad_stub.contains("; full output saved to: /tmp/good.txt; preview:\n"), "{bad_stub}");
    assert!(!bad_stub.contains("/tmp/bad"));
    assert!(!bad_stub.contains("/tmp/ctl"));

    // 3. Empty, control-char, and oversized (> 512 B) paths are rejected (no broken half-path).
    let huge_path = format!("/tmp/{}.txt", "x".repeat(520));
    let invalid = format!(
        "{}\n...[truncated: 1B; full output saved to:   ]\n\
         ...[truncated: 2B; full output saved to: /tmp/tab\tpath.txt]\n\
         ...[truncated: 3B; full output saved to: {huge_path}]\n{}",
        "v".repeat(2_500),
        "v".repeat(2_500)
    );
    let (inv_res, _) = elide_single_tool_output("run_shell_command", &invalid);
    let inv_stub = inv_res.output.as_deref().unwrap();
    assert!(inv_stub.contains("during context compaction; preview:\n"), "{inv_stub}");
    assert!(!inv_stub.contains("full output saved to:"));

    // 4. Total clause cap (768 B) keeps the first ~420 B path and drops the second.
    let p1 = format!("/tmp/first-{}.txt", "1".repeat(410));
    let p2 = format!("/tmp/second-{}.txt", "2".repeat(410));
    let two_long = format!(
        "{}\n...[truncated: 1B; full output saved to: {p1}]\n\
         ...[truncated: 2B; full output saved to: {p2}]\n{}",
        "w".repeat(2_500),
        "w".repeat(2_500)
    );
    let (two_res, _) = elide_single_tool_output("run_shell_command", &two_long);
    let two_stub = two_res.output.as_deref().unwrap();
    assert!(two_stub.contains(&format!("; full output saved to: {p1}; preview:\n")), "{two_stub}");
    assert!(!two_stub.contains("/tmp/second-"));

    // 5. Trailing Head banner is prioritized over earlier spoofed banners; duplicates deduped and
    //    total capped at 2.
    let spoofed = format!(
        "{}\n... [head truncated: x; full output saved to: /tmp/fake-1.txt]\n\
         ... [head truncated: x; full output saved to: /tmp/fake-1.txt]\n\
         ... [head truncated: x; full output saved to: /tmp/fake-2.txt]\n\
         ... [head truncated: x; full output saved to: /tmp/fake-3.txt]\n\
         ... [head truncated: showing lines 1..=5 of 9 (10 / 20 bytes); full output saved to: /tmp/real-head.txt]",
        "s".repeat(5_000)
    );
    let (spoof_res, _) = elide_single_tool_output("run_shell_command", &spoofed);
    let spoof_stub = spoof_res.output.as_deref().unwrap();
    assert!(
        spoof_stub.contains(
            "; full output saved to: /tmp/real-head.txt; full output saved to: /tmp/fake-1.txt; preview:\n"
        ),
        "{spoof_stub}"
    );
    assert!(!spoof_stub.contains("/tmp/fake-2.txt"));

    // 6. Secrets inside a spill path are redacted before emission.
    let secret_out = format!(
        "{}\n...[truncated: 9B; full output saved to: /tmp/sk-secret1234567890abcdef/out.txt]",
        "k".repeat(5_000)
    );
    let (sec_res, _) = elide_single_tool_output("run_shell_command", &secret_out);
    let sec_stub = sec_res.output.as_deref().unwrap();
    assert!(!sec_stub.contains("sk-secret1234567890abcdef"), "{sec_stub}");
    assert!(sec_stub.contains("; full output saved to: /tmp/"), "{sec_stub}");

    // 7. Long tool name: drop spill clause rather than pushing serialized ToolResult past 2048 B.
    let long_name = "n".repeat(820);
    let med_path = format!("/tmp/{}.txt", "p".repeat(300));
    let long_name_out = format!(
        "{}\n...[truncated: 9B; full output saved to: {med_path}]",
        "l".repeat(5_000)
    );
    let (ln_res, _) = elide_single_tool_output(&long_name, &long_name_out);
    assert!(serde_json::to_vec(&ln_res).unwrap().len() <= 2048);
    assert!(!ln_res.output.as_deref().unwrap().contains("full output saved to:"));

    // 8. Already-elided stub is never re-elided (keeps spill pointer verbatim, clears `parts`).
    let existing_stub = "[elided 9000 bytes of `run_shell_command` output during context compaction; \
                         full output saved to: /tmp/keep-me.txt; preview:\nshort\n...]";
    let mut re_msgs = vec![Message::user("start")];
    re_msgs.extend(board_tool_turn("c_re", "run_shell_command", json!({}), existing_stub));
    re_msgs[2].results[0].parts.push(Part::Text { text: "P".repeat(6_000) });
    re_msgs.extend([m_msg("a1"), Message::user("u1"), m_msg("a2"), Message::user("u2")]);
    let re_eff =
        (re_msgs.iter().map(|m| serde_json::to_vec(m).unwrap().len()).sum::<usize>() / 4) as u32;
    let cfg = CompactionConfig {
        strategy: CompactionStrategy::StructuredCheckpoint,
        ..Default::default()
    };
    let (re_out, re_freed, _, _) =
        compact_slice_with_strategy(0, &re_msgs, re_eff, 4_000, false, &cfg, 0);
    assert!(re_freed > 0);
    assert_eq!(re_out[2].results[0].output.as_deref().unwrap(), existing_stub);
    assert!(re_out[2].results[0].parts.is_empty());
}

#[test]
fn archive_segment_pointer_round_trips_across_callers_strategies_and_edge_cases() {
    use impromptu_compaction::{
        compact_with_focus, CompactionStrategy, TurnState as State, COMPACTION_LAST_KEY,
    };

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("归档 dir");
    let hist = dir.join("hist.jsonl");
    let seg_path = dir.join("hist.segments.jsonl");
    let msgs = long_chat(10, 300);
    let st = State { messages: Arc::new(msgs.clone()), ..Default::default() };

    // Compare `write_segments: false` vs `true` for proactive compaction token accounting.
    let base_cfg = CompactionConfig {
        model: Some("m".into()),
        threshold_tokens: Some(800),
        local_history_path: Some(hist.clone()),
        write_segments: false,
        strategy: CompactionStrategy::StructuredCheckpoint,
        ..Default::default()
    };
    let p_off = handle_step_start(&base_cfg, &json!({}), &st).unwrap().unwrap();
    assert!(p_off
        .replace_messages
        .as_ref()
        .unwrap()
        .iter()
        .all(|m| !m.content.contains("archived_segment:")));
    let off_last = &p_off.plugin_state_patch[COMPACTION_LAST_KEY];

    let cfg = CompactionConfig { write_segments: true, ..base_cfg.clone() };
    let p1 = handle_step_start(&cfg, &json!({}), &st).unwrap().unwrap();
    let on_last = &p1.plugin_state_patch[COMPACTION_LAST_KEY];
    let est_delta = on_last["est_tokens_after"].as_u64().unwrap()
        - off_last["est_tokens_after"].as_u64().unwrap();
    let freed_delta =
        off_last["freed_tokens"].as_u64().unwrap() - on_last["freed_tokens"].as_u64().unwrap();
    assert!(est_delta > 0 && est_delta == freed_delta, "off={off_last} on={on_last}");

    // Emergency (`handle_model_error`) -> line 2, manual (`compact_with_focus`) -> line 3.
    let (p2_opt, retry) =
        handle_model_error(&cfg, &json!({"error": "prompt is too long"}), &st).unwrap();
    assert!(retry);
    let p2 = p2_opt.unwrap();
    let manual = compact_with_focus(&cfg, &st, Some("keep directive"), Some(500)).unwrap();
    assert_eq!(manual.patch.as_ref().unwrap().replace_messages.as_ref().unwrap(), &manual.messages);

    let seg_raw = std::fs::read_to_string(&seg_path).unwrap();
    let seg_lines: Vec<&str> = seg_raw.lines().collect();
    assert_eq!(seg_lines.len(), 3);
    for (expected_line, marker_msgs) in [
        (1usize, p1.replace_messages.unwrap()),
        (2usize, p2.replace_messages.unwrap()),
        (3usize, manual.messages),
    ] {
        let marker = &marker_msgs[1].content;
        assert!(marker.contains("</checkpoint_summary>\n\n[archived_segment: "), "{marker}");
        let (line, ts, count, path, offset) = parse_archive_pointer(marker);
        assert_eq!(line, expected_line);
        assert_eq!(offset, expected_line);
        assert_eq!(std::path::PathBuf::from(&path), seg_path);
        let row: Value = serde_json::from_str(seg_lines[line - 1]).unwrap();
        assert_eq!(row["ts"].as_u64().unwrap(), ts);
        assert_eq!(row["messages"].as_array().unwrap().len(), count);
    }

    // `spawn_depth: 1` writes and points to `.d1.segments.jsonl` line 1.
    let pd1 = handle_step_start(&cfg, &json!({"spawn_depth": 1}), &st).unwrap().unwrap();
    let (d1_line, _, _, d1_path, _) = parse_archive_pointer(&pd1.replace_messages.unwrap()[1].content);
    assert_eq!(d1_line, 1);
    assert_eq!(std::path::PathBuf::from(d1_path), dir.join("hist.d1.segments.jsonl"));

    // Pre-existing non-newline-terminated `.segments.jsonl` gets a leading `\n` and exact line.
    for (name, seed, expected_line) in [
        ("nonl1", "{\"prior\":1}", 2usize),
        ("nonl2", "{\"prior\":1}\n{\"prior\":2}", 3usize),
    ] {
        let h = tmp.path().join(format!("{name}.jsonl"));
        let sp = tmp.path().join(format!("{name}.segments.jsonl"));
        std::fs::write(&sp, seed).unwrap();
        let c = CompactionConfig { local_history_path: Some(h), ..cfg.clone() };
        let p = handle_step_start(&c, &json!({}), &st).unwrap().unwrap();
        let (line, ts, count, _, offset) =
            parse_archive_pointer(&p.replace_messages.unwrap()[1].content);
        assert_eq!((line, offset), (expected_line, expected_line));
        let content = std::fs::read_to_string(&sp).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), expected_line);
        for l in &lines {
            let _: Value = serde_json::from_str(l).expect("every JSONL line stays valid JSON");
        }
        let row: Value = serde_json::from_str(lines[line - 1]).unwrap();
        assert_eq!(row["ts"].as_u64().unwrap(), ts);
        assert_eq!(row["messages"].as_array().unwrap().len(), count);
    }

    // All 4 strategies emit the pointer after the marker body, and `TokenBudgetEviction` /
    // `StructuredCheckpoint` markers remain trusted for pinned-note carry-forward.
    for strategy in CompactionStrategy::ALL {
        let h = tmp.path().join(format!("{}.jsonl", strategy.as_str()));
        let c = CompactionConfig { local_history_path: Some(h), strategy, ..cfg.clone() };
        let p = handle_step_start(&c, &json!({}), &st).unwrap().unwrap();
        let out = p.replace_messages.unwrap();
        let marker = out
            .iter()
            .find(|m| m.content.contains("\n\n[archived_segment: "))
            .unwrap_or_else(|| panic!("missing pointer for {strategy:?}"));
        let (line, _, _, _, offset) = parse_archive_pointer(&marker.content);
        assert_eq!((line, offset), (1, 1));
    }

    let mut note_msgs = vec![Message::user("initial directive")];
    note_msgs.extend(board_tool_turn(
        "c_note",
        "knowledge_create",
        json!({"kind": "note", "summary": "PINNED_SURVIVES_ARCHIVE_PTR"}),
        r#"{"id":"kn-1","kind":"note"}"#,
    ));
    note_msgs.extend(long_chat(8, 300).into_iter().skip(1));
    let note_cfg = CompactionConfig {
        local_history_path: Some(tmp.path().join("carry.jsonl")),
        ..cfg.clone()
    };
    let np1 = handle_step_start(&note_cfg, &json!({}), &State {
        messages: Arc::new(note_msgs),
        ..Default::default()
    })
    .unwrap()
    .unwrap();
    let mut round2 = np1.replace_messages.unwrap();
    assert!(round2[0].content.contains("PINNED_SURVIVES_ARCHIVE_PTR"));
    assert!(round2[0].content.contains("\n\n[archived_segment: line=1 "));
    round2.extend(long_chat(8, 300).into_iter().skip(1));
    let np2 = handle_step_start(&note_cfg, &json!({}), &State {
        messages: Arc::new(round2),
        ..Default::default()
    })
    .unwrap()
    .unwrap();
    let r2_marker = &np2.replace_messages.unwrap()[0].content;
    assert!(r2_marker.contains("PINNED_SURVIVES_ARCHIVE_PTR"), "{r2_marker}");
    assert!(r2_marker.contains("\n\n[archived_segment: line=2 "), "{r2_marker}");
    let (r2_before_close, _) = r2_marker.split_once("</checkpoint_summary>").unwrap();
    assert!(!r2_before_close.contains("archived_segment:"), "{r2_marker}");

    // Failure & disabled cases emit no dangling pointer.
    let blocker = tmp.path().join("not_a_dir");
    std::fs::write(&blocker, "file").unwrap();
    for bad_path in [None, Some(blocker.join("hist.jsonl"))] {
        let c = CompactionConfig { local_history_path: bad_path, ..cfg.clone() };
        let p = handle_step_start(&c, &json!({}), &st).unwrap().unwrap();
        assert!(p
            .replace_messages
            .unwrap()
            .iter()
            .all(|m| !m.content.contains("archived_segment:")));
    }

    // Secret in archive path is redacted in the emitted pointer.
    let sec_hist = tmp.path().join("sk-secret1234567890abcdef").join("hist.jsonl");
    let sec_cfg = CompactionConfig { local_history_path: Some(sec_hist), ..cfg };
    let sp = handle_step_start(&sec_cfg, &json!({}), &st).unwrap().unwrap();
    let sec_marker = &sp.replace_messages.unwrap()[1].content;
    assert!(sec_marker.contains("archived_segment: line=1 "), "{sec_marker}");
    assert!(!sec_marker.contains("sk-secret1234567890abcdef"), "{sec_marker}");
}

#[test]
fn archive_segment_supports_bare_filename_history_path() {
    use impromptu_compaction::{CompactionStrategy, TurnState as State};

    const CHILD_ENV: &str = "IMP_TEST_BARE_HIST_CHILD";
    if std::env::var_os(CHILD_ENV).is_some() {
        let st = State { messages: Arc::new(long_chat(10, 300)), ..Default::default() };
        let cfg = CompactionConfig {
            threshold_tokens: Some(800),
            local_history_path: Some(std::path::PathBuf::from("bare_hist.jsonl")),
            write_segments: true,
            strategy: CompactionStrategy::StructuredCheckpoint,
            ..Default::default()
        };
        let p = handle_step_start(&cfg, &json!({}), &st).unwrap().unwrap();
        let (line, _, _, path, offset) =
            parse_archive_pointer(&p.replace_messages.unwrap()[1].content);
        assert_eq!((line, offset, path.as_str()), (1, 1, "bare_hist.segments.jsonl"));
        assert!(std::path::Path::new("bare_hist.segments.jsonl").is_file());
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(tmp.path())
        .env(CHILD_ENV, "1")
        .args(["--exact", "archive_segment_supports_bare_filename_history_path"])
        .status()
        .unwrap();
    assert!(status.success(), "bare-filename child test failed: {status}");
    assert!(
        tmp.path().join("bare_hist.segments.jsonl").is_file(),
        "child test did not create bare_hist.segments.jsonl (check --exact filter name)"
    );
}

#[test]
fn archive_segment_pointer_preserves_cache_prefix_caps_tier1_and_net_shrink() {
    use impromptu_compaction::{
        compact_with_focus, CompactionStrategy, TurnState as State, COMPACTION_LAST_KEY,
        COMPACTION_STATE_KEY, MAX_CHECKPOINT_SUMMARY_BYTES, MAX_COMPACTED_HEAD_BYTES,
    };

    let tmp = tempfile::tempdir().unwrap();

    // 1. `CachePreserving` keeps `after[..used_pinned]` (including an earlier marker) byte-identical
    //    and preserves a valid `prefix_anchor` across `handle_step_done`.
    let prior_marker = Message::user(
        "[Compacted history] Dropped 4 earlier messages (6 kept below).\n\n\
         <checkpoint_summary>\n### User Directives\n- keep frozen\n</checkpoint_summary>",
    );
    let mut cp_msgs = vec![
        prior_marker.clone(),
        m_msg(format!("p1 {}", "a".repeat(300))),
        Message::user(format!("p2 {}", "b".repeat(300))),
        m_msg(format!("p3 {}", "c".repeat(300))),
        Message::user(format!("p4 {}", "d".repeat(300))),
    ];
    for i in 0..16 {
        cp_msgs.extend([
            m_msg(format!("m{i} {}", "x".repeat(900))),
            Message::user(format!("u{i} {}", "y".repeat(900))),
        ]);
    }
    cp_msgs.extend([m_msg("t1"), Message::user("t2"), m_msg("t3"), Message::user("t4")]);
    let cp_cfg = CompactionConfig {
        threshold_tokens: Some(4_000),
        local_history_path: Some(tmp.path().join("cp.jsonl")),
        write_segments: true,
        strategy: CompactionStrategy::CachePreserving,
        ..Default::default()
    };
    let cp_patch = handle_step_start(
        &cp_cfg,
        &json!({}),
        &State { messages: Arc::new(cp_msgs.clone()), ..Default::default() },
    )
    .unwrap()
    .unwrap();
    let cp_state = cp_patch.plugin_state_patch[COMPACTION_STATE_KEY].clone();
    let anchor = cp_state["prefix_anchor"].as_array().expect("expected pinned prefix");
    let used_pinned = anchor[0].as_u64().unwrap() as usize;
    assert!(used_pinned >= 2, "expected prior marker inside frozen prefix, got {used_pinned}");
    let cp_after = cp_patch.replace_messages.unwrap();
    assert_eq!(&cp_after[..used_pinned], &cp_msgs[..used_pinned]);
    assert!(!cp_after[0].content.contains("archived_segment:"));
    assert!(cp_after[used_pinned].content.contains("\n\n[archived_segment: line=1 "));

    let mut after_reply = cp_after.clone();
    after_reply.push(m_msg("reply"));
    let mut done_st = State { messages: Arc::new(after_reply), ..Default::default() };
    done_st.plugin_state.insert(COMPACTION_STATE_KEY.into(), cp_state.clone());
    let done_patch = handle_step_done(&json!({"tokens_in": 1_000}), &done_st).unwrap();
    assert_eq!(
        done_patch.plugin_state_patch[COMPACTION_STATE_KEY]["prefix_anchor"],
        cp_state["prefix_anchor"]
    );

    // 2. Leading-`model` message (`finalize_pinned` prepends `resumed before model turn` anchor):
    //    pointer lands on the new folded marker, leaving index 0 untouched.
    let mut lead_model = vec![
        m_msg(format!("m0 {}", "a".repeat(200))),
        Message::user(format!("u0 {}", "b".repeat(200))),
    ];
    for i in 0..16 {
        lead_model.extend([
            m_msg(format!("m{i} {}", "x".repeat(900))),
            Message::user(format!("u{i} {}", "y".repeat(900))),
        ]);
    }
    lead_model.extend([m_msg("t1"), Message::user("t2"), m_msg("t3"), Message::user("t4")]);
    let lm_cfg = CompactionConfig {
        local_history_path: Some(tmp.path().join("lm.jsonl")),
        ..cp_cfg.clone()
    };
    let lm_after = handle_step_start(
        &lm_cfg,
        &json!({}),
        &State { messages: Arc::new(lead_model), ..Default::default() },
    )
    .unwrap()
    .unwrap()
    .replace_messages
    .unwrap();
    assert_eq!(lm_after[0].content, "[Compacted history] (resumed before model turn)");
    assert_eq!(lm_after.iter().filter(|m| m.content.contains("[archived_segment: line=1 ")).count(), 1);

    // 3. 16 KiB `<checkpoint_summary>` & 32 KiB head caps stay enforced; > 1024 B path skips pointer.
    let mut big_notes = vec![Message::user("goal")];
    for i in 0..5 {
        big_notes.extend(board_tool_turn(
            &format!("n{i}"),
            "knowledge_create",
            json!({"kind": "note", "summary": format!("N{i}:{}", "z".repeat(4_000))}),
            &format!(r#"{{"id":"kn-{i}","kind":"note"}}"#),
        ));
    }
    for i in 0..12 {
        big_notes.extend([m_msg("x".repeat(2_000)), Message::user(format!("u{i}"))]);
    }
    big_notes.extend([m_msg("t1"), Message::user("t2"), m_msg("t3"), Message::user("t4")]);
    let cap_cfg = CompactionConfig {
        threshold_tokens: Some(6_000),
        local_history_path: Some(tmp.path().join("cap.jsonl")),
        write_segments: true,
        strategy: CompactionStrategy::StructuredCheckpoint,
        ..Default::default()
    };
    let cap_after = handle_step_start(
        &cap_cfg,
        &json!({}),
        &State { messages: Arc::new(big_notes), ..Default::default() },
    )
    .unwrap()
    .unwrap()
    .replace_messages
    .unwrap();
    let head = &cap_after[0].content;
    let s_idx = head.find("<checkpoint_summary>").unwrap();
    let e_idx = head.find("</checkpoint_summary>").unwrap() + "</checkpoint_summary>".len();
    assert!(e_idx - s_idx <= MAX_CHECKPOINT_SUMMARY_BYTES);
    assert!(head.len() <= MAX_COMPACTED_HEAD_BYTES);
    assert!(serde_json::to_vec(&cap_after[0]).unwrap().len() <= MAX_COMPACTED_HEAD_BYTES);
    assert!(head[e_idx..].starts_with("\n\n[archived_segment: line=1 "));

    let mut deep = tmp.path().to_path_buf();
    for _ in 0..6 {
        deep.push("d".repeat(180));
    }
    let deep_hist = deep.join("hist.jsonl");
    assert!(deep_hist.to_string_lossy().len() > 1024);
    let deep_cfg = CompactionConfig {
        threshold_tokens: Some(800),
        local_history_path: Some(deep_hist.clone()),
        write_segments: true,
        strategy: CompactionStrategy::StructuredCheckpoint,
        ..Default::default()
    };
    let deep_after = handle_step_start(
        &deep_cfg,
        &json!({}),
        &State { messages: Arc::new(long_chat(10, 300)), ..Default::default() },
    )
    .unwrap()
    .unwrap()
    .replace_messages
    .unwrap();
    assert!(deep_hist.with_extension("segments.jsonl").is_file());
    assert!(deep_after.iter().all(|m| !m.content.contains("archived_segment:")));

    // 4. Tier-1 elision-only: annotates the first *newly* elided stub that fits <= 2048 B,
    //    leaving an already-elided prior stub and a tight long-name stub untouched.
    let prior_stub = "[elided 5000 bytes of `run_shell_command` output during context compaction; \
                      preview:\nold\n...]";
    let tight_name = "t".repeat(830);
    let mut t1_msgs = vec![Message::user("start")];
    t1_msgs.extend(board_tool_turn("c_old", "run_shell_command", json!({}), prior_stub));
    t1_msgs.extend(board_tool_turn("c_tight", &tight_name, json!({}), &"a".repeat(8_000)));
    t1_msgs.extend(board_tool_turn("c_new", "run_shell_command", json!({}), &"b".repeat(8_000)));
    t1_msgs.extend([m_msg("a1"), Message::user("u1"), m_msg("a2"), Message::user("u2")]);
    let t1_hist = tmp.path().join("t1.jsonl");
    let t1_cfg = CompactionConfig {
        threshold_tokens: Some(3_000),
        local_history_path: Some(t1_hist.clone()),
        write_segments: true,
        strategy: CompactionStrategy::StructuredCheckpoint,
        ..Default::default()
    };
    let t1_after = handle_step_start(
        &t1_cfg,
        &json!({}),
        &State { messages: Arc::new(t1_msgs.clone()), ..Default::default() },
    )
    .unwrap()
    .unwrap()
    .replace_messages
    .unwrap();
    assert_eq!(t1_after.len(), t1_msgs.len());
    assert_eq!(t1_after[2].results[0].output.as_deref().unwrap(), prior_stub);
    assert!(serde_json::to_vec(&t1_after[4].results[0]).unwrap().len() <= 2048);
    assert!(!t1_after[4].results[0].output.as_deref().unwrap().contains("archived_segment:"));
    let c_new_res = &t1_after[6].results[0];
    let c_new_stub = c_new_res.output.as_deref().unwrap();
    assert!(serde_json::to_vec(c_new_res).unwrap().len() <= 2048);
    assert!(c_new_stub.contains("; archived_segment: line=1 "), "{c_new_stub}");
    assert!(c_new_stub.contains(", limit=1); preview:\n"), "{c_new_stub}");
    let (t1_line, _, t1_count, t1_path, _) = parse_archive_pointer(c_new_stub);
    assert_eq!((t1_line, t1_count), (1, t1_msgs.len()));
    assert_eq!(std::path::PathBuf::from(t1_path), t1_hist.with_extension("segments.jsonl"));

    // 5. Tiny-compaction net-shrink guard: emergency skips attaching when the pointer would erase
    //    all freed tokens (still writing the archive); manual `compact_with_focus` still attaches.
    let mut med_dir = tmp.path().to_path_buf();
    for _ in 0..3 {
        med_dir.push("m".repeat(150));
    }
    let tiny_hist = med_dir.join("tiny.jsonl");
    let tiny_msgs = vec![
        Message::user("u0"),
        m_msg("a".repeat(260)),
        Message::user("u1"),
        m_msg("b".repeat(20)),
    ];
    let tiny_st = State { messages: Arc::new(tiny_msgs), ..Default::default() };
    let tiny_cfg = CompactionConfig {
        threshold_tokens: Some(400),
        local_history_path: Some(tiny_hist.clone()),
        write_segments: true,
        strategy: CompactionStrategy::TokenBudgetEviction,
        ..Default::default()
    };
    let (tiny_patch_opt, tiny_retry) =
        handle_model_error(&tiny_cfg, &json!({"error": "prompt is too long"}), &tiny_st).unwrap();
    assert!(tiny_retry);
    let tiny_patch = tiny_patch_opt.unwrap();
    assert!(tiny_hist.with_extension("segments.jsonl").is_file());
    assert!(tiny_patch
        .replace_messages
        .unwrap()
        .iter()
        .all(|m| !m.content.contains("archived_segment:")));
    assert!(tiny_patch.plugin_state_patch[COMPACTION_LAST_KEY]["freed_tokens"].as_u64().unwrap() > 0);

    let tiny_manual = compact_with_focus(&tiny_cfg, &tiny_st, Some("keep u0"), Some(10)).unwrap();
    let (m_line, _, _, m_path, _) = parse_archive_pointer(&tiny_manual.messages[0].content);
    assert_eq!(m_line, 2);
    assert_eq!(std::path::PathBuf::from(m_path), tiny_hist.with_extension("segments.jsonl"));
}
