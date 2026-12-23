//! Store-free behavioral tests for `impromptu_turn` mid-turn `<system-reminder>` steer delivery,
//! urgent `interrupt` preemption, and `now: <UTC> (<tz>)` turn/tool envelope stamping.

#[path = "common/mod.rs"]
mod common;

use common::{reply_calls, reply_text, AsyncModel, MockModel};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, Message, ModelReply, ToolCall};
use impromptu_turn::{Turn, TurnConfig, TURN_CONFIG_KEY, TURN_STEER_EVENT};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn is_valid_now_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("now: ") else {
        return false;
    };
    let b = rest.as_bytes();
    if b.len() < 23 || !rest.ends_with(')') {
        return false;
    }
    let digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    digits.iter().all(|&i| b[i].is_ascii_digit())
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && &b[19..22] == b"Z ("
}

fn trailing_now_line(content: &str) -> &str {
    content.rsplit_once('\n').map_or(content, |(_, tail)| tail)
}

fn build_slim_tzif_v2(std_utoff: i32, abbrev: &[u8], footer: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let push_block = |buf: &mut Vec<u8>| {
        buf.extend_from_slice(b"TZif2");
        buf.extend_from_slice(&[0u8; 15]);
        for cnt in [0u32, 0, 0, 0, 1, (abbrev.len() + 1) as u32] {
            buf.extend_from_slice(&cnt.to_be_bytes());
        }
        buf.extend_from_slice(&std_utoff.to_be_bytes());
        buf.push(0);
        buf.push(0);
        buf.extend_from_slice(abbrev);
        buf.push(0);
    };
    push_block(&mut out);
    push_block(&mut out);
    out.push(b'\n');
    out.extend_from_slice(footer.as_bytes());
    out.push(b'\n');
    out
}

#[tokio::test]
async fn now_stamp_defaults_to_utc_on_turn_and_tool_envelopes_without_mutating_system_prompt() {
    let model = Arc::new(MockModel::scripted(vec![
        Ok(ModelReply {
            calls: vec![
                ToolCall { id: "c1".into(), name: "ping".into(), args: json!({}), signature: None },
                ToolCall { id: "c2".into(), name: "boom".into(), args: json!({}), signature: None },
            ],
            ..Default::default()
        }),
        reply_text("done"),
    ]));
    let mut ctx = Context::with_model(model.clone() as _);
    ctx.set_system_prompt("FROZEN_SYSTEM_PROMPT");
    Turn::default().register(&mut ctx);
    ctx.tool(Func::tool(
        json!({"name": "ping", "description": "ping", "parameters": {"type": "object"}}),
        |_| async { Ok(Output::text("pong-exact")) },
    ));
    ctx.tool(Func::tool(
        json!({"name": "boom", "description": "boom", "parameters": {"type": "object"}}),
        |_| async { Err("boom-exact".into()) },
    ));

    let event_stamps: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let es = Arc::clone(&event_stamps);
    ctx.on(
        "record_now",
        ["step.start", "model.call", "model.done", "step.done", "tool.error"],
        move |inp, _| {
            let es = Arc::clone(&es);
            async move {
                if let Some(now) = inp.event.payload.get("now").and_then(Value::as_str) {
                    es.lock().unwrap().push((inp.event.kind.clone(), now.to_string()));
                }
                Ok(Output::default())
            }
        },
    );
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "cli", "text": "hello"})));
    });

    let out = tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
    assert_eq!(out.as_text(), Some("done"));

    let reqs = model.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);

    // KV-frozen system prompt is byte-identical across steps and carries no `now:` stamp.
    assert_eq!(reqs[0][0].role, "system");
    assert_eq!(reqs[0][0].content, "FROZEN_SYSTEM_PROMPT");
    assert_eq!(reqs[1][0].content, "FROZEN_SYSTEM_PROMPT");
    assert_eq!(ctx.turn_state().system_prompt, "FROZEN_SYSTEM_PROMPT");

    // Step 1 trailing user turn envelope carries `now: <UTC> (UTC)`.
    let s1_user = &reqs[0][1];
    assert!(s1_user.content.starts_with("hello\nnow: "), "got {:?}", s1_user.content);
    let s1_now = trailing_now_line(&s1_user.content);
    assert!(is_valid_now_line(s1_now) && s1_now.ends_with(" (UTC)"), "got {s1_now:?}");

    // Step 2: prior user message has no stale stamp (clean KV prefix), while trailing tool-result
    // envelope carries `now: <UTC> (UTC)` and leaves `ToolResult::output` byte-exact.
    assert_eq!(reqs[1][1].content, "hello");
    let s2_tool = reqs[1].last().unwrap();
    assert_eq!(s2_tool.role, "user");
    assert_eq!(s2_tool.results.len(), 2);
    assert_eq!(s2_tool.results[0].output.as_deref(), Ok("pong-exact"));
    assert_eq!(s2_tool.results[1].output.as_ref().map_err(String::as_str), Err("boom-exact"));
    assert!(
        is_valid_now_line(&s2_tool.content) && s2_tool.content.ends_with(" (UTC)"),
        "got {:?}",
        s2_tool.content
    );

    // Persisted TurnState::messages remain unstamped for deterministic replay.
    let persisted = ctx.turn_state().messages;
    assert_eq!(persisted[1].content, "hello");
    assert_eq!(persisted[3].content, "");

    // Step/model/tool event envelopes also carry `now`.
    let seen = event_stamps.lock().unwrap();
    for kind in ["step.start", "model.call", "model.done", "step.done", "tool.error"] {
        let stamp = seen
            .iter()
            .find(|(k, _)| k == kind)
            .unwrap_or_else(|| panic!("missing now stamp on {kind}: {seen:?}"));
        assert!(stamp.1.ends_with(" (UTC)"), "{kind} stamp mismatch: {:?}", stamp.1);
    }
}

