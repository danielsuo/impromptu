//! Store-free behavioral tests for `impromptu_turn` mid-turn `<system-reminder>` steer delivery,
//! urgent `interrupt` preemption, and `now: <UTC> (<tz>)` turn/tool envelope stamping.

#[path = "common/mod.rs"]
mod common;

use common::{reply_calls, reply_text, AsyncModel, MockModel};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, Message, ModelReply, ToolCall};
use impromptu_turn::{Turn, TurnConfig, TURN_CONFIG_KEY, TURN_STEER_EVENT};
use serde_json::{json, Value};
use std::future::Future;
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

fn three_store_trusted_map() -> Value {
    json!({
        "personal": {
            "principal": "lead",
            "role": "lead",
            "primary": true,
            "mode": "rw",
            "remote": false,
            "store_uid": "11111111111111111111111111111111"
        },
        "team-a": {
            "principal": "alice--lead",
            "role": "lead",
            "primary": false,
            "mode": "rw",
            "remote": true,
            "store_uid": "22222222222222222222222222222222"
        },
        "team-b": {
            "principal": "alice--lead",
            "role": "observer",
            "primary": false,
            "mode": "ro",
            "remote": true,
            "store_uid": "33333333333333333333333333333333"
        }
    })
}

fn wake_event(kind: &str, text: &str, wake_origin: Value) -> Event {
    Event::new(kind, json!({ "source": "store:test", "text": text, "turn": true }))
        .with_meta(json!({ "wake_origin": wake_origin }))
}

#[tokio::test]
async fn m1_1_turn_store_scope_is_host_authoritative_and_ignores_spoofed_payload() {
    // Single-store interactive turn stays identical to today (no turn_store, no store_alias).
    let mut single = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("ok")])) as _);
    Turn::default().register(&mut single);
    single.set_trusted(
        "stores",
        json!({ "default": { "principal": "lead", "primary": true, "mode": "rw", "remote": false } }),
    );
    let single_seen = Arc::new(Mutex::new(Vec::<(Option<Value>, Option<Value>)>::new()));
    let ss = Arc::clone(&single_seen);
    single.on("cap", ["turn.start"], move |inp, _| {
        let ss = Arc::clone(&ss);
        async move {
            let ts = inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned());
            let sa = inp.event.payload.get("store_alias").cloned();
            ss.lock().unwrap().push((ts, sa));
            Ok(Output::default())
        }
    });
    let sq = single.event_queue.get_or_insert_with(Default::default).clone();
    sq.push(Event::new(
        "external",
        json!({ "source": "cli", "text": "hi", "store_alias": "team-a" }),
    ));
    sq.push(Event::new("shutdown", Value::Null));
    single.run().await.unwrap();
    assert_eq!(*single_seen.lock().unwrap(), vec![(None, None)]);
    assert!(!single.trusted().contains_key("turn_store"));

    // Multi-store: (1) CLI turn with spoofed payload.store_alias & payload.wake_origin stays personal;
    // (2) team-a wake spoofing primary=true/personal/directive/remote=false is clamped to shared/request/remote=true;
    // (3) team-b (mode=ro) wake gets allowed_write = [];
    // (4) malformed meta.wake_origin installs fail-closed empty-access scope (never unrestricted None).
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_text("r1"),
        reply_text("r2"),
        reply_text("r3"),
        reply_text("r4"),
    ])) as _);
    Turn::default().register(&mut ctx);
    ctx.set_trusted("stores", three_store_trusted_map());
    let seen = Arc::new(Mutex::new(Vec::<(String, Option<Value>, Option<Value>)>::new()));
    let sc = Arc::clone(&seen);
    ctx.on("cap", ["turn.start"], move |inp, _| {
        let sc = Arc::clone(&sc);
        async move {
            let txt = inp.event.payload["user_input"].as_str().unwrap_or("").to_string();
            let ts = inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned());
            let sa = inp.event.payload.get("store_alias").cloned();
            sc.lock().unwrap().push((txt, sa, ts));
            Ok(Output::default())
        }
    });
    let q = ctx.event_queue.get_or_insert_with(Default::default).clone();
    q.push(Event::new(
        "external",
        json!({
            "source": "cli",
            "text": "cli-spoof",
            "store_alias": "team-a",
            "wake_origin": { "store_alias": "team-a", "primary": false }
        }),
    ));
    q.push(wake_event(
        "store.event",
        "team-a-spoof",
        json!({
            "store_alias": "team-a",
            "store_uid": "",
            "seq": 7,
            "recipient_principal": "agent:alice--lead",
            "initiating_principal": "human:alice",
            "provenance": "directive",
            "origin_profile": "personal",
            "origin_remote": false,
            "primary": true,
            "partition_key": "p-sec"
        }),
    ));
    q.push(wake_event(
        "store.event",
        "team-b-ro",
        json!({
            "store_alias": "team-b",
            "seq": 3,
            "initiating_principal": "human:bob",
            "provenance": "request"
        }),
    ));
    q.push(
        Event::new("store.event", json!({ "text": "malformed-wo", "turn": true }))
            .with_meta(json!({ "wake_origin": { "store_alias": "   " } })),
    );
    q.push(Event::new("shutdown", Value::Null));
    tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
    assert!(!ctx.trusted().contains_key("turn_store"));

    let rows = seen.lock().unwrap();
    assert_eq!(rows.len(), 4, "{rows:?}");
    let find = |label: &str| rows.iter().find(|r| r.0 == label).unwrap();

    let (_, sa1, ts1) = find("cli-spoof");
    let ts1 = ts1.as_ref().expect("cli turn_store");
    assert_eq!(sa1.as_ref(), Some(&json!("personal")));
    assert_eq!(ts1["origin_alias"], json!("personal"));
    assert_eq!(ts1["allowed_write"], json!(["personal"]));
    assert_eq!(ts1["allowed_read"], json!(["personal", "team-a", "team-b"]));

    let (_, sa2, ts2) = find("team-a-spoof");
    let ts2 = ts2.as_ref().expect("team-a turn_store");
    assert_eq!(sa2.as_ref(), Some(&json!("team-a")));
    assert_eq!(ts2["origin_alias"], json!("team-a"));
    assert_eq!(ts2["origin_uid"], json!("22222222222222222222222222222222"));
    assert_eq!(ts2["origin_profile"], json!("shared"));
    assert_eq!(ts2["origin_remote"], json!(true));
    assert_eq!(ts2["provenance"], json!("request"));
    assert_eq!(ts2["allowed_read"], json!(["team-a"]));
    assert_eq!(ts2["allowed_write"], json!(["team-a"]));
    assert_eq!(ts2["partition_key"], json!("p-sec"));

    let (_, sa3, ts3) = find("team-b-ro");
    let ts3 = ts3.as_ref().expect("team-b turn_store");
    assert_eq!(sa3.as_ref(), Some(&json!("team-b")));
    assert_eq!(ts3["allowed_read"], json!(["team-b"]));
    assert_eq!(ts3["allowed_write"], json!([]));

    let (_, _, ts4) = find("malformed-wo");
    let ts4 = ts4.as_ref().expect("malformed wake_origin must install fail-closed scope");
    assert_eq!(ts4["origin_alias"], json!(""));
    assert_eq!(ts4["allowed_read"], json!([]));
    assert_eq!(ts4["allowed_write"], json!([]));
}

#[tokio::test]
async fn m1_1_turn_store_scope_clears_on_denied_error_cancel_drop_and_panic() {
    let wo = || {
        json!({
            "store_alias": "team-a",
            "seq": 1,
            "initiating_principal": "human:bob",
            "provenance": "request",
            "primary": false
        })
    };

    // 1. Denied turn.start + model error.
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![Err("boom".into())])) as _);
    Turn::default().register(&mut ctx);
    ctx.set_trusted("stores", three_store_trusted_map());
    ctx.on("deny-first", ["turn.start"], |inp, _| async move {
        assert_eq!(
            inp.ctx().unwrap().trusted()["turn_store"]["origin_alias"],
            json!("team-a")
        );
        if inp.event.payload["user_input"] == "deny-me" {
            return Err("denied".into());
        }
        Ok(Output::default())
    });
    let q = ctx.event_queue.get_or_insert_with(Default::default).clone();
    q.push(wake_event("store.event", "deny-me", wo()));
    q.push(wake_event("store.event", "err-me", wo()));
    q.push(Event::new("shutdown", Value::Null));
    let _ = tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap();
    assert!(!ctx.trusted().contains_key("turn_store"));

    // 2. CancellationToken cancel mid-turn.
    let entered = Arc::new(tokio::sync::Notify::new());
    let ent_c = Arc::clone(&entered);
    let mut cctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall {
            id: "t1".into(),
            name: "hang".into(),
            args: json!({}),
            signature: None,
        }]),
        reply_text("never"),
    ])) as _);
    Turn::default().register(&mut cctx);
    let mut cstores = three_store_trusted_map();
    cstores["team-a"]["shared_execution"] = json!(true);
    cctx.set_trusted("stores", cstores);
    cctx.tool(Func::tool(
        json!({"name": "hang", "description": "hang", "parameters": {"type": "object"}}),
        move |_| {
            let ent_c = Arc::clone(&ent_c);
            async move {
                ent_c.notify_one();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(Output::text("never"))
            }
        },
    ));
    let cq = cctx.event_queue.get_or_insert_with(Default::default).clone();
    cq.push(wake_event("store.event", "cancel-me", wo()));
    let cancel = cctx.cancel.clone();
    let canceller = tokio::spawn(async move {
        entered.notified().await;
        cancel.cancel();
    });
    let _ = tokio::time::timeout(Duration::from_secs(5), cctx.run()).await.unwrap();
    canceller.await.unwrap();
    assert!(!cctx.trusted().contains_key("turn_store"));

    // 3. Future dropped mid-turn (e.g. tokio::select! / timeout).
    let entered_drop = Arc::new(tokio::sync::Notify::new());
    let ed_c = Arc::clone(&entered_drop);
    let mut dctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("never")])) as _);
    Turn::default().register(&mut dctx);
    dctx.set_trusted("stores", three_store_trusted_map());
    dctx.on("stall", ["turn.start"], move |inp, _| {
        let ed_c = Arc::clone(&ed_c);
        async move {
            assert_eq!(
                inp.ctx().unwrap().trusted()["turn_store"]["origin_alias"],
                json!("team-a")
            );
            ed_c.notify_one();
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(Output::default())
        }
    });
    let dq = dctx.event_queue.get_or_insert_with(Default::default).clone();
    dq.push(wake_event("store.event", "drop-me", wo()));
    {
        let run_fut = dctx.run();
        tokio::pin!(run_fut);
        tokio::select! {
            _ = &mut run_fut => panic!("expected stall before drop"),
            _ = entered_drop.notified() => {}
        }
    }
    assert!(
        !dctx.trusted().contains_key("turn_store"),
        "dropping turn future mid-turn must clear turn_store"
    );

    // 4. Panic unwinding out of turn.start hook.
    let mut pctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("never")])) as _);
    Turn::default().register(&mut pctx);
    pctx.set_trusted("stores", three_store_trusted_map());
    pctx.on("panic-hook", ["turn.start"], |inp, _| async move {
        assert_eq!(
            inp.ctx().unwrap().trusted()["turn_store"]["origin_alias"],
            json!("team-a")
        );
        panic!("simulated turn panic");
    });
    let pq = pctx.event_queue.get_or_insert_with(Default::default).clone();
    pq.push(wake_event("store.event", "panic-me", wo()));
    let panicked = {
        let mut fut = Box::pin(pctx.run());
        std::future::poll_fn(|cx| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
                Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
                Ok(std::task::Poll::Ready(_)) => std::task::Poll::Ready(false),
                Err(_) => std::task::Poll::Ready(true),
            }
        })
        .await
    };
    assert!(panicked, "expected panic from turn.start hook");
    assert!(
        !pctx.trusted().contains_key("turn_store"),
        "panic unwinding must clear turn_store"
    );
}

#[tokio::test]
async fn m1_1_fair_multi_store_scheduling_and_shutdown_precedence() {
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_text("1"),
        reply_text("2"),
        reply_text("3"),
        reply_text("4"),
        reply_text("5"),
        reply_text("6"),
        reply_text("7"),
    ])) as _);
    Turn::default().register(&mut ctx);
    ctx.set_trusted("stores", three_store_trusted_map());
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let oc = Arc::clone(&order);
    ctx.on("ord", ["turn.start"], move |inp, _| {
        let oc = Arc::clone(&oc);
        async move {
            oc.lock()
                .unwrap()
                .push(inp.event.payload["user_input"].as_str().unwrap().to_string());
            Ok(Output::default())
        }
    });
    let q = ctx.event_queue.get_or_insert_with(Default::default).clone();
    // Noisy team-a with elevated priority + spoofed primary=true/urgent=true must NOT beat urgent
    // personal or starve team-b or an unstamped personal CLI turn.
    q.push(
        wake_event(
            "store.event",
            "a1",
            json!({
                "store_alias": "team-a",
                "primary": true,
                "urgent": true,
                "provenance": "directive"
            }),
        )
        .with_priority(1),
    );
    q.push(
        wake_event("store.event", "a2", json!({ "store_alias": "team-a", "primary": false }))
            .with_priority(1),
    );
    q.push(
        wake_event("store.event", "a3", json!({ "store_alias": "team-a", "primary": false }))
            .with_priority(1),
    );
    q.push(wake_event(
        "store.event",
        "b1",
        json!({ "store_alias": "team-b", "primary": false }),
    ));
    q.push(wake_event(
        "store.event",
        "b2",
        json!({ "store_alias": "team-b", "primary": false }),
    ));
    q.push(wake_event(
        "store.event",
        "p-urgent",
        json!({
            "store_alias": "personal",
            "primary": true,
            "origin_remote": false,
            "urgent": true,
            "provenance": "directive"
        }),
    ));
    q.push(Event::new("user", json!({ "text": "p-cli", "turn": true })));
    q.push(Event::new("shutdown", Value::Null));
    tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
    assert_eq!(
        *order.lock().unwrap(),
        vec!["p-urgent", "a1", "b1", "p-cli", "a2", "b2", "a3"]
    );

    // Priority shutdown must NEVER be skipped in favor of a queued store turn.
    let mut sctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("never")])) as _);
    Turn::default().register(&mut sctx);
    sctx.set_trusted("stores", three_store_trusted_map());
    let ran = Arc::new(AtomicUsize::new(0));
    let rc = Arc::clone(&ran);
    sctx.on("cnt", ["turn.start"], move |_, _| {
        let rc = Arc::clone(&rc);
        async move {
            rc.fetch_add(1, Ordering::SeqCst);
            Ok(Output::default())
        }
    });
    let sq = sctx.event_queue.get_or_insert_with(Default::default).clone();
    sq.push(wake_event(
        "store.event",
        "should-not-run",
        json!({ "store_alias": "team-a", "primary": false }),
    ));
    sq.push(wake_event(
        "store.event",
        "should-not-run-b",
        json!({ "store_alias": "team-b", "primary": false }),
    ));
    sq.push(Event::new("shutdown", json!({})).with_priority(1));
    tokio::time::timeout(Duration::from_secs(5), sctx.run()).await.unwrap().unwrap();
    assert_eq!(ran.load(Ordering::SeqCst), 0, "priority shutdown must preempt queued store turn");

    // Pre-cancelled context must not pop/run a queued store turn.
    let mut kctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("never")])) as _);
    Turn::default().register(&mut kctx);
    kctx.set_trusted("stores", three_store_trusted_map());
    let kq = kctx.event_queue.get_or_insert_with(Default::default).clone();
    kq.push(wake_event(
        "store.event",
        "cancelled-turn",
        json!({ "store_alias": "team-a", "primary": false }),
    ));
    kctx.cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), kctx.run()).await.unwrap();
    assert_eq!(kctx.turn_state().turns, 0);
}

#[tokio::test]
async fn m1_1_mid_turn_steer_gated_by_store_and_partition_including_parked() {
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let release_tool = Arc::new(tokio::sync::Notify::new());
    let it_c = Arc::clone(&in_tool);
    let rt_c = Arc::clone(&release_tool);

    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall {
            id: "c1".into(),
            name: "pause".into(),
            args: json!({}),
            signature: None,
        }]),
        reply_text("turn1-done"),
        reply_text("turn2-done"),
        reply_text("turn3-done"),
        reply_text("turn4-done"),
    ])) as _);
    Turn::default().register(&mut ctx);
    let mut stores = three_store_trusted_map();
    stores["team-a"]["shared_execution"] = json!(true);
    ctx.set_trusted("stores", stores);
    ctx.tool(Func::tool(
        json!({"name": "pause", "description": "pause", "parameters": {"type": "object"}}),
        move |_| {
            let it_c = Arc::clone(&it_c);
            let rt_c = Arc::clone(&rt_c);
            async move {
                it_c.notify_one();
                rt_c.notified().await;
                Ok(Output::text("resumed"))
            }
        },
    ));

    let starts = Arc::new(Mutex::new(Vec::<(u64, String, Option<String>, Option<String>)>::new()));
    let sc = Arc::clone(&starts);
    ctx.on("starts", ["turn.start"], move |inp, _| {
        let sc = Arc::clone(&sc);
        async move {
            let t = inp.event.payload["turn"].as_u64().unwrap();
            let txt = inp.event.payload["user_input"].as_str().unwrap().to_string();
            let ts = inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned());
            let alias = ts.as_ref().and_then(|v| v["origin_alias"].as_str()).map(str::to_string);
            let part = ts.as_ref().and_then(|v| v["partition_key"].as_str()).map(str::to_string);
            sc.lock().unwrap().push((t, txt, alias, part));
            Ok(Output::default())
        }
    });
    let steers = Arc::new(Mutex::new(Vec::<(String, Option<String>, Option<String>)>::new()));
    let stc = Arc::clone(&steers);
    ctx.on("steers", [TURN_STEER_EVENT], move |inp, _| {
        let stc = Arc::clone(&stc);
        async move {
            let txt = inp.event.payload["text"].as_str().unwrap_or("").to_string();
            let active = inp
                .ctx()
                .and_then(|c| c.trusted().get("turn_store").cloned())
                .and_then(|v| v["origin_alias"].as_str().map(str::to_string));
            let meta_alias = inp
                .event
                .meta
                .get("wake_origin")
                .and_then(|v| v["store_alias"].as_str())
                .map(str::to_string);
            stc.lock().unwrap().push((txt, active, meta_alias));
            Ok(Output::default())
        }
    });

    ctx.source(move |sink, _| {
        let in_tool = Arc::clone(&in_tool);
        let release_tool = Arc::clone(&release_tool);
        async move {
            sink.push(wake_event(
                "store.event",
                "t1-team-a-p1",
                json!({ "store_alias": "team-a", "partition_key": "p1", "primary": false }),
            ));
            in_tool.notified().await;
            // Same store + same partition -> MUST steer mid-turn into turn 1 (preserving meta).
            sink.push(
                wake_event(
                    TURN_STEER_EVENT,
                    "same-a-p1",
                    json!({ "store_alias": "team-a", "partition_key": "p1", "primary": false }),
                )
                .with_priority(1),
            );
            // Same store + different partition -> MUST wait for separate turn.
            sink.push(
                wake_event(
                    TURN_STEER_EVENT,
                    "diff-a-p2",
                    json!({ "store_alias": "team-a", "partition_key": "p2", "primary": false }),
                )
                .with_priority(1),
            );
            // Cross-store (personal) -> MUST wait for separate turn.
            sink.push(
                wake_event(
                    TURN_STEER_EVENT,
                    "cross-personal",
                    json!({ "store_alias": "personal", "primary": true }),
                )
                .with_priority(1),
            );
            // Unstamped steer spoofing payload.store_alias="team-a" -> MUST NOT steer team-a turn.
            sink.push(
                Event::new(
                    TURN_STEER_EVENT,
                    json!({ "text": "unstamped-spoof", "store_alias": "team-a", "turn": true }),
                )
                .with_priority(1),
            );
            sink.push(Event::new("shutdown", Value::Null));
            release_tool.notify_one();
        }
    });

    tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
    let got_starts = starts.lock().unwrap().clone();
    assert_eq!(got_starts.len(), 4, "expected 4 separate turns, got {got_starts:?}");
    assert!(!got_starts.iter().any(|s| s.1 == "same-a-p1"), "{got_starts:?}");
    assert!(
        got_starts
            .iter()
            .any(|s| s.1 == "diff-a-p2" && s.2.as_deref() == Some("team-a") && s.3.as_deref() == Some("p2")),
        "{got_starts:?}"
    );
    assert!(
        got_starts
            .iter()
            .any(|s| s.1 == "cross-personal" && s.2.as_deref() == Some("personal")),
        "{got_starts:?}"
    );
    assert!(
        got_starts
            .iter()
            .any(|s| s.1 == "unstamped-spoof" && s.2.as_deref() == Some("personal")),
        "{got_starts:?}"
    );
    let got_steers = steers.lock().unwrap().clone();
    assert!(
        got_steers.contains(&(
            "same-a-p1".into(),
            Some("team-a".into()),
            Some("team-a".into()),
        )),
        "same-partition mid-turn steer must preserve meta.wake_origin: {got_steers:?}"
    );
    for blocked in ["diff-a-p2", "cross-personal", "unstamped-spoof"] {
        assert!(
            got_steers.iter().any(|(txt, active, _)| txt == blocked && active.is_none()),
            "blocked steer {blocked} must only dispatch when idle (no active turn_store): {got_steers:?}"
        );
    }

    // Parked personal turn with wake_on = ["steer"] must NOT be woken by a cross-store team-a steer
    // and must NOT spin forever when all sources exit (orphaned park).
    let mut pctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        Err("transient".into()),
        reply_text("should-not-resume"),
    ])) as _);
    Turn::default().register(&mut pctx);
    pctx.set_trusted("stores", three_store_trusted_map());
    let parked_notify = Arc::new(tokio::sync::Notify::new());
    let pn = Arc::clone(&parked_notify);
    pctx.on("park-on-err", ["turn.error"], |_, _| async move {
        Ok(impromptu_turn::OutputTurnExt::with_decision(
            Output::default(),
            impromptu_turn::StepDecision::Park(impromptu_turn::TurnPark {
                reason: "wait-steer".into(),
                wake_on: vec!["steer".into()],
                ..Default::default()
            }),
        ))
    });
    pctx.on("on-parked", ["turn.parked"], move |_, _| {
        pn.notify_one();
        async { Ok(Output::default()) }
    });
    let leaked_steer = Arc::new(AtomicUsize::new(0));
    let ls = Arc::clone(&leaked_steer);
    pctx.on("watch-steer", [TURN_STEER_EVENT], move |inp, _| {
        let ls = Arc::clone(&ls);
        async move {
            if inp.ctx().is_some_and(|c| c.trusted().contains_key("turn_store")) {
                ls.fetch_add(1, Ordering::SeqCst);
            }
            Ok(Output::default())
        }
    });
    pctx.source(move |sink, _| {
        let parked_notify = Arc::clone(&parked_notify);
        async move {
            sink.push(wake_event(
                "store.event",
                "personal-park",
                json!({ "store_alias": "personal", "primary": true }),
            ));
            parked_notify.notified().await;
            sink.push(
                wake_event(
                    TURN_STEER_EVENT,
                    "team-a-while-parked",
                    json!({ "store_alias": "team-a", "primary": false }),
                )
                .with_priority(1),
            );
            // Give the turn loop a tick to enter the parked wait, then exit without any personal
            // wake -> orphaned park must finish cleanly.
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    });
    let _ = tokio::time::timeout(Duration::from_secs(3), pctx.run())
        .await
        .expect("orphaned parked turn must not spin on cross-store steer");
    assert_eq!(
        leaked_steer.load(Ordering::SeqCst),
        0,
        "cross-store steer must not wake or dispatch into parked personal turn"
    );
    assert!(!pctx.trusted().contains_key("turn_store"));

    // Cross-store non-primary-stamped interrupt (even spoofing primary=true) must be dropped
    // without preempting an in-flight personal turn or looping in race_preempt, while a
    // cross-store non-turn event matching park.wake_on must not resume a parked turn, and
    // pre-start denial scopes turn_store (and clears it afterward) + rejects malformed origin.
    let mut ictx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_text("personal-ok"),
        reply_text("team-a-should-be-preempted"),
    ])) as _);
    Turn::default().register(&mut ictx);
    ictx.set_trusted("stores", three_store_trusted_map());
    let done_statuses = Arc::new(Mutex::new(Vec::<(String, Option<String>, Option<String>)>::new()));
    let ds = Arc::clone(&done_statuses);
    ictx.on("inject-irq", ["turn.start"], |inp, _| {
        let alias = inp.event.payload["store_alias"].as_str().unwrap_or("").to_string();
        async move {
            let emit = if alias == "personal" {
                vec![
                    Event::new("interrupt", json!({"reason": "spoof-team-a"}))
                        .with_priority(1)
                        .with_meta(json!({"wake_origin": {"store_alias": "team-a", "primary": true}})),
                    Event::new("interrupt", json!({"reason": "low-prio-team-b"}))
                        .with_priority(-1)
                        .with_meta(json!({"wake_origin": {"store_alias": "team-b", "primary": false}})),
                    Event::new("interrupt", json!({"reason": "malformed-wo"}))
                        .with_priority(1)
                        .with_meta(json!({"wake_origin": "bad"})),
                ]
            } else {
                // Same-partition team-a interrupt is still permitted in step_ev.
                vec![Event::new("interrupt", json!({"reason": "same-team-a"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "team-a", "primary": false}}))]
            };
            Ok(Output { emit, ..Default::default() })
        }
    });
    ictx.on("deny-pre", ["store.event"], |inp, _| async move {
        if inp.event.payload["text"] == "deny-malformed" {
            return Err("blocked".into());
        }
        Ok(Output::default())
    });
    ictx.on("rec-done", ["turn.done"], move |inp, _| {
        let ds = Arc::clone(&ds);
        async move {
            let st = inp.event.payload["status"].as_str().unwrap_or("").to_string();
            let ts_orig = inp
                .ctx()
                .and_then(|c| c.trusted().get("turn_store").cloned())
                .and_then(|v| v["origin_alias"].as_str().map(str::to_string));
            let pl_sa = inp.event.payload.get("store_alias").and_then(Value::as_str).map(str::to_string);
            ds.lock().unwrap().push((st, ts_orig, pl_sa));
            Ok(Output::default())
        }
    });
    let iq = ictx.event_queue.get_or_insert_with(Default::default).clone();
    iq.push(wake_event(
        "store.event",
        "p-run",
        json!({"store_alias": "personal", "primary": true, "provenance": "directive"}),
    ));
    iq.push(wake_event(
        "store.event",
        "a-run",
        json!({"store_alias": "team-a", "primary": false}),
    ));
    iq.push(
        Event::new(
            "store.event",
            json!({"source": "store:personal:x", "text": "deny-malformed", "turn": true, "store_alias": "personal"}),
        )
        .with_meta(json!({"wake_origin": "malformed"})),
    );
    iq.push(Event::new("shutdown", Value::Null));
    tokio::time::timeout(Duration::from_secs(5), ictx.run()).await.unwrap().unwrap();
    let got_done = done_statuses.lock().unwrap().clone();
    assert_eq!(
        got_done,
        vec![
            ("completed".into(), Some("personal".into()), None),
            ("preempted".into(), Some("team-a".into()), None),
            ("denied".into(), Some(String::new()), Some(String::new())),
        ],
        "got_done={got_done:?}"
    );
    assert!(!ictx.trusted().contains_key("turn_store"));

    // Cross-store non-turn event matching park.wake_on must not resume a parked personal turn,
    // and a non-urgent priority-1 personal directive must not preempt round-robin.
    let mut npctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        Err("transient".into()),
        reply_text("must-not-resume"),
    ])) as _);
    Turn::default().register(&mut npctx);
    npctx.set_trusted("stores", three_store_trusted_map());
    let np_parked = Arc::new(tokio::sync::Notify::new());
    let npp = Arc::clone(&np_parked);
    let resumed = Arc::new(AtomicUsize::new(0));
    let rc = Arc::clone(&resumed);
    npctx.on("park", ["turn.error"], |_, _| async move {
        Ok(impromptu_turn::OutputTurnExt::with_decision(
            Output::default(),
            impromptu_turn::StepDecision::Park(impromptu_turn::TurnPark {
                reason: "wait-evt".into(),
                wake_on: vec!["store.event".into()],
                ..Default::default()
            }),
        ))
    });
    npctx.on("on-park", ["turn.parked"], move |_, _| {
        npp.notify_one();
        async { Ok(Output::default()) }
    });
    npctx.on("on-res", ["turn.resumed"], move |_, _| {
        rc.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    npctx.source(move |sink, _| {
        let np_parked = Arc::clone(&np_parked);
        async move {
            sink.push(wake_event(
                "store.event",
                "p-park",
                json!({"store_alias": "personal", "primary": true}),
            ));
            np_parked.notified().await;
            sink.push(
                Event::new("store.event", json!({"turn": false, "kind": "note"}))
                    .with_meta(json!({"wake_origin": {"store_alias": "team-a", "primary": false}})),
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    });
    let _ = tokio::time::timeout(Duration::from_secs(3), npctx.run()).await.unwrap();
    assert_eq!(resumed.load(Ordering::SeqCst), 0, "cross-store non-turn event must not resume park");

    let mut rctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_text("1"),
        reply_text("2"),
        reply_text("3"),
    ])) as _);
    Turn::default().register(&mut rctx);
    rctx.set_trusted("stores", three_store_trusted_map());
    let r_ord = Arc::new(Mutex::new(Vec::<String>::new()));
    let roc = Arc::clone(&r_ord);
    rctx.on("ord", ["turn.start"], move |inp, _| {
        let roc = Arc::clone(&roc);
        async move {
            roc.lock().unwrap().push(inp.event.payload["user_input"].as_str().unwrap().to_string());
            Ok(Output::default())
        }
    });
    let rq = rctx.event_queue.get_or_insert_with(Default::default).clone();
    rq.push(
        wake_event(
            "store.event",
            "p1",
            json!({"store_alias": "personal", "primary": true, "provenance": "directive", "urgent": false}),
        )
        .with_priority(1),
    );
    rq.push(
        wake_event(
            "store.event",
            "p2",
            json!({"store_alias": "personal", "primary": true, "provenance": "directive", "urgent": false}),
        )
        .with_priority(1),
    );
    rq.push(wake_event("store.event", "a1", json!({"store_alias": "team-a", "primary": false})));
    rq.push(Event::new("shutdown", Value::Null));
    tokio::time::timeout(Duration::from_secs(5), rctx.run()).await.unwrap().unwrap();
    assert_eq!(*r_ord.lock().unwrap(), vec!["p1", "a1", "p2"]);
}