#[tokio::test]
async fn now_stamp_supports_configured_iana_timezone_and_rejects_invalid_zone() {
    // Provide a hermetic slim TZif v2 for `America/Los_Angeles` if the host/sandbox lacks tzdata.
    let tmp = tempfile::tempdir().unwrap();
    let sys_la = std::path::Path::new("/usr/share/zoneinfo/America/Los_Angeles");
    let prev_tzdir = std::env::var_os("TZDIR");
    if !sys_la.is_file() {
        let la_dir = tmp.path().join("America");
        std::fs::create_dir_all(&la_dir).unwrap();
        std::fs::write(
            la_dir.join("Los_Angeles"),
            build_slim_tzif_v2(-8 * 3_600, b"PST", "PST8PDT,M3.2.0,M11.1.0"),
        )
        .unwrap();
        std::env::set_var("TZDIR", tmp.path());
    }

    // 1. TOML `[turn] timezone = "America/Los_Angeles"` via `Turn::from_config_path`.
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[turn]\ntimezone = \"America/Los_Angeles\"\n").unwrap();
    let turn = Turn::from_config_path(Some(&cfg_path)).expect("load turn config");
    assert_eq!(turn.config.timezone, "America/Los_Angeles");

    let model = Arc::new(MockModel::scripted(vec![reply_text("ok")]));
    let mut ctx = Context::with_model(model.clone() as _);
    turn.register(&mut ctx);
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "cli", "text": "check time"})));
    });
    tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
    let line = trailing_now_line(&model.requests.lock().unwrap()[0][0].content).to_string();
    assert!(
        is_valid_now_line(&line) && (line.ends_with(" PST)") || line.ends_with(" PDT)")),
        "expected America/Los_Angeles PST/PDT stamp, got {line:?}"
    );

    // 2. Runtime `plugin_state["turn.config"]` override to a missing-but-syntactically-valid zone
    // falls back cleanly to `(UTC)` instead of crashing the turn.
    let model2 = Arc::new(MockModel::scripted(vec![reply_text("ok")]));
    let mut ctx2 = Context::with_model(model2.clone() as _);
    Turn::default().register(&mut ctx2);
    ctx2.plugin_state_insert(TURN_CONFIG_KEY, json!({"timezone": "Mars/Olympus_Mons"}));
    ctx2.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "cli", "text": "hi"})));
    });
    tokio::time::timeout(Duration::from_secs(5), ctx2.run()).await.unwrap().unwrap();
    let line2 = trailing_now_line(&model2.requests.lock().unwrap()[0][0].content).to_string();
    assert!(is_valid_now_line(&line2) && line2.ends_with(" (UTC)"), "got {line2:?}");

    // 3. Path-traversal timezone fails closed in config parsing and runtime overlay.
    assert!(TurnConfig::from_plugin_value(&json!({"timezone": "../etc/passwd"})).is_err());
    let model3 = Arc::new(MockModel::scripted(vec![reply_text("should-not-run")]));
    let mut ctx3 = Context::with_model(model3.clone() as _);
    Turn::default().register(&mut ctx3);
    ctx3.plugin_state_insert(TURN_CONFIG_KEY, json!({"timezone": "../../etc/passwd"}));
    ctx3.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "cli", "text": "hi"})));
    });
    let err = tokio::time::timeout(Duration::from_secs(5), ctx3.run()).await.unwrap().unwrap_err();
    assert!(err.contains("invalid timezone"), "expected invalid timezone error, got {err:?}");
    assert!(model3.requests.lock().unwrap().is_empty());

    if !sys_la.is_file() {
        match prev_tzdir {
            Some(v) => std::env::set_var("TZDIR", v),
            None => std::env::remove_var("TZDIR"),
        }
    }
}

#[tokio::test]
async fn mid_turn_system_reminder_steer_arrives_before_next_step_without_duplicate_turn() {
    let seen_msgs: Arc<Mutex<Vec<Vec<Message>>>> = Arc::new(Mutex::new(Vec::new()));
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let steer_sent = Arc::new(tokio::sync::Notify::new());
    let step_idx = Arc::new(AtomicUsize::new(0));
    let turn_starts = Arc::new(AtomicUsize::new(0));

    let (sm, si) = (Arc::clone(&seen_msgs), Arc::clone(&step_idx));
    let mut ctx = Context::with_model(Arc::new(AsyncModel(move |msgs: Vec<Message>| {
        sm.lock().unwrap().push(msgs.to_vec());
        let n = si.fetch_add(1, Ordering::SeqCst);
        async move {
            match n {
                0 => reply_calls(vec![ToolCall {
                    id: "c1".into(),
                    name: "work".into(),
                    args: json!({}),
                    signature: None,
                }]),
                1 => reply_text("finished-with-preview"),
                other => panic!("unexpected extra model call {other} (duplicate turn!)"),
            }
        }
    })));
    ctx.set_system_prompt("SYS_FROZEN");
    Turn::default().register(&mut ctx);

    let ts = Arc::clone(&turn_starts);
    ctx.on("count_turns", ["turn.start"], move |_, _| {
        ts.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });

    let (it, ss) = (Arc::clone(&in_tool), Arc::clone(&steer_sent));
    ctx.tool(Func::tool(
        json!({"name": "work", "description": "work", "parameters": {"type": "object"}}),
        move |_| {
            let (it, ss) = (Arc::clone(&it), Arc::clone(&ss));
            async move {
                it.notify_one();
                ss.notified().await;
                Ok(Output::text("tool-ok"))
            }
        },
    ));

    let reminder = "<system-reminder>\n{\"type\":\"STORE_EVENT\",\"seq\":7,\"preview\":\"heads up 🦀\",\"truncated\":false}\n</system-reminder>";
    let (it_s, ss_s) = (Arc::clone(&in_tool), Arc::clone(&steer_sent));
    ctx.source(move |sink, _| {
        let (it_s, ss_s) = (Arc::clone(&it_s), Arc::clone(&ss_s));
        async move {
            sink.push(Event::new("external", json!({"source": "cli", "text": "start"})));
            it_s.notified().await;
            sink.push(
                Event::new(
                    TURN_STEER_EVENT,
                    json!({"source": "store:agent:w1", "text": reminder, "turn": true, "seq": 7, "is_preview": true}),
                )
                .with_priority(1),
            );
            ss_s.notify_one();
        }
    });

    let out = tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
    assert_eq!(out.as_text(), Some("finished-with-preview"));
    assert_eq!(turn_starts.load(Ordering::SeqCst), 1, "steer must not fire a second turn");

    let reqs = seen_msgs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    // Ordering: system, user("start"), model(call), user(tool result), user(<system-reminder>\nnow: ...).
    assert_eq!(reqs[1][0].content, "SYS_FROZEN");
    assert_eq!(reqs[1][2].calls.len(), 1);
    assert_eq!(reqs[1][3].results.len(), 1);
    assert_eq!(reqs[1][3].results[0].output.as_deref(), Ok("tool-ok"));
    assert!(reqs[1][4].content.starts_with(reminder), "got {:?}", reqs[1][4].content);
    assert!(is_valid_now_line(trailing_now_line(&reqs[1][4].content)));
}