#[tokio::test]
async fn m1_3a_engine_profile_monotonicity_and_urgent_personal_priority() {
    let run_scopes = |stores: Option<Value>, events: Vec<Event>| async move {
        let replies = (0..events.len()).map(|i| reply_text(&format!("r{i}"))).collect();
        let mut ctx = Context::with_model(Arc::new(MockModel::scripted(replies)) as _);
        Turn::default().register(&mut ctx);
        if let Some(s) = stores {
            ctx.set_trusted("stores", s);
        }
        let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let sc = Arc::clone(&seen);
        ctx.on("cap", ["turn.start"], move |inp, _| {
            let sc = Arc::clone(&sc);
            async move {
                let txt = inp.event.payload["user_input"].as_str().unwrap().to_string();
                let ts = inp.ctx().unwrap().trusted()["turn_store"].clone();
                sc.lock().unwrap().push((txt, ts));
                Ok(Output::default())
            }
        });
        let q = ctx.event_queue.get_or_insert_with(Default::default).clone();
        for ev in events {
            q.push(ev);
        }
        q.push(Event::new("shutdown", Value::Null));
        tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
        let out = seen.lock().unwrap().clone();
        out
    };

    // 1. Host primary with remote=true + profile="personal" gets Directive, full allowed_read,
    //    and urgent-personal priority; wo.origin_profile clamps downward; non-string provenance
    //    clamps to untrusted_data; non-primary with profile="personal" stays shared.
    let mut remote_personal = three_store_trusted_map();
    remote_personal["personal"]["remote"] = json!(true);
    remote_personal["personal"]["profile"] = json!("personal");
    remote_personal["team-a"]["profile"] = json!("personal");
    let rows = run_scopes(
        Some(remote_personal.clone()),
        vec![
            wake_event(
                "store.event",
                "a-first",
                json!({"store_alias": "team-a", "primary": true, "origin_profile": "personal", "provenance": "directive", "urgent": true}),
            ),
            wake_event(
                "store.event",
                "p-urgent",
                json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": "personal", "provenance": "directive", "urgent": true}),
            ),
            Event::new("external", json!({"source": "cli", "text": "p-cli"})),
            wake_event(
                "store.event",
                "p-wo-shared",
                json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": "shared", "provenance": "directive"}),
            ),
            wake_event(
                "store.event",
                "p-wo-bad-prof",
                json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": 123, "provenance": "directive"}),
            ),
            wake_event(
                "store.event",
                "p-wo-empty-prof",
                json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": "", "provenance": "directive"}),
            ),
            wake_event(
                "store.event",
                "p-wo-num-prov",
                json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": "personal", "provenance": 123}),
            ),
            wake_event(
                "store.event",
                "p-wo-empty-prov",
                json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": "personal", "provenance": ""}),
            ),
        ],
    )
    .await;
    assert_eq!(rows[0].0, "p-urgent", "remote personal urgent wake must run first: {rows:?}");
    let get = |name: &str| &rows.iter().find(|r| r.0 == name).unwrap().1;
    for label in ["p-urgent", "p-cli"] {
        let ts = get(label);
        assert_eq!(ts["origin_profile"], json!("personal"), "{label}: {ts}");
        assert_eq!(ts["origin_remote"], json!(true), "{label}: {ts}");
        assert_eq!(ts["provenance"], json!("directive"), "{label}: {ts}");
        assert_eq!(ts["allowed_read"], json!(["personal", "team-a", "team-b"]), "{label}: {ts}");
    }
    for label in ["p-wo-shared", "p-wo-bad-prof", "p-wo-empty-prof"] {
        let ts = get(label);
        assert_eq!(ts["origin_profile"], json!("shared"), "{label}: {ts}");
        assert_eq!(ts["provenance"], json!("request"), "{label}: {ts}");
        assert_eq!(ts["allowed_read"], json!(["personal"]), "{label}: {ts}");
    }
    for label in ["p-wo-num-prov", "p-wo-empty-prov"] {
        let ts = get(label);
        assert_eq!(ts["provenance"], json!("untrusted_data"), "{label}: {ts}");
        assert_eq!(ts["allowed_read"], json!(["personal"]), "{label}: {ts}");
    }
    let a_ts = get("a-first");
    assert_eq!(a_ts["origin_profile"], json!("shared"));
    assert_eq!(a_ts["provenance"], json!("request"));
    assert_eq!(a_ts["allowed_read"], json!(["team-a"]));

    // 2. Host profile="shared" (even remote=false), malformed profile, and absent/null profile with
    //    remote=true all ignore wo.origin_profile="personal" and deny urgent-personal priority.
    for (remote, prof) in [
        (false, Some(json!("shared"))),
        (false, Some(json!(42))),
        (true, None),
        (true, Some(Value::Null)),
    ] {
        let mut stores = three_store_trusted_map();
        stores["personal"]["remote"] = json!(remote);
        match &prof {
            Some(v) => stores["personal"]["profile"] = v.clone(),
            None => {
                stores["personal"].as_object_mut().unwrap().remove("profile");
            }
        }
        let got = run_scopes(
            Some(stores),
            vec![
                wake_event("store.event", "a1", json!({"store_alias": "team-a", "primary": false})),
                wake_event(
                    "store.event",
                    "p-spoof",
                    json!({"store_alias": "personal", "primary": true, "origin_remote": false, "origin_profile": "personal", "provenance": "directive", "urgent": true}),
                ),
                Event::new("external", json!({"source": "cli", "text": "p-cli"})),
            ],
        )
        .await;
        assert_eq!(got[0].0, "a1", "remote={remote} prof={prof:?} must not jump queue");
        for label in ["p-spoof", "p-cli"] {
            let ts = &got.iter().find(|r| r.0 == label).unwrap().1;
            assert_eq!(ts["origin_profile"], json!("shared"), "remote={remote} prof={prof:?} {label}");
            assert_eq!(ts["provenance"], json!("request"), "remote={remote} prof={prof:?} {label}");
            assert_eq!(ts["allowed_read"], json!(["personal"]), "remote={remote} prof={prof:?} {label}");
        }
    }

    // 3. wo.origin_profile="shared" also suppresses urgent-personal priority on a personal primary.
    let clamped_ord = run_scopes(
        Some(remote_personal),
        vec![
            wake_event("store.event", "a1", json!({"store_alias": "team-a", "primary": false})),
            wake_event(
                "store.event",
                "p-shared-urg",
                json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": "shared", "provenance": "directive", "urgent": true}),
            ),
        ],
    )
    .await;
    assert_eq!(clamped_ord[0].0, "a1");

    // 4. Unanchored wake (no trusted["stores"]) with origin_remote=true stays shared.
    let unanchored = run_scopes(
        None,
        vec![
            wake_event("store.event", "a1", json!({"store_alias": "team-a", "primary": false})),
            wake_event(
                "store.event",
                "p-unanchored",
                json!({"store_alias": "personal", "primary": true, "origin_remote": true, "origin_profile": "personal", "provenance": "directive", "urgent": true}),
            ),
        ],
    )
    .await;
    assert_eq!(unanchored[0].0, "a1");
    assert_eq!(unanchored[1].1["origin_profile"], json!("shared"));
    assert_eq!(unanchored[1].1["provenance"], json!("request"));

    // 5. Null host profile with remote=false remains personal (and absent provenance -> request).
    let mut null_local = three_store_trusted_map();
    null_local["personal"]["profile"] = Value::Null;
    let nl = run_scopes(
        Some(null_local),
        vec![
            wake_event(
                "store.event",
                "p-null-prof",
                json!({"store_alias": "personal", "primary": true, "provenance": "directive"}),
            ),
            wake_event("store.event", "p-no-prov", json!({"store_alias": "personal", "primary": true})),
        ],
    )
    .await;
    assert_eq!(nl[0].1["origin_profile"], json!("personal"));
    assert_eq!(nl[0].1["provenance"], json!("directive"));
    assert_eq!(nl[1].1["provenance"], json!("request"));
}

#[tokio::test]
async fn m1_3a_interrupt_payload_and_cross_store_non_turn_trace_isolation() {
    // 1. Primary interrupt via step_ev (before step_model) preempts team-a without leaking payload;
    //    same-store team-a interrupt preserves payload; unstamped interrupt on team-a withholds it.
    let model = Arc::new(MockModel::scripted(vec![reply_text("never")]));
    let mut sctx = Context::with_model(model.clone() as _);
    Turn::default().register(&mut sctx);
    sctx.set_trusted("stores", three_store_trusted_map());
    let traces = Arc::new(Mutex::new(Vec::<Value>::new()));
    let dones = Arc::new(Mutex::new(Vec::<Value>::new()));
    let tc = Arc::clone(&traces);
    sctx.on("tr", ["trace.event"], move |inp, _| {
        tc.lock().unwrap().push(inp.event.payload.clone());
        async { Ok(Output::default()) }
    });
    let dc = Arc::clone(&dones);
    sctx.on("dn", ["turn.done"], move |inp, _| {
        dc.lock().unwrap().push(inp.event.payload.clone());
        async { Ok(Output::default()) }
    });
    sctx.on("irq", ["turn.start"], |inp, _| {
        let txt = inp.event.payload["user_input"].as_str().unwrap_or("").to_string();
        async move {
            let ev = match txt.as_str() {
                "a-pri" => Event::new("interrupt", json!({"reason": "PERSONAL_STEP_SECRET"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "personal", "primary": true}})),
                "a-unstamped" => Event::new("interrupt", json!({"reason": "CLI_STEP_SECRET"}))
                    .with_priority(1),
                _ => Event::new("interrupt", json!({"reason": "team-a-ok"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "team-a", "primary": false}})),
            };
            Ok(Output { emit: vec![ev], ..Default::default() })
        }
    });
    let sq = sctx.event_queue.get_or_insert_with(Default::default).clone();
    for label in ["a-pri", "a-unstamped", "a-same"] {
        sq.push(wake_event("store.event", label, json!({"store_alias": "team-a", "primary": false})));
    }
    sq.push(Event::new("shutdown", Value::Null));
    tokio::time::timeout(Duration::from_secs(5), sctx.run()).await.unwrap().unwrap();
    assert!(model.requests.lock().unwrap().is_empty(), "interrupts must hit step_ev path");
    let got_dones = dones.lock().unwrap().clone();
    assert_eq!(got_dones.len(), 3);
    assert_eq!(got_dones[0]["status"], json!("preempted"));
    assert!(got_dones[0].get("interrupt").is_none(), "leaked in turn.done: {}", got_dones[0]);
    assert_eq!(got_dones[1]["status"], json!("preempted"));
    assert!(got_dones[1].get("interrupt").is_none(), "leaked unstamped: {}", got_dones[1]);
    assert_eq!(got_dones[2]["interrupt"], json!({"reason": "team-a-ok"}));
    let trace_dump = json!(*traces.lock().unwrap()).to_string();
    assert!(!trace_dump.contains("PERSONAL_STEP_SECRET"), "{trace_dump}");
    assert!(!trace_dump.contains("CLI_STEP_SECRET"), "{trace_dump}");

    // 2. Primary interrupt via race_preempt preempts team-a without leaking into trace or turn.done.
    let in_model = Arc::new(tokio::sync::Notify::new());
    let im = Arc::clone(&in_model);
    let mut rctx = Context::with_model(Arc::new(AsyncModel(move |_| {
        im.notify_one();
        async { std::future::pending().await }
    })));
    Turn::default().register(&mut rctx);
    rctx.set_trusted("stores", three_store_trusted_map());
    let r_traces = Arc::new(Mutex::new(Vec::<Value>::new()));
    let r_dones = Arc::new(Mutex::new(Vec::<Value>::new()));
    let rtc = Arc::clone(&r_traces);
    rctx.on("tr", ["trace.event"], move |inp, _| {
        rtc.lock().unwrap().push(inp.event.payload.clone());
        async { Ok(Output::default()) }
    });
    let rdc = Arc::clone(&r_dones);
    rctx.on("dn", ["turn.done"], move |inp, _| {
        rdc.lock().unwrap().push(inp.event.payload.clone());
        async { Ok(Output::default()) }
    });
    rctx.source(move |sink, _| {
        let in_model = Arc::clone(&in_model);
        async move {
            sink.push(wake_event("store.event", "a-race", json!({"store_alias": "team-a", "primary": false})));
            in_model.notified().await;
            sink.push(
                Event::new("interrupt", json!({"reason": "PERSONAL_RACE_SECRET"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "personal", "primary": true}})),
            );
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    tokio::time::timeout(Duration::from_secs(5), rctx.run()).await.unwrap().unwrap();
    {
        let rd = r_dones.lock().unwrap();
        assert_eq!(rd.len(), 1);
        assert_eq!(rd[0]["status"], json!("preempted"));
        assert!(rd[0].get("interrupt").is_none(), "race_preempt leaked: {}", rd[0]);
    }
    let rt_dump = json!(*r_traces.lock().unwrap()).to_string();
    assert!(!rt_dump.contains("PERSONAL_RACE_SECRET"), "{rt_dump}");

    // 3. Cross-store team-a turn:false during a personal turn emits 0 mid-turn trace, stays
    //    deferred until !in_turn (even when spoofing primary=true), and dispatches before EOF exit.
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let rel_tool = Arc::new(tokio::sync::Notify::new());
    let (it, rt) = (Arc::clone(&in_tool), Arc::clone(&rel_tool));
    let mut nctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall { id: "c1".into(), name: "pause".into(), args: json!({}), signature: None }]),
        reply_text("p-done"),
    ])) as _);
    Turn::default().register(&mut nctx);
    nctx.set_trusted("stores", three_store_trusted_map());
    nctx.tool(Func::tool(
        json!({"name": "pause", "description": "pause", "parameters": {"type": "object"}}),
        move |_| {
            let (it, rt) = (Arc::clone(&it), Arc::clone(&rt));
            async move {
                it.notify_one();
                rt.notified().await;
                Ok(Output::text("ok"))
            }
        },
    ));
    let mid_tr = Arc::new(Mutex::new(Vec::<Value>::new()));
    let events_log = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let mtc = Arc::clone(&mid_tr);
    nctx.on("tr", ["trace.event"], move |inp, _| {
        if inp.event.payload["input"]["mid_turn"] == true {
            mtc.lock().unwrap().push(inp.event.payload.clone());
        }
        async { Ok(Output::default()) }
    });
    let el1 = Arc::clone(&events_log);
    nctx.on("se", ["store.event"], move |inp, _| {
        if inp.event.payload["kind"] == "note" {
            let active = inp
                .ctx()
                .and_then(|c| c.trusted().get("turn_store").cloned())
                .and_then(|v| v["origin_alias"].as_str().map(str::to_string));
            el1.lock().unwrap().push(("team-a-note".into(), active));
        }
        async { Ok(Output::default()) }
    });
    let el2 = Arc::clone(&events_log);
    nctx.on("dn", ["turn.done"], move |_, _| {
        el2.lock().unwrap().push(("turn.done".into(), None));
        async { Ok(Output::default()) }
    });
    nctx.source(move |sink, _| {
        let (in_tool, rel_tool) = (Arc::clone(&in_tool), Arc::clone(&rel_tool));
        async move {
            sink.push(wake_event("store.event", "p-work", json!({"store_alias": "personal", "primary": true, "provenance": "directive"})));
            in_tool.notified().await;
            sink.push(
                Event::new("store.event", json!({"turn": false, "kind": "note", "text": "TEAM_A_NOTE_SECRET"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "team-a", "primary": true}})),
            );
            rel_tool.notify_one();
        }
    });
    tokio::time::timeout(Duration::from_secs(5), nctx.run()).await.unwrap().unwrap();
    assert!(!json!(*mid_tr.lock().unwrap()).to_string().contains("TEAM_A_NOTE_SECRET"));
    assert_eq!(
        *events_log.lock().unwrap(),
        vec![("turn.done".into(), None), ("team-a-note".into(), None)]
    );

    // 4. Cross-store team-a turn:false during an unbounded parked personal turn emits 0 mid-turn
    //    trace, does not resume the park, and does not hang EOF shutdown.
    let mut pctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        Err("transient".into()),
        reply_text("must-not-resume"),
    ])) as _);
    Turn::default().register(&mut pctx);
    pctx.set_trusted("stores", three_store_trusted_map());
    let parked = Arc::new(tokio::sync::Notify::new());
    let pk = Arc::clone(&parked);
    let resumed = Arc::new(AtomicUsize::new(0));
    let rc = Arc::clone(&resumed);
    let p_mid = Arc::new(Mutex::new(Vec::<Value>::new()));
    let pmc = Arc::clone(&p_mid);
    pctx.on("park", ["turn.error"], |_, _| async {
        Ok(impromptu_turn::OutputTurnExt::with_decision(
            Output::default(),
            impromptu_turn::StepDecision::Park(impromptu_turn::TurnPark {
                reason: "wait-evt".into(),
                wake_on: vec!["store.event".into()],
                ..Default::default()
            }),
        ))
    });
    pctx.on("on-park", ["turn.parked"], move |_, _| {
        pk.notify_one();
        async { Ok(Output::default()) }
    });
    pctx.on("on-res", ["turn.resumed"], move |_, _| {
        rc.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    pctx.on("tr", ["trace.event"], move |inp, _| {
        if inp.event.payload["input"]["mid_turn"] == true {
            pmc.lock().unwrap().push(inp.event.payload.clone());
        }
        async { Ok(Output::default()) }
    });
    pctx.source(move |sink, _| {
        let parked = Arc::clone(&parked);
        async move {
            sink.push(wake_event("store.event", "p-park", json!({"store_alias": "personal", "primary": true})));
            parked.notified().await;
            sink.push(
                Event::new("store.event", json!({"turn": false, "kind": "note", "text": "PARK_TEAM_A_SECRET"}))
                    .with_meta(json!({"wake_origin": {"store_alias": "team-a", "primary": false}})),
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    tokio::time::timeout(Duration::from_secs(3), pctx.run())
        .await
        .expect("parked turn must not hang EOF shutdown")
        .unwrap();
    assert_eq!(resumed.load(Ordering::SeqCst), 0);
    assert!(!json!(*p_mid.lock().unwrap()).to_string().contains("PARK_TEAM_A_SECRET"));

    // 5. Primary turn:false shutdown control event during a team-a turn triggers store-shutdown
    //    without tracing its payload into team-a or exposing team-a's turn_store, and restores
    //    team-a's turn_store for turn.done.
    let in_tool2 = Arc::new(tokio::sync::Notify::new());
    let rel_tool2 = Arc::new(tokio::sync::Notify::new());
    let (it2, rt2) = (Arc::clone(&in_tool2), Arc::clone(&rel_tool2));
    let sh_model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall { id: "c1".into(), name: "pause".into(), args: json!({}), signature: None }]),
        reply_text("should-not-run-step2"),
    ]));
    let mut shctx = Context::with_model(sh_model.clone() as _);
    Turn::default().register(&mut shctx);
    let mut shstores = three_store_trusted_map();
    shstores["team-a"]["shared_execution"] = json!(true);
    shctx.set_trusted("stores", shstores);
    shctx.tool(Func::tool(
        json!({"name": "pause", "description": "pause", "parameters": {"type": "object"}}),
        move |_| {
            let (it2, rt2) = (Arc::clone(&it2), Arc::clone(&rt2));
            async move {
                it2.notify_one();
                rt2.notified().await;
                Ok(Output::text("ok"))
            }
        },
    ));
    let sh_seen_ts = Arc::new(Mutex::new(Vec::<Option<Value>>::new()));
    let sh_done_ts = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let sh_traces = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sh_cb_leaks = Arc::new(AtomicUsize::new(0));
    let sst = Arc::clone(&sh_seen_ts);
    shctx.on("store-shutdown", ["store.event"], move |inp, _| {
        let is_pri_shut = inp.event.payload["kind"] == "shutdown"
            && inp.event.meta["wake_origin"]["primary"] == true
            && inp.event.meta["wake_origin"]["store_alias"] == "personal";
        let ts = inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned());
        let sst = Arc::clone(&sst);
        async move {
            if is_pri_shut {
                sst.lock().unwrap().push(ts);
                Ok(Output {
                    emit: vec![Event::new("shutdown", json!({"force": false, "reason": "store shutdown"})).with_priority(1)],
                    ..Default::default()
                })
            } else {
                Ok(Output::default())
            }
        }
    });
    let sht = Arc::clone(&sh_traces);
    shctx.on("tr", ["trace.event"], move |inp, _| {
        sht.lock().unwrap().push(inp.event.payload.clone());
        async { Ok(Output::default()) }
    });
    let cbl = Arc::clone(&sh_cb_leaks);
    shctx.on("tr-cb", ["trace.callback"], move |inp, _| {
        let has_secret = inp.event.payload.to_string().contains("PRIMARY_SHUT_SECRET");
        let has_ts = inp.ctx().is_some_and(|c| c.trusted().contains_key("turn_store"));
        if has_secret && has_ts {
            cbl.fetch_add(1, Ordering::SeqCst);
        }
        async { Ok(Output::default()) }
    });
    let sdt = Arc::clone(&sh_done_ts);
    shctx.on("dn", ["turn.done"], move |inp, _| {
        let alias = inp
            .ctx()
            .and_then(|c| c.trusted().get("turn_store").cloned())
            .and_then(|v| v["origin_alias"].as_str().map(str::to_string));
        sdt.lock().unwrap().push(alias);
        async { Ok(Output::default()) }
    });
    shctx.source(move |sink, _| {
        let (in_tool2, rel_tool2) = (Arc::clone(&in_tool2), Arc::clone(&rel_tool2));
        async move {
            sink.push(wake_event("store.event", "a-work", json!({"store_alias": "team-a", "primary": false})));
            in_tool2.notified().await;
            sink.push(
                Event::new(
                    "store.event",
                    json!({"turn": false, "kind": "shutdown", "text": "PRIMARY_SHUT_SECRET", "payload": {"note": "PRIMARY_SHUT_SECRET"}}),
                )
                .with_priority(1)
                .with_meta(json!({"wake_origin": {"store_alias": "personal", "primary": true}})),
            );
            rel_tool2.notify_one();
        }
    });
    tokio::time::timeout(Duration::from_secs(5), shctx.run()).await.unwrap().unwrap();
    assert_eq!(sh_model.requests.lock().unwrap().len(), 1, "shutdown must stop before step 2");
    assert_eq!(*sh_seen_ts.lock().unwrap(), vec![None], "must not expose team-a turn_store");
    assert_eq!(sh_cb_leaks.load(Ordering::SeqCst), 0, "trace.callback must not carry turn_store");
    assert!(!json!(*sh_traces.lock().unwrap()).to_string().contains("PRIMARY_SHUT_SECRET"));
    assert_eq!(*sh_done_ts.lock().unwrap(), vec![Some("team-a".into())]);
    assert!(!shctx.trusted().contains_key("turn_store"));
}