#[tokio::test]
async fn urgent_interrupt_preempts_in_flight_tool_immediately() {
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let done_statuses: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(MockModel::scripted(vec![reply_calls(vec![ToolCall {
        id: "c_slow".into(),
        name: "slow".into(),
        args: json!({}),
        signature: None,
    }])]));
    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);

    let ds = Arc::clone(&done_statuses);
    ctx.on("rec_done", ["turn.done"], move |inp, _| {
        let ds = Arc::clone(&ds);
        async move {
            if let Some(st) = inp.event.payload.get("status").and_then(Value::as_str) {
                ds.lock().unwrap().push(st.to_string());
            }
            Ok(Output::default())
        }
    });

    let it = Arc::clone(&in_tool);
    ctx.tool(Func::tool(
        json!({"name": "slow", "description": "slow", "parameters": {"type": "object"}}),
        move |_| {
            let it = Arc::clone(&it);
            async move {
                it.notify_one();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(Output::text("never"))
            }
        },
    ));

    let it_s = Arc::clone(&in_tool);
    ctx.source(move |sink, _| {
        let it_s = Arc::clone(&it_s);
        async move {
            sink.push(Event::new("external", json!({"source": "cli", "text": "go"})));
            it_s.notified().await;
            sink.push(Event::new("interrupt", json!({"reason": "urgent stop"})).with_priority(1));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });

    let _ = tokio::time::timeout(Duration::from_secs(3), ctx.run()).await.unwrap();
    assert_eq!(*done_statuses.lock().unwrap(), vec!["preempted".to_string()]);
}

#[tokio::test]
async fn consecutive_sub_minute_steps_emit_minute_coarsened_wire_now_stamp() {
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall {
            id: "c1".into(),
            name: "ping".into(),
            args: json!({}),
            signature: None,
        }]),
        reply_text("done"),
    ]));
    let mut ctx = Context::with_model(model.clone() as _);
    Turn::default().register(&mut ctx);
    ctx.tool(Func::tool(
        json!({"name": "ping", "description": "ping", "parameters": {"type": "object"}}),
        |_| async { Ok(Output::text("pong")) },
    ));
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "cli", "text": "hello"})));
    });
    let out = tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
    assert_eq!(out.as_text(), Some("done"));

    let reqs = model.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let now1 = trailing_now_line(&reqs[0].last().unwrap().content);
    let now2 = trailing_now_line(&reqs[1].last().unwrap().content);
    assert!(is_valid_now_line(now1) && now1.contains(":00Z ("), "expected :00Z coarsened stamp, got {now1:?}");
    assert!(is_valid_now_line(now2) && now2.contains(":00Z ("), "expected :00Z coarsened stamp, got {now2:?}");
}