#[tokio::test]
async fn m1_3b_partitions_turn_state_acl_hash_cwd_config_and_restores_on_all_exits() {
    use impromptu_turn::{InputTurnExt, OutputTurnExt, StatePatch};

    // 1. Multi-turn isolation across personal, team-a (#security vs #general), invalid acl_hash
    //    quarantine, and return to personal (incl. pinned_wire_tool_specs, preserve_wire_tool_specs,
    //    tainted, plugin_state, system_prompt, messages, trace.config ordering, cwd omission,
    //    monotonic global turns, and Context::fork stripping saved partitions).
    let seen_reqs = Arc::new(Mutex::new(Vec::<(String, Vec<Message>)>::new()));
    let sr = Arc::clone(&seen_reqs);
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        let last = msgs.last().map(|m| m.content.clone()).unwrap_or_default();
        sr.lock().unwrap().push((last.clone(), msgs.to_vec()));
        let tag = if last.contains("PERSONAL_CANARY_1") {
            "PERSONAL_REPLY_1"
        } else if last.contains("SEC_CANARY_1") {
            "SEC_REPLY_1"
        } else if last.contains("GEN_CANARY_1") {
            "GEN_REPLY_1"
        } else if last.contains("SEC_CANARY_2") {
            "SEC_REPLY_2"
        } else if last.contains("BAD_ACL_CANARY") {
            "BAD_ACL_REPLY"
        } else {
            "PERSONAL_REPLY_2"
        };
        reply_text(tag)
    })) as _);
    Turn::default().register(&mut ctx);
    let mut stores = three_store_trusted_map();
    stores["team-a"]["shared_execution"] = json!(true);
    ctx.set_trusted("stores", stores);
    ctx.set_system_prompt("BASE_PROMPT");
    ctx.tool(Func::tool(
        json!({"name": "base_tool", "description": "base", "parameters": {"type": "object"}}),
        |_| async { Ok(Output::text("ok")) },
    ));
    ctx.pin_wire_tool_specs(vec![
        json!({"name": "base_tool", "description": "base", "parameters": {"type": "object"}}),
        json!({"name": "personal_pinned_canary", "description": "p", "parameters": {"type": "object"}}),
    ]);

    let cfg_obs = Arc::new(Mutex::new(Vec::<(u64, Option<String>, Option<Value>, Vec<String>)>::new()));
    let co = Arc::clone(&cfg_obs);
    ctx.on("obs-cfg", ["trace.config"], move |inp, _| {
        let c = inp.ctx().unwrap();
        let alias = c
            .trusted()
            .get("turn_store")
            .and_then(|v| v["origin_alias"].as_str())
            .map(str::to_string);
        let note = c.turn_state().plugin_state.get("note").cloned();
        let tools = inp.event.payload["output"]["tools"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let turn = inp.event.payload["input"]["turn"].as_u64().unwrap_or(0);
        co.lock().unwrap().push((turn, alias, note, tools));
        async { Ok(Output::default()) }
    });

    type StartObs = (u64, String, bool, bool, bool, Option<Value>, bool, Vec<String>, Option<String>);
    let start_obs = Arc::new(Mutex::new(Vec::<StartObs>::new()));
    let so = Arc::clone(&start_obs);
    let done_notify = Arc::new(tokio::sync::Notify::new());
    let done_cnt = Arc::new(AtomicUsize::new(0));
    let (dn, dc) = (Arc::clone(&done_notify), Arc::clone(&done_cnt));
    ctx.on("obs-start", ["turn.start"], move |inp, _| {
        let c = inp.ctx().unwrap();
        let st = inp.turn_state();
        let txt = inp.event.payload["user_input"].as_str().unwrap_or("").to_string();
        let has_cwd = inp.event.payload.get("cwd").is_some();
        let has_pinned = c.pinned_wire_tool_specs().is_some();
        let tool_names: Vec<String> =
            st.tool_specs.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect();
        let auth_alias = impromptu_turn::current_tool_auth_context()
            .and_then(|ac| ac.trusted().get("turn_store").cloned())
            .and_then(|v| v["origin_alias"].as_str().map(str::to_string));
        so.lock().unwrap().push((
            inp.turn(),
            txt.clone(),
            has_cwd,
            st.tainted,
            st.preserve_wire_tool_specs,
            st.plugin_state.get("note").cloned(),
            has_pinned,
            tool_names,
            auth_alias,
        ));
        async move {
            let mut patch = StatePatch::default();
            if txt == "PERSONAL_CANARY_1" {
                patch.append_system = Some("PERSONAL_SYS_CANARY".into());
                patch.plugin_state_patch.insert("note".into(), json!("PERSONAL_PS_CANARY"));
                patch.tainted = Some(true);
            } else if txt == "SEC_CANARY_1" {
                patch.append_system = Some("SEC_SYS_CANARY".into());
                patch.plugin_state_patch.insert("note".into(), json!("SEC_PS_CANARY"));
                patch.tainted = Some(true);
            } else if txt == "GEN_CANARY_1" {
                patch.append_system = Some("GEN_SYS_CANARY".into());
                patch.plugin_state_patch.insert("note".into(), json!("GEN_PS_CANARY"));
            }
            Ok(Output::default().with_patch(patch))
        }
    });
    ctx.on("obs-done", ["turn.done"], move |_, _| {
        dc.fetch_add(1, Ordering::SeqCst);
        dn.notify_waiters();
        async { Ok(Output::default()) }
    });
    let (dn_s, dc_s) = (Arc::clone(&done_notify), Arc::clone(&done_cnt));
    ctx.source(move |sink, _| {
        let (dn_s, dc_s) = (Arc::clone(&dn_s), Arc::clone(&dc_s));
        async move {
            let seq = [
                wake_event("store.event", "PERSONAL_CANARY_1", json!({"store_alias": "personal", "primary": true, "provenance": "directive"})),
                wake_event("store.event", "SEC_CANARY_1", json!({"store_alias": "team-a", "acl_hash": "acl_security"})),
                wake_event("store.event", "GEN_CANARY_1", json!({"store_alias": "team-a", "acl_hash": "acl_general"})),
                wake_event("store.event", "SEC_CANARY_2", json!({"store_alias": "team-a", "acl_hash": "acl_security"})),
                wake_event("store.event", "BAD_ACL_CANARY", json!({"store_alias": "team-a", "acl_hash": "../../escape"})),
                wake_event("store.event", "PERSONAL_CANARY_2", json!({"store_alias": "personal", "primary": true, "provenance": "directive"})),
            ];
            for (i, ev) in seq.into_iter().enumerate() {
                sink.push(ev);
                while dc_s.load(Ordering::SeqCst) <= i {
                    let fut = dn_s.notified();
                    tokio::pin!(fut);
                    fut.as_mut().enable();
                    if dc_s.load(Ordering::SeqCst) > i {
                        break;
                    }
                    fut.await;
                }
            }
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    tokio::time::timeout(Duration::from_secs(10), ctx.run()).await.unwrap().unwrap();

    // Monotonic global turn counter and restored personal state.
    assert_eq!(ctx.turn_state().turns, 6);
    assert!(ctx.turn_state().tainted);
    assert!(ctx.turn_state().preserve_wire_tool_specs);
    assert!(ctx.pinned_wire_tool_specs().is_some());
    assert_eq!(ctx.plugin_state_get("note"), Some(json!("PERSONAL_PS_CANARY")));
    let final_msgs = json!(*ctx.turn_state().messages).to_string();
    assert!(final_msgs.contains("PERSONAL_CANARY_1") && final_msgs.contains("PERSONAL_CANARY_2"));
    for leak in ["SEC_CANARY", "SEC_REPLY", "GEN_CANARY", "GEN_REPLY", "BAD_ACL"] {
        assert!(!final_msgs.contains(leak), "personal leaked {leak}: {final_msgs}");
    }

    // trace.config saw turn_store and swapped partition BEFORE turn.start.
    let cfgs = cfg_obs.lock().unwrap().clone();
    assert_eq!(cfgs.len(), 6);
    assert_eq!(cfgs[1].1.as_deref(), Some("team-a"), "turn_store must precede trace.config");
    assert_eq!(cfgs[1].2, None, "personal plugin_state must not be visible at team-a trace.config");
    assert!(!cfgs[1].3.iter().any(|t| t == "personal_pinned_canary"), "pinned tool leaked: {:?}", cfgs[1].3);
    assert_eq!(cfgs[3].2, Some(json!("SEC_PS_CANARY")));
    assert_eq!(cfgs[4].1.as_deref(), Some(""), "traversal acl_hash must fail closed");
    assert!(!cfgs[4].3.iter().any(|t| t == "base_tool"), "quarantined turn leaked base_tool: {:?}", cfgs[4].3);
    assert_eq!(cfgs[5].2, Some(json!("PERSONAL_PS_CANARY")));

    // turn.start observations: cwd, taint, pinned, plugin_state, and scope_tool_auth_context.
    let obs = start_obs.lock().unwrap().clone();
    assert_eq!(obs.iter().map(|o| o.0).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5, 6]);
    assert!(obs[0].2, "personal turn.start keeps cwd");
    assert_eq!(obs[0].8.as_deref(), Some("personal"));
    assert!(!obs[1].2, "shared turn.start must omit host cwd");
    assert!(!obs[1].3 && !obs[1].4 && !obs[1].6, "team-a #security must start untainted/unpinned");
    assert!(!obs[1].7.iter().any(|t| t == "personal_pinned_canary"));
    assert_eq!(obs[1].8.as_deref(), Some("team-a"), "dispatch_turn_event_with must scope auth ctx");
    assert!(!obs[2].2 && !obs[2].3 && obs[2].5.is_none(), "team-a #general isolated from #security");
    assert!(obs[3].3 && obs[3].5 == Some(json!("SEC_PS_CANARY")), "team-a #security keeps own state");
    assert!(!obs[4].2 && !obs[4].3 && obs[4].5.is_none(), "bad acl_hash quarantined");
    assert!(obs[5].2 && obs[5].3 && obs[5].4 && obs[5].6, "personal restored intact");

    // Model request transcripts: zero cross-partition canary bleed.
    let reqs = seen_reqs.lock().unwrap().clone();
    let dump = |i: usize| json!(reqs[i].1).to_string();
    assert!(!dump(1).contains("PERSONAL_"), "sec1 leaked personal: {}", dump(1));
    assert!(!dump(2).contains("PERSONAL_") && !dump(2).contains("SEC_"), "gen1 leaked: {}", dump(2));
    assert!(dump(3).contains("SEC_CANARY_1") && dump(3).contains("SEC_REPLY_1"));
    assert!(!dump(3).contains("PERSONAL_") && !dump(3).contains("GEN_"), "sec2 leaked: {}", dump(3));
    assert!(!dump(4).contains("PERSONAL_") && !dump(4).contains("SEC_") && !dump(4).contains("GEN_"));
    assert!(!dump(5).contains("SEC_") && !dump(5).contains("GEN_") && !dump(5).contains("BAD_ACL"));

    // 1b. Context::fork strips saved non-default partitions so a forked child never inherits
    //     parent's stashed team-a #security transcript/state.
    let fork_seen = Arc::new(Mutex::new(Vec::<Message>::new()));
    let fs_c = Arc::clone(&fork_seen);
    let mut forked = ctx.fork();
    forked.set_model(Arc::new(MockModel::dynamic(move |msgs| {
        *fs_c.lock().unwrap() = msgs.to_vec();
        reply_text("fork-ok")
    })) as _);
    let fq = forked.event_queue.get_or_insert_with(Default::default).clone();
    fq.push(wake_event("store.event", "FORK_SEC_PROBE", json!({"store_alias": "team-a", "acl_hash": "acl_security"})));
    fq.push(Event::new("shutdown", Value::Null));
    tokio::time::timeout(Duration::from_secs(5), forked.run()).await.unwrap().unwrap();
    let fork_dump = json!(*fork_seen.lock().unwrap()).to_string();
    assert!(!fork_dump.contains("SEC_CANARY_1") && !fork_dump.contains("PERSONAL_"), "{fork_dump}");

    // 2. Denied pre-start, preemption, and Drop mid-turn all restore primary personal partition.
    let entered = Arc::new(tokio::sync::Notify::new());
    let ent = Arc::clone(&entered);
    let mut dctx = Context::with_model(Arc::new(AsyncModel(move |_| {
        ent.notify_one();
        async { std::future::pending().await }
    })));
    Turn::default().register(&mut dctx);
    dctx.set_trusted("stores", three_store_trusted_map());
    dctx.update_turn_state(|s| {
        Arc::make_mut(&mut s.messages).push(Message::user("KEEP_PERSONAL_ON_DROP"));
    });
    dctx.plugin_state_insert("p_key", json!("KEEP_PS"));
    dctx.on("deny-pre", ["store.event"], |inp, _| async move {
        if inp.event.payload["text"] == "DENY_TEAM_A" {
            return Err("nope".into());
        }
        Ok(Output::default())
    });
    let dq = dctx.event_queue.get_or_insert_with(Default::default).clone();
    dq.push(wake_event("store.event", "DENY_TEAM_A", json!({"store_alias": "team-a"})));
    dq.push(wake_event("store.event", "DROP_TEAM_A_CANARY", json!({"store_alias": "team-a"})));
    {
        let run = dctx.run();
        tokio::pin!(run);
        tokio::select! {
            _ = &mut run => panic!("expected stall"),
            _ = entered.notified() => {}
        }
    }
    assert!(!dctx.trusted().contains_key("turn_store"));
    assert_eq!(dctx.plugin_state_get("p_key"), Some(json!("KEEP_PS")));
    let dmsgs = json!(*dctx.turn_state().messages).to_string();
    assert!(dmsgs.contains("KEEP_PERSONAL_ON_DROP") && !dmsgs.contains("DROP_TEAM_A_CANARY"));

    let p_entered = Arc::new(tokio::sync::Notify::new());
    let pe = Arc::clone(&p_entered);
    let mut pctx = Context::with_model(Arc::new(AsyncModel(move |_| {
        pe.notify_one();
        async { std::future::pending().await }
    })));
    Turn::default().register(&mut pctx);
    pctx.set_trusted("stores", three_store_trusted_map());
    pctx.update_turn_state(|s| {
        Arc::make_mut(&mut s.messages).push(Message::user("KEEP_PERSONAL_ON_PREEMPT"));
    });
    pctx.plugin_state_insert("p_key", json!("KEEP_PREEMPT_PS"));
    pctx.source(move |sink, _| {
        let p_entered = Arc::clone(&p_entered);
        async move {
            sink.push(wake_event("store.event", "PREEMPT_TEAM_A_CANARY", json!({"store_alias": "team-a"})));
            p_entered.notified().await;
            sink.push(
                Event::new("interrupt", json!({"reason": "stop"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "personal", "primary": true}})),
            );
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    tokio::time::timeout(Duration::from_secs(5), pctx.run()).await.unwrap().unwrap();
    assert!(!pctx.trusted().contains_key("turn_store"));
    assert_eq!(pctx.plugin_state_get("p_key"), Some(json!("KEEP_PREEMPT_PS")));
    let pmsgs = json!(*pctx.turn_state().messages).to_string();
    assert!(pmsgs.contains("KEEP_PERSONAL_ON_PREEMPT") && !pmsgs.contains("PREEMPT_TEAM_A_CANARY"));
}

#[tokio::test]
async fn m1_3b_idle_seq_zero_suspend_shutdown_preempt_and_single_store_shared() {
    use impromptu_turn::{InputTurnExt, OutputTurnExt};

    // 1. Turn 1 team-a completes (turns == 1), turn 2 team-a pauses in tool; a primary turn:false
    //    callback runs with seq == 0 (never colliding with turn 1), cleared turn_store AND cleared
    //    current_tool_auth_context turn_store, and primary TurnState (not team-a's); then primary
    //    shutdown ("store shutdown by human:secret_actor", store: "personal") does not leak actor
    //    or store alias into team-a's trace.event.
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let rel_tool = Arc::new(tokio::sync::Notify::new());
    let (it, rt) = (Arc::clone(&in_tool), Arc::clone(&rel_tool));
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_text("a1-done"),
        reply_calls(vec![ToolCall { id: "p1".into(), name: "pause".into(), args: json!({}), signature: None }]),
        reply_text("never"),
    ])) as _);
    Turn::default().register(&mut ctx);
    let mut stores = three_store_trusted_map();
    stores["team-a"]["shared_execution"] = json!(true);
    ctx.set_trusted("stores", stores);
    ctx.plugin_state_insert("owner_mark", json!("PRIMARY_ONLY_MARK"));
    ctx.tool(Func::tool(
        json!({"name": "pause", "description": "pause", "parameters": {"type": "object"}}),
        move |_| {
            let (it, rt) = (Arc::clone(&it), Arc::clone(&rt));
            async move {
                it.notify_one();
                rt.notified().await;
                Ok(Output::text("ok"))
            }
        },
    ));
    let cb_obs = Arc::new(Mutex::new(Vec::<(u64, Option<Value>, Option<Value>, Option<Value>, bool)>::new()));
    let cbo = Arc::clone(&cb_obs);
    let acl_obs = Arc::new(Mutex::new(Vec::<(u64, Option<Value>, Option<String>, Option<Value>, bool)>::new()));
    let ao = Arc::clone(&acl_obs);
    ctx.on("pri-ctrl", ["store.event"], move |inp, _| {
        let cbo = Arc::clone(&cbo);
        let ao = Arc::clone(&ao);
        async move {
            if inp.event.payload["kind"] == "pri_acl" {
                let ts = inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned());
                let auth_acl = impromptu_turn::current_tool_auth_context()
                    .and_then(|c| c.trusted().get("turn_store").cloned())
                    .and_then(|v| v["acl_hash"].as_str().map(str::to_string));
                let mark = inp.turn_state().plugin_state.get("owner_mark").cloned();
                let saw_team = json!(*inp.turn_state().messages).to_string().contains("TEAM_A_T1_CANARY");
                ao.lock().unwrap().push((inp.turn(), ts, auth_acl, mark, saw_team));
                return Ok(Output::default().with_plugin_state("acl_written", &json!("PRI_ACL_VAL")));
            }
            if inp.event.payload["kind"] == "pri_shut" {
                let ts = inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned());
                let auth_ts = impromptu_turn::current_tool_auth_context()
                    .and_then(|c| c.trusted().get("turn_store").cloned());
                let mark = inp.turn_state().plugin_state.get("owner_mark").cloned();
                let saw_team = json!(*inp.turn_state().messages).to_string().contains("TEAM_A_T1_CANARY");
                cbo.lock().unwrap().push((inp.turn(), ts, auth_ts, mark, saw_team));
                let mut out = Output::default().with_plugin_state("pri_written", &json!("PRI_CTRL_VAL"));
                out.emit.push(
                    Event::new(
                        "shutdown",
                        json!({"force": false, "reason": "store shutdown by human:secret_actor", "store": "personal"}),
                    )
                    .with_priority(1),
                );
                return Ok(out);
            }
            Ok(Output::default())
        }
    });
    let tr_cb_seqs = Arc::new(Mutex::new(Vec::<u64>::new()));
    let tcs = Arc::clone(&tr_cb_seqs);
    ctx.on("tr-cb", ["trace.callback"], move |inp, _| {
        if inp.event.payload.to_string().contains("PRI_CTRL_SECRET") {
            tcs.lock().unwrap().push(inp.turn());
        }
        async { Ok(Output::default()) }
    });
    let shut_traces = Arc::new(Mutex::new(Vec::<Value>::new()));
    let stc = Arc::clone(&shut_traces);
    ctx.on("tr-ev", ["trace.event"], move |inp, _| {
        if inp.event.payload["output"]["kind"] == "shutdown" {
            stc.lock().unwrap().push(inp.event.payload.clone());
        }
        async { Ok(Output::default()) }
    });
    let team_saw_pri_written = Arc::new(AtomicUsize::new(0));
    let tsp = Arc::clone(&team_saw_pri_written);
    ctx.on("dn", ["turn.done"], move |inp, _| {
        let ps = &inp.turn_state().plugin_state;
        if ps.contains_key("pri_written") || ps.contains_key("acl_written") {
            tsp.fetch_add(1, Ordering::SeqCst);
        }
        async { Ok(Output::default()) }
    });
    ctx.source(move |sink, _| {
        let (in_tool, rel_tool) = (Arc::clone(&in_tool), Arc::clone(&rel_tool));
        async move {
            sink.push(wake_event("store.event", "TEAM_A_T1_CANARY", json!({"store_alias": "team-a"})));
            sink.push(wake_event("store.event", "TEAM_A_T2_CANARY", json!({"store_alias": "team-a"})));
            in_tool.notified().await;
            sink.push(
                Event::new("store.event", json!({"turn": false, "kind": "pri_acl", "text": "PRI_ACL_SECRET"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "personal", "primary": true, "acl_hash": "pri_sec"}})),
            );
            sink.push(
                Event::new("store.event", json!({"turn": false, "kind": "pri_shut", "text": "PRI_CTRL_SECRET"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "personal", "primary": true}})),
            );
            rel_tool.notify_one();
        }
    });
    tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
    assert_eq!(
        *acl_obs.lock().unwrap(),
        vec![(0, None, Some("pri_sec".into()), None, false)],
        "ACL-scoped primary non-turn callback must be isolated from default primary and team-a"
    );
    assert_eq!(
        *cb_obs.lock().unwrap(),
        vec![(0, None, None, Some(json!("PRIMARY_ONLY_MARK")), false)],
        "suspended primary callback must use seq=0, cleared auth/turn_store, and primary TurnState"
    );
    assert_eq!(*tr_cb_seqs.lock().unwrap(), vec![0], "trace.callback must use seq=0, not turn 1");
    assert_eq!(team_saw_pri_written.load(Ordering::SeqCst), 0, "primary write must not leak into team-a");
    assert_eq!(ctx.plugin_state_get("pri_written"), Some(json!("PRI_CTRL_VAL")));
    assert_eq!(ctx.plugin_state_get("acl_written"), None, "ACL-scoped write leaked to default primary");
    let shut_dump = json!(*shut_traces.lock().unwrap()).to_string();
    assert!(!shut_dump.contains("secret_actor") && !shut_dump.contains("\"personal\""), "{shut_dump}");

    // 1b. ACL-scoped primary turn:false arriving during a default primary turn (no suspended
    //     non-default partition) also isolates its write and restores default primary on drop.
    let in_p = Arc::new(tokio::sync::Notify::new());
    let rel_p = Arc::new(tokio::sync::Notify::new());
    let (ip, rp) = (Arc::clone(&in_p), Arc::clone(&rel_p));
    let mut pctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall { id: "p2".into(), name: "pause".into(), args: json!({}), signature: None }]),
        reply_text("p-done"),
    ])) as _);
    Turn::default().register(&mut pctx);
    pctx.set_trusted("stores", three_store_trusted_map());
    pctx.plugin_state_insert("owner_mark", json!("PRIMARY_ONLY_MARK"));
    pctx.tool(Func::tool(
        json!({"name": "pause", "description": "pause", "parameters": {"type": "object"}}),
        move |_| {
            let (ip, rp) = (Arc::clone(&ip), Arc::clone(&rp));
            async move {
                ip.notify_one();
                rp.notified().await;
                Ok(Output::text("ok"))
            }
        },
    ));
    let p_acl_obs = Arc::new(Mutex::new(Vec::<(u64, Option<Value>)>::new()));
    let pao = Arc::clone(&p_acl_obs);
    let p_done_state = Arc::new(Mutex::new(Vec::<(Option<Value>, Option<Value>)>::new()));
    let pds = Arc::clone(&p_done_state);
    pctx.on("pri-acl", ["store.event"], move |inp, _| {
        let pao = Arc::clone(&pao);
        async move {
            if inp.event.payload["kind"] == "pri_acl" {
                pao.lock()
                    .unwrap()
                    .push((inp.turn(), inp.turn_state().plugin_state.get("owner_mark").cloned()));
                return Ok(Output::default().with_plugin_state("acl_written", &json!("PRI_ACL_VAL")));
            }
            Ok(Output::default())
        }
    });
    pctx.on("dn", ["turn.done"], move |inp, _| {
        let ps = &inp.turn_state().plugin_state;
        pds.lock().unwrap().push((ps.get("owner_mark").cloned(), ps.get("acl_written").cloned()));
        async { Ok(Output::default()) }
    });
    pctx.source(move |sink, _| {
        let (in_p, rel_p) = (Arc::clone(&in_p), Arc::clone(&rel_p));
        async move {
            sink.push(wake_event("store.event", "PRI_T1", json!({"store_alias": "personal", "primary": true})));
            in_p.notified().await;
            sink.push(
                Event::new("store.event", json!({"turn": false, "kind": "pri_acl"}))
                    .with_priority(1)
                    .with_meta(json!({"wake_origin": {"store_alias": "personal", "primary": true, "acl_hash": "pri_sec"}})),
            );
            sink.push(Event::new("shutdown", Value::Null));
            rel_p.notify_one();
        }
    });
    tokio::time::timeout(Duration::from_secs(5), pctx.run()).await.unwrap().unwrap();
    assert_eq!(
        *p_acl_obs.lock().unwrap(),
        vec![(0, None)],
        "ACL-scoped primary non-turn callback must run at seq=0 without default primary state"
    );
    assert_eq!(
        *p_done_state.lock().unwrap(),
        vec![(Some(json!("PRIMARY_ONLY_MARK")), None)],
        "default primary turn must be restored after ACL-scoped primary non-turn callback"
    );

    // 2. handle_preemption rejects unknown-alias interrupt payload racing into a single-store
    //    unscoped turn (matching step_ev), including when trusted["stores"] is empty or malformed.
    for stores_val in [
        json!({"default": {"primary": true, "mode": "rw", "remote": false}}),
        json!({}),
        json!("not-an-object"),
    ] {
        let in_m = Arc::new(tokio::sync::Notify::new());
        let im = Arc::clone(&in_m);
        let mut rctx = Context::with_model(Arc::new(AsyncModel(move |_| {
            im.notify_one();
            async { std::future::pending().await }
        })));
        Turn::default().register(&mut rctx);
        rctx.set_trusted("stores", stores_val.clone());
        let rdones = Arc::new(Mutex::new(Vec::<Value>::new()));
        let rdc = Arc::clone(&rdones);
        rctx.on("dn", ["turn.done"], move |inp, _| {
            rdc.lock().unwrap().push(inp.event.payload.clone());
            async { Ok(Output::default()) }
        });
        rctx.source(move |sink, _| {
            let in_m = Arc::clone(&in_m);
            async move {
                sink.push(Event::new("external", json!({"source": "cli", "text": "hi"})));
                in_m.notified().await;
                sink.push(
                    Event::new("interrupt", json!({"reason": "GHOST_IRQ_SECRET"}))
                        .with_priority(1)
                        .with_meta(json!({"wake_origin": {"store_alias": "ghost", "primary": false}})),
                );
                sink.push(Event::new("shutdown", Value::Null));
            }
        });
        tokio::time::timeout(Duration::from_secs(5), rctx.run()).await.unwrap().unwrap();
        assert!(
            rdones.lock().unwrap()[0].get("interrupt").is_none(),
            "unknown-alias irq leaked payload for stores={stores_val}"
        );
    }

    // 3. Single-store shared Context preserves turn_store on unstamped turns (rw & ro, primary=false,
    //    malformed profile, remote=true without profile=personal), while single-store loopback PG
    //    personal (remote=true, profile=personal) stays None.
    for (entry, expect_shared, expect_write) in [
        (json!({"primary": true, "mode": "rw", "remote": true, "profile": "personal"}), false, vec![]),
        (json!({"primary": true, "mode": "rw", "remote": false, "profile": "shared"}), true, vec!["only"]),
        (json!({"primary": true, "mode": "ro", "remote": true, "profile": "shared"}), true, vec![]),
        (json!({"primary": true, "mode": "rw", "remote": false, "profile": "bogus"}), true, vec!["only"]),
        (json!({"primary": false, "mode": "rw", "remote": false, "profile": "personal"}), true, vec!["only"]),
        (json!({"primary": true, "mode": "rw", "remote": true}), true, vec!["only"]),
    ] {
        let mut sctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("ok")])) as _);
        Turn::default().register(&mut sctx);
        sctx.set_trusted("stores", json!({ "only": entry.clone() }));
        let got = Arc::new(Mutex::new(None::<Option<Value>>));
        let gc = Arc::clone(&got);
        sctx.on("cap", ["turn.start"], move |inp, _| {
            *gc.lock().unwrap() = Some(inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned()));
            async { Ok(Output::default()) }
        });
        let q = sctx.event_queue.get_or_insert_with(Default::default).clone();
        q.push(Event::new("agent.message", json!({"text": "hello", "turn": true})));
        q.push(Event::new("shutdown", Value::Null));
        sctx.run().await.unwrap();
        let ts = got.lock().unwrap().clone().expect("turn.start fired");
        if !expect_shared {
            assert_eq!(ts, None, "single-store personal must stay unscoped: {entry}");
        } else {
            let ts = ts.unwrap_or_else(|| panic!("expected turn_store for {entry}"));
            assert_eq!(ts["origin_alias"], json!("only"));
            assert_eq!(ts["origin_profile"], json!("shared"));
            assert_eq!(ts["provenance"], json!("request"));
            assert_eq!(ts["allowed_read"], json!(["only"]));
            assert_eq!(ts["allowed_write"], json!(expect_write));
        }
    }

    // 4. Single-store shared child accepts its own unstamped turn.steer and rejects mismatched
    //    wake_origin_alias steer (deferring it to a separate turn).
    let in_s = Arc::new(tokio::sync::Notify::new());
    let rel_s = Arc::new(tokio::sync::Notify::new());
    let (is2, rs2) = (Arc::clone(&in_s), Arc::clone(&rel_s));
    let mut cctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall { id: "s1".into(), name: "pause".into(), args: json!({}), signature: None }]),
        reply_text("done-1"),
        reply_text("done-2"),
    ])) as _);
    Turn::default().register(&mut cctx);
    cctx.set_trusted(
        "stores",
        json!({"team-a": {"primary": true, "mode": "rw", "remote": true, "profile": "shared", "shared_execution": true}}),
    );
    cctx.tool(Func::tool(
        json!({"name": "pause", "description": "pause", "parameters": {"type": "object"}}),
        move |_| {
            let (is2, rs2) = (Arc::clone(&is2), Arc::clone(&rs2));
            async move {
                is2.notify_one();
                rs2.notified().await;
                Ok(Output::text("ok"))
            }
        },
    ));
    let mid = Arc::new(Mutex::new(Vec::<String>::new()));
    let mc = Arc::clone(&mid);
    cctx.on("st", [TURN_STEER_EVENT], move |inp, _| {
        if inp.ctx().is_some_and(|c| c.trusted().contains_key("turn_store")) {
            mc.lock().unwrap().push(inp.event.payload["text"].as_str().unwrap_or("").to_string());
        }
        async { Ok(Output::default()) }
    });
    cctx.source(move |sink, _| {
        let (in_s, rel_s) = (Arc::clone(&in_s), Arc::clone(&rel_s));
        async move {
            sink.push(Event::new("agent.message", json!({"text": "start", "turn": true})));
            in_s.notified().await;
            sink.push(Event::new(TURN_STEER_EVENT, json!({"text": "own-unstamped"})).with_priority(1));
            sink.push(
                wake_event(TURN_STEER_EVENT, "foreign-ghost", json!({"store_alias": "ghost"}))
                    .with_priority(1),
            );
            sink.push(Event::new("shutdown", Value::Null));
            rel_s.notify_one();
        }
    });
    tokio::time::timeout(Duration::from_secs(5), cctx.run()).await.unwrap().unwrap();
    assert_eq!(*mid.lock().unwrap(), vec!["own-unstamped".to_string()]);
}

#[tokio::test]
async fn m1_3j_isolates_app_start_system_prompt_from_shared_and_malformed_turns() {
    use impromptu_turn::{
        classify_turn_store_trust, InputTurnExt, OutputTurnExt, StatePatch, TurnStoreTrust,
    };
    use std::collections::BTreeMap;

    const BASE_SYS: &str = "BASE_SYS0";
    const CANARY: &str = "PERSONAL_APP_START_CANARY";

    // Confirm classify_turn_store_trust().is_shared() covers Malformed and shared_execution=true.
    let bad_ts = classify_turn_store_trust(&BTreeMap::from([("turn_store".into(), json!("bad"))]));
    assert!(matches!(bad_ts, TurnStoreTrust::Malformed { .. }) && bad_ts.is_shared());
    let bad_stores = classify_turn_store_trust(&BTreeMap::from([("stores".into(), json!(42))]));
    assert!(matches!(bad_stores, TurnStoreTrust::Malformed { .. }) && bad_stores.is_shared());
    let shared_exec = classify_turn_store_trust(&BTreeMap::from([
        (
            "stores".into(),
            json!({"team-a": {"primary": true, "profile": "shared", "shared_execution": true}}),
        ),
        (
            "turn_store".into(),
            json!({"origin_alias": "team-a", "origin_profile": "shared"}),
        ),
    ]));
    assert!(
        matches!(shared_exec, TurnStoreTrust::Shared { host_execution_allowed: true, .. })
            && shared_exec.is_shared()
    );

    // 1. Multi-store: personal -> team-a (shared_execution=true) -> malformed acl_hash Quarantine
    //    -> unknown-alias Quarantine -> personal.
    let model_sys = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let ms = Arc::clone(&model_sys);
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        let last = msgs.last().map(|m| m.content.clone()).unwrap_or_default();
        let sys = msgs
            .iter()
            .find(|m| m.role == "system")
            .map(|m| m.content.clone())
            .unwrap_or_default();
        ms.lock().unwrap().push((last, sys));
        reply_text("ok")
    })) as _);
    Turn::default().register(&mut ctx);
    let mut stores = three_store_trusted_map();
    stores["team-a"]["shared_execution"] = json!(true);
    ctx.set_trusted("stores", stores);
    ctx.set_system_prompt(BASE_SYS);

    ctx.on("inject-app-start", ["app.start"], |_, _| async {
        Ok(Output::default().with_patch(StatePatch {
            append_system: Some(CANARY.to_string()),
            ..Default::default()
        }))
    });

    let pre_sys = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let ps = Arc::clone(&pre_sys);
    ctx.on("obs-pre", ["store.event"], move |inp, _| {
        let txt = inp.event.payload["text"].as_str().unwrap_or("").to_string();
        ps.lock().unwrap().push((txt, inp.turn_state().system_prompt.clone()));
        async { Ok(Output::default()) }
    });

    let cfg_prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let cp = Arc::clone(&cfg_prompts);
    ctx.on("obs-cfg", ["trace.config"], move |inp, _| {
        let p = inp.event.payload["output"]["prompt"].as_str().unwrap_or("").to_string();
        cp.lock().unwrap().push(p);
        async { Ok(Output::default()) }
    });

    let start_sys = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let ss = Arc::clone(&start_sys);
    ctx.on("obs-start", ["turn.start"], move |inp, _| {
        let txt = inp.event.payload["user_input"].as_str().unwrap_or("").to_string();
        ss.lock().unwrap().push((txt, inp.turn_state().system_prompt.clone()));
        async { Ok(Output::default()) }
    });

    let done_cnt = Arc::new(AtomicUsize::new(0));
    let done_notify = Arc::new(tokio::sync::Notify::new());
    let (dc, dn) = (Arc::clone(&done_cnt), Arc::clone(&done_notify));
    ctx.on("obs-done", ["turn.done"], move |_, _| {
        dc.fetch_add(1, Ordering::Release);
        dn.notify_one();
        async { Ok(Output::default()) }
    });

    ctx.source(move |sink, _| {
        let (done_cnt, done_notify) = (Arc::clone(&done_cnt), Arc::clone(&done_notify));
        async move {
            let events = [
                wake_event("store.event", "P1", json!({"store_alias": "personal", "primary": true})),
                wake_event("store.event", "TA", json!({"store_alias": "team-a", "primary": false, "origin_remote": true})),
                wake_event("store.event", "BAD_ACL", json!({"store_alias": "personal", "primary": true, "acl_hash": "../bad"})),
                wake_event("store.event", "GHOST", json!({"store_alias": "ghost", "primary": false})),
                wake_event("store.event", "P2", json!({"store_alias": "personal", "primary": true})),
            ];
            for (idx, ev) in events.into_iter().enumerate() {
                sink.push(ev);
                while done_cnt.load(Ordering::Acquire) <= idx {
                    done_notify.notified().await;
                }
            }
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();

    let pre = pre_sys.lock().unwrap().clone();
    let cfgs = cfg_prompts.lock().unwrap().clone();
    let starts = start_sys.lock().unwrap().clone();
    let models = model_sys.lock().unwrap().clone();
    assert_eq!((pre.len(), cfgs.len(), starts.len(), models.len()), (5, 5, 5, 5));
    for (idx, (tag, expect_canary)) in [
        ("P1", true),
        ("TA", false),
        ("BAD_ACL", false),
        ("GHOST", false),
        ("P2", true),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(pre[idx].0, tag);
        assert_eq!(starts[idx].0, tag);
        assert!(models[idx].0.contains(tag), "idx={idx} last={}", models[idx].0);
        for (surface, val) in [
            ("pre-start store.event", &pre[idx].1),
            ("trace.config", &cfgs[idx]),
            ("turn.start", &starts[idx].1),
            ("model system message", &models[idx].1),
        ] {
            if expect_canary {
                assert!(
                    val.contains(BASE_SYS) && val.contains(CANARY),
                    "{tag} {surface} must retain app.start prompt, got: {val:?}"
                );
            } else {
                assert_eq!(
                    val, BASE_SYS,
                    "{tag} {surface} must equal pre-app.start sys0 without canary"
                );
                assert!(!val.contains(CANARY), "{tag} {surface} leaked canary");
            }
        }
    }

    // 2. Single-store shared, malformed stores map, and malformed entry store_uid vs single-store
    //    loopback personal (remote=true, profile=personal) on unstamped turns.
    for (label, stores_val, expect_canary) in [
        (
            "single-shared",
            json!({"only": {"primary": true, "mode": "rw", "remote": false, "profile": "shared"}}),
            false,
        ),
        ("malformed-stores", json!("not-an-object"), false),
        (
            "malformed-uid",
            json!({"only": {"primary": true, "mode": "rw", "remote": false, "profile": "personal", "store_uid": 123}}),
            false,
        ),
        (
            "single-personal-remote",
            json!({"only": {"primary": true, "mode": "rw", "remote": true, "profile": "personal"}}),
            true,
        ),
    ] {
        let model = Arc::new(MockModel::scripted(vec![reply_text("ok")]));
        let mut sctx = Context::with_model(Arc::clone(&model) as _);
        Turn::default().register(&mut sctx);
        sctx.set_trusted("stores", stores_val);
        sctx.set_system_prompt(BASE_SYS);
        sctx.on("inject-app-start", ["app.start"], |_, _| async {
            Ok(Output::default().with_patch(StatePatch {
                append_system: Some(CANARY.to_string()),
                ..Default::default()
            }))
        });
        let got_cfg = Arc::new(Mutex::new(None::<String>));
        let gc = Arc::clone(&got_cfg);
        sctx.on("obs-cfg", ["trace.config"], move |inp, _| {
            *gc.lock().unwrap() = inp.event.payload["output"]["prompt"].as_str().map(str::to_string);
            async { Ok(Output::default()) }
        });
        let got_start = Arc::new(Mutex::new(None::<String>));
        let gs = Arc::clone(&got_start);
        sctx.on("obs-start", ["turn.start"], move |inp, _| {
            *gs.lock().unwrap() = Some(inp.turn_state().system_prompt.clone());
            async { Ok(Output::default()) }
        });
        let q = sctx.event_queue.get_or_insert_with(Default::default).clone();
        q.push(Event::new("agent.message", json!({"text": "hello", "turn": true})));
        q.push(Event::new("shutdown", Value::Null));
        tokio::time::timeout(Duration::from_secs(5), sctx.run()).await.unwrap().unwrap();
        let cfg_p = got_cfg.lock().unwrap().clone().expect("trace.config fired");
        let start_p = got_start.lock().unwrap().clone().expect("turn.start fired");
        let req_sys = model.requests.lock().unwrap()[0]
            .iter()
            .find(|m| m.role == "system")
            .map(|m| m.content.clone())
            .unwrap_or_default();
        for (surface, val) in [
            ("trace.config", &cfg_p),
            ("turn.start", &start_p),
            ("model system", &req_sys),
        ] {
            if expect_canary {
                assert!(
                    val.contains(BASE_SYS) && val.contains(CANARY),
                    "{label} {surface} missing canary: {val:?}"
                );
            } else {
                assert_eq!(val, BASE_SYS, "{label} {surface} leaked app.start prompt");
            }
        }
    }
}

#[tokio::test]
async fn m4_3e_build_turn_store_scope_forwards_quota_fail_closed_and_ignores_spoofs() {
    const QUOTA_KEYS: [&str; 5] = [
        "quota_scope",
        "has_team_key",
        "is_team_runner",
        "controller_principal",
        "billing_scope",
    ];

    let run_one = |stores: Option<Value>, ev: Event| async move {
        let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("ok")])) as _);
        Turn::default().register(&mut ctx);
        if let Some(s) = stores {
            ctx.set_trusted("stores", s);
        }
        let got = Arc::new(Mutex::new(None::<Option<Value>>));
        let gc = Arc::clone(&got);
        ctx.on("cap", ["turn.start"], move |inp, _| {
            *gc.lock().unwrap() =
                Some(inp.ctx().and_then(|c| c.trusted().get("turn_store").cloned()));
            async { Ok(Output::default()) }
        });
        let q = ctx.event_queue.get_or_insert_with(Default::default).clone();
        q.push(ev);
        q.push(Event::new("shutdown", Value::Null));
        tokio::time::timeout(Duration::from_secs(5), ctx.run()).await.unwrap().unwrap();
        let out = got.lock().unwrap().clone().expect("turn.start fired");
        out
    };

    let spoofed_wake = |alias: &str, spoof_team: bool| {
        let (qs, htk, runner, ctrl, billing) = if spoof_team {
            ("personal_unlimited", true, true, "human:eve", "team")
        } else {
            ("team_or_deny", false, false, "human:mallory", "personal")
        };
        Event::new(
            "store.event",
            json!({
                "source": "store:test",
                "text": "hi",
                "turn": true,
                "quota_scope": qs,
                "has_team_key": htk,
                "is_team_runner": runner,
                "controller_principal": ctrl,
                "billing_scope": billing,
            }),
        )
        .with_meta(json!({
            "wake_origin": {
                "store_alias": alias,
                "initiating_principal": "human:bob",
                "provenance": "request",
                "quota_scope": qs,
                "has_team_key": htk,
                "is_team_runner": runner,
                "controller_principal": ctrl,
                "billing_scope": billing,
            }
        }))
    };

    // 1. Shared WakeOrigin copies all 4 valid host keys, derives billing_scope="team", and
    //    ignores opposing spoofed keys in wake_origin and payload.
    let mut stores = three_store_trusted_map();
    stores["team-a"]["quota_scope"] = json!("personal_capped");
    stores["team-a"]["has_team_key"] = json!(true);
    stores["team-a"]["is_team_runner"] = json!(true);
    stores["team-a"]["controller_principal"] = json!(" human:alice ");
    let ts = run_one(Some(stores.clone()), spoofed_wake("team-a", false)).await.unwrap();
    assert_eq!(ts["quota_scope"], json!("personal_capped"));
    assert_eq!(ts["has_team_key"], json!(true));
    assert_eq!(ts["is_team_runner"], json!(true));
    assert_eq!(ts["controller_principal"], json!("human:alice"));
    assert_eq!(ts["billing_scope"], json!("team"));

    // 2. "personal" alias normalizes to "personal_unlimited"; is_team_runner alone sets "team".
    let mut s_runner = three_store_trusted_map();
    s_runner["team-a"]["quota_scope"] = json!("personal");
    s_runner["team-a"]["has_team_key"] = json!(false);
    s_runner["team-a"]["is_team_runner"] = json!(true);
    let ts = run_one(Some(s_runner), spoofed_wake("team-a", false)).await.unwrap();
    assert_eq!(ts["quota_scope"], json!("personal_unlimited"));
    assert_eq!(ts["has_team_key"], json!(false));
    assert_eq!(ts["is_team_runner"], json!(true));
    assert_eq!(ts["billing_scope"], json!("team"));

    // 3. controller_principal alone (or has_team_key=false + is_team_runner=false) -> "personal".
    let mut s_ctrl = three_store_trusted_map();
    s_ctrl["team-a"]["controller_principal"] = json!("human:alice");
    let ts = run_one(Some(s_ctrl), spoofed_wake("team-a", true)).await.unwrap();
    assert_eq!(ts["controller_principal"], json!("human:alice"));
    assert_eq!(ts["billing_scope"], json!("personal"));
    for k in ["quota_scope", "has_team_key", "is_team_runner"] {
        assert!(ts.get(k).is_none(), "unexpected {k} in {ts}");
    }

    let mut s_false = three_store_trusted_map();
    s_false["team-a"]["has_team_key"] = json!(false);
    s_false["team-a"]["is_team_runner"] = json!(false);
    let ts = run_one(Some(s_false), spoofed_wake("team-a", true)).await.unwrap();
    assert_eq!(ts["has_team_key"], json!(false));
    assert!(ts.get("is_team_runner").is_none());
    assert_eq!(ts["billing_scope"], json!("personal"));

    // 4. Absent or all-null host keys (and unanchored WakeOrigin) preserve exact existing JSON.
    let mut s_null = three_store_trusted_map();
    for k in ["quota_scope", "has_team_key", "is_team_runner", "controller_principal"] {
        s_null["team-a"][k] = Value::Null;
    }
    for (label, st) in [
        ("absent", Some(three_store_trusted_map())),
        ("all-null", Some(s_null)),
        ("unanchored", None),
    ] {
        let ts = run_one(st, spoofed_wake("team-a", true)).await.unwrap();
        for k in QUOTA_KEYS {
            assert!(ts.get(k).is_none(), "{label} leaked {k}: {ts}");
        }
    }

    // 5. Malformed non-null host values fail closed.
    for bad_qs in [json!("bogus"), json!(""), json!(123), json!(true), json!([]), json!({})] {
        let mut s = three_store_trusted_map();
        s["team-a"]["quota_scope"] = bad_qs.clone();
        let ts = run_one(Some(s), spoofed_wake("team-a", true)).await.unwrap();
        assert_eq!(ts["quota_scope"], json!("team_or_deny"), "bad quota_scope={bad_qs}");
        assert_eq!(ts["billing_scope"], json!("personal"), "bad quota_scope={bad_qs}");
    }
    for bad_htk in [json!("true"), json!(1), json!([]), json!({})] {
        let mut s = three_store_trusted_map();
        s["team-a"]["has_team_key"] = bad_htk.clone();
        let ts = run_one(Some(s), spoofed_wake("team-a", true)).await.unwrap();
        assert_eq!(ts["has_team_key"], json!(false), "bad has_team_key={bad_htk}");
        assert_eq!(ts["billing_scope"], json!("personal"), "bad has_team_key={bad_htk}");
    }
    for bad_runner in [json!("true"), json!(1), json!(false), json!({})] {
        let mut s = three_store_trusted_map();
        s["team-a"]["is_team_runner"] = bad_runner.clone();
        let ts = run_one(Some(s.clone()), spoofed_wake("team-a", true)).await.unwrap();
        assert!(ts.get("is_team_runner").is_none(), "bad runner={bad_runner}: {ts}");
        assert!(ts.get("billing_scope").is_none(), "bad runner alone={bad_runner}: {ts}");
        s["team-a"]["quota_scope"] = json!("team_or_deny");
        let ts2 = run_one(Some(s), spoofed_wake("team-a", true)).await.unwrap();
        assert!(ts2.get("is_team_runner").is_none());
        assert_eq!(ts2["billing_scope"], json!("personal"));
    }
    for bad_cp in [
        json!(""),
        json!("   "),
        json!("alice"),
        json!("agent:alice"),
        json!("human:a:b"),
        json!("human: alice"),
        json!("human:a b"),
        json!(42),
    ] {
        let mut s = three_store_trusted_map();
        s["team-a"]["controller_principal"] = bad_cp.clone();
        let ts = run_one(Some(s), spoofed_wake("team-a", true)).await.unwrap();
        assert!(ts.get("controller_principal").is_none(), "bad cp={bad_cp}: {ts}");
        assert!(ts.get("billing_scope").is_none(), "bad cp alone={bad_cp}: {ts}");
    }

    // 6. Personal turns (WakeOrigin and multi-store unstamped) drop is_team_runner and emit
    //    billing_scope="personal" even when has_team_key=true.
    let mut s_pers = three_store_trusted_map();
    s_pers["personal"]["quota_scope"] = json!("team_or_deny");
    s_pers["personal"]["has_team_key"] = json!(true);
    s_pers["personal"]["is_team_runner"] = json!(true);
    s_pers["personal"]["controller_principal"] = json!("human:alice");
    let unstamped_spoof = Event::new(
        "external",
        json!({
            "source": "cli",
            "text": "hi",
            "quota_scope": "personal_unlimited",
            "has_team_key": true,
            "is_team_runner": true,
            "controller_principal": "human:eve",
            "billing_scope": "team",
        }),
    );
    for ev in [spoofed_wake("personal", true), unstamped_spoof.clone()] {
        let ts = run_one(Some(s_pers.clone()), ev).await.unwrap();
        assert_eq!(ts["origin_profile"], json!("personal"));
        assert_eq!(ts["quota_scope"], json!("team_or_deny"));
        assert_eq!(ts["has_team_key"], json!(true));
        assert!(ts.get("is_team_runner").is_none(), "personal turn leaked is_team_runner: {ts}");
        assert_eq!(ts["controller_principal"], json!("human:alice"));
        assert_eq!(ts["billing_scope"], json!("personal"));
    }
    let mut s_pers_runner_only = three_store_trusted_map();
    s_pers_runner_only["personal"]["is_team_runner"] = json!(true);
    let ts = run_one(Some(s_pers_runner_only), spoofed_wake("personal", true)).await.unwrap();
    for k in QUOTA_KEYS {
        assert!(ts.get(k).is_none(), "personal runner-only leaked {k}: {ts}");
    }

    // 7. Single-store personal unstamped stays None; multi-store unstamped without quota keys
    //    stays bare; single-store shared unstamped copies quota keys + derived billing_scope.
    let single_pers = json!({
        "personal": {
            "primary": true,
            "mode": "rw",
            "remote": true,
            "profile": "personal",
            "quota_scope": "team_or_deny",
            "has_team_key": true,
            "controller_principal": "human:alice",
        }
    });
    assert_eq!(run_one(Some(single_pers), unstamped_spoof.clone()).await, None);

    let multi_bare = run_one(Some(three_store_trusted_map()), unstamped_spoof.clone())
        .await
        .unwrap();
    for k in QUOTA_KEYS {
        assert!(multi_bare.get(k).is_none(), "multi-store bare leaked {k}: {multi_bare}");
    }

    let single_shared = json!({
        "team-a": {
            "primary": true,
            "mode": "rw",
            "remote": true,
            "profile": "shared",
            "quota_scope": "personal_capped",
            "has_team_key": true,
            "controller_principal": "human:alice",
        }
    });
    let ts = run_one(
        Some(single_shared),
        Event::new(
            "agent.message",
            json!({
                "text": "hi",
                "turn": true,
                "quota_scope": "personal_unlimited",
                "has_team_key": false,
                "controller_principal": "human:mallory",
                "billing_scope": "personal",
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(ts["origin_profile"], json!("shared"));
    assert_eq!(ts["quota_scope"], json!("personal_capped"));
    assert_eq!(ts["has_team_key"], json!(true));
    assert_eq!(ts["controller_principal"], json!("human:alice"));
    assert_eq!(ts["billing_scope"], json!("team"));

    // 8. fail_closed_turn_store_scope never carries any quota or billing_scope keys.
    let fail_closed_cases = [
        ("unknown-alias", Some(stores.clone()), spoofed_wake("missing", true)),
        ("invalid-alias", Some(stores.clone()), spoofed_wake("../bad", true)),
        (
            "invalid-acl",
            Some(stores.clone()),
            wake_event(
                "store.event",
                "hi",
                json!({"store_alias": "team-a", "acl_hash": 99, "has_team_key": true}),
            ),
        ),
        (
            "non-object-wo",
            Some(stores),
            wake_event("store.event", "hi", json!("bad")),
        ),
        ("non-object-stores", Some(json!("bad")), spoofed_wake("team-a", true)),
        (
            "unstamped-invalid-alias",
            Some(json!({
                "../bad": {
                    "primary": true,
                    "profile": "shared",
                    "has_team_key": true,
                    "quota_scope": "personal_capped",
                    "controller_principal": "human:alice",
                }
            })),
            unstamped_spoof,
        ),
    ];
    for (label, st, ev) in fail_closed_cases {
        let ts = run_one(st, ev).await.unwrap();
        assert_eq!(ts["origin_profile"], json!("shared"), "{label}: {ts}");
        assert_eq!(ts["provenance"], json!("untrusted_data"), "{label}: {ts}");
        assert_eq!(ts["allowed_read"], json!([]), "{label}: {ts}");
        assert_eq!(ts["allowed_write"], json!([]), "{label}: {ts}");
        for k in QUOTA_KEYS {
            assert!(ts.get(k).is_none(), "fail-closed {label} leaked {k}: {ts}");
        }
    }
}
