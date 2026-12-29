use impromptu_turn::{ContextToolExt, ContextTurnExt, EventPartsExt, FuncToolExt, InputTurnExt, OutputTurnExt};
#[path = "common/mod.rs"]
mod common;

use common::{reply_calls, reply_text, AsyncModel, MockModel};
use impromptu_core::{Context, Event, EventQueue, Func, Input, Output, PreemptReason};
use impromptu_turn::{DoorClass, Message, ModelReply, Part, StatePatch, ToolCall};
use impromptu_services::{ContextPolicyExt, ToolPolicy};
use impromptu_turn::{
    run_single_turn_prompt, run_turn_loop, run_turn_loop_with, TurnConfig, Turn,
    DEFAULT_MAX_MODEL_RETRIES, DEFAULT_MAX_STEPS_PER_TURN, TURN_CONFIG_KEY, TURN_ERROR_EVENT,
    TURN_STATE_KEY,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn spec_t(name: &str) -> Value {
    json!({"name": name, "description": name, "parameters": {"type": "object"}})
}

fn turn_ctx(steps: Vec<Result<ModelReply, String>>) -> (Context, Arc<MockModel>) {
    let m = Arc::new(MockModel::scripted(steps));
    let mut ctx = Context::with_model(m.clone());
    Turn::default().register(&mut ctx);
    (ctx, m)
}

fn tc(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall { id: id.into(), name: name.into(), args, signature: None }
}

fn ext(t: &str) -> Event {
    Event::new("external", json!({"source": "u", "text": t}))
}

fn strip_now_stamp(s: &str) -> &str {
    match s.rsplit_once('\n') {
        Some((head, tail)) if tail.starts_with("now: ") && tail.ends_with(')') => head,
        None if s.starts_with("now: ") && s.ends_with(')') => "",
        _ => s,
    }
}

async fn tmo<F: std::future::Future>(s: u64, f: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(s), f).await.unwrap()
}

#[tokio::test]
async fn turn_loop_executes_multi_step_tools_steer_and_turn_plugin_metadata() {
    let calls_ran = Arc::new(AtomicUsize::new(0));
    let cr = calls_ran.clone();
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall {
            id: "c1".into(),
            name: "ping".into(),
            args: json!({"v": 1}),
            ..Default::default()
        }]),
        reply_text("done-after-tool"),
    ]));
    let mut ctx = Context::with_model(model).with(|c| {
        Turn::default().register(c);
        c.tool(Func::tool(spec_t("ping"), move |_| {
            cr.fetch_add(1, Ordering::SeqCst);
            async {
                let mut o = Output::text("pong");
                o.emit = vec![
                    Event::new("steer", json!({"text": "keep concise"})).with_priority(10),
                    Event::new("steer", json!({"text": "ignored", "turn": false})).with_priority(10),
                ];
                Ok(o)
            }
        }));
    });

    let out = run_single_turn_prompt(&mut ctx, "start").await.unwrap();
    assert_eq!(out, "done-after-tool");
    assert_eq!(calls_ran.load(Ordering::SeqCst), 1);
    assert_eq!(ctx.turn_state().turns, 1);
    assert_eq!(ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["turns_completed"], json!(1));
    assert_eq!(ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["last_status"], json!("completed"));
    assert_eq!(ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["steered"], json!(true));
    let user_msgs: Vec<String> = ctx
        .turn_state()
        .messages
        .iter()
        .filter(|m| m.role == "user" && m.results.is_empty())
        .map(|m| m.content.clone())
        .collect();
    assert_eq!(user_msgs.iter().map(String::as_str).collect::<Vec<_>>(), vec!["start", "keep concise"]);
}

#[tokio::test]
async fn turn_loop_respects_max_model_retries_and_unbypassable_tool_policy() {
    let model = Arc::new(MockModel::scripted(vec![
        Err("transient error".into()),
        reply_calls(vec![ToolCall {
            id: "c_bad".into(),
            name: "one_way_tool".into(),
            args: json!({}),
            ..Default::default()
        }]),
        reply_text("policy-blocked-cleanly"),
    ]));
    let dangerous_ran = Arc::new(AtomicUsize::new(0));
    let dr = dangerous_ran.clone();

    let mut ctx = Context::with_model(model)
        .with_tool_policy(ToolPolicy { max_door: Some(DoorClass::TwoWay), ..Default::default() })
        .with(|c| {
            Turn::new(TurnConfig { max_model_retries: 1, ..Default::default() }).register(c);
            c.on("retry_hook", ["model.error"], |_, _| async {
                Ok(Output::default().with_retry(true))
            });
            c.tool(
                Func::tool(spec_t("one_way_tool"), move |_| {
                    dr.fetch_add(1, Ordering::SeqCst);
                    async { Ok(Output::text("should not execute")) }
                })
                .with_door(DoorClass::OneWay),
            );
        });
    assert_eq!(ctx.plugin_state_get(TURN_CONFIG_KEY).unwrap()["max_model_retries"], json!(1));

    let q = EventQueue::default();
    q.push(Event::new("external", json!({"source": "cli", "text": "run"})));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);

    let res = run_turn_loop_with(&mut ctx, TurnConfig { max_model_retries: 1, ..Default::default() }).await.unwrap();
    assert_eq!(res.as_text(), Some("policy-blocked-cleanly"));
    assert_eq!(dangerous_ran.load(Ordering::SeqCst), 0);

    // Exhaustion when max_model_retries = 0 stops cleanly with `[model error: ...]`.
    let mut ctx_exhaust = Context::with_model(Arc::new(MockModel::scripted(vec![
        Err("hard error".into()),
        reply_text("unreachable"),
    ])));
    ctx_exhaust.on("retry_hook", ["model.error"], |_, _| async {
        Ok(Output::default().with_retry(true))
    });
    let q_ex = EventQueue::default();
    q_ex.push(Event::new("external", json!({"source": "cli", "text": "go"})));
    q_ex.push(Event::new("shutdown", json!(null)));
    ctx_exhaust.event_queue = Some(q_ex);
    let err = run_turn_loop_with(&mut ctx_exhaust, TurnConfig { max_model_retries: 0, ..Default::default() })
        .await
        .unwrap_err();
    assert!(err.contains("[model error: hard error]"), "got {err}");

    // Malformed plugin_state["turn.config"] must surface explicitly, never swallow silently.
    let mut ctx_bad = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("unreachable")])));
    ctx_bad.plugin_state_insert(TURN_CONFIG_KEY, json!({"max_model_retries": "bad"}));
    let q_bad = EventQueue::default();
    q_bad.push(Event::new("external", json!({"source": "cli", "text": "go"})));
    q_bad.push(Event::new("shutdown", json!(null)));
    ctx_bad.event_queue = Some(q_bad);
    let cfg_err = run_turn_loop(&mut ctx_bad).await.unwrap_err();
    assert!(cfg_err.contains("[turn config error:"), "got {cfg_err}");
}

#[tokio::test]
async fn turn_loop_priority_shutdown_in_step_start_finishes_turn_gracefully_and_handles_force() {
    let done_statuses = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let ds = done_statuses.clone();
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("unreachable")])));
    ctx.on("abort_in_step", ["step.start"], |_, _| async {
        Ok(Output { emit: vec![Event::new("shutdown", json!(null)).with_priority(5)], ..Default::default() })
    });
    ctx.on("obs_done", ["turn.done"], move |i, _| {
        ds.lock().unwrap().push(i.event.payload["status"].as_str().unwrap_or("").to_string());
        async { Ok(Output::default()) }
    });
    let q = EventQueue::default();
    q.push(Event::new("external", json!({"source": "cli", "text": "go"})));
    ctx.event_queue = Some(q);
    let out = run_turn_loop(&mut ctx).await.unwrap();
    assert_eq!(out.as_text(), Some(""));
    assert_eq!(*done_statuses.lock().unwrap(), vec!["completed"]);

    // force: true priority shutdown preempts cleanly instead of deadlocking.
    let ds2 = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let ds2_c = ds2.clone();
    let mut ctx2 = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("unreachable")])));
    ctx2.on("force_in_step", ["step.start"], |_, _| async {
        Ok(Output { emit: vec![Event::new("shutdown", json!({"force": true})).with_priority(5)], ..Default::default() })
    });
    ctx2.on("obs_done", ["turn.done"], move |i, _| {
        ds2_c.lock().unwrap().push(i.event.payload["status"].as_str().unwrap_or("").to_string());
        async { Ok(Output::default()) }
    });
    let q2 = EventQueue::default();
    q2.push(Event::new("external", json!({"source": "cli", "text": "go"})));
    ctx2.event_queue = Some(q2);
    let err = run_turn_loop(&mut ctx2).await.unwrap_err();
    assert_eq!(err, "force shutdown");
    assert_eq!(*ds2.lock().unwrap(), vec!["preempted"]);
}

#[tokio::test]
async fn turn_loop_runs_pending_tool_exec_before_high_priority_steer() {
    let order = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let ord_t = order.clone();
    let ord_s = order.clone();
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall {
            id: "c1".into(),
            name: "work".into(),
            args: json!({}),
            ..Default::default()
        }]),
        reply_text("all-done"),
    ])));
    ctx.tool(Func::tool(spec_t("work"), move |_| {
        ord_t.lock().unwrap().push("tool");
        async { Ok(Output::text("worked")) }
    }));
    ctx.on("emit_hi_steer", ["step.done"], |i, _| async move {
        if i.event.payload["step"] == json!(1) {
            return Ok(Output { emit: vec![Event::new("steer", json!({"text": "urgent steer"})).with_priority(50)], ..Default::default() });
        }
        Ok(Output::default())
    });
    ctx.on("obs_steer", ["steer"], move |_, _| {
        ord_s.lock().unwrap().push("steer");
        async { Ok(Output::default()) }
    });
    let out = run_single_turn_prompt(&mut ctx, "start").await.unwrap();
    assert_eq!(out, "all-done");
    assert_eq!(*order.lock().unwrap(), vec!["tool", "steer"]);
}

#[tokio::test]
async fn turn_driver_callbacks_deny_force_shutdown_and_bg_observer_ordering() {
    let mut dctx = turn_ctx(vec![reply_text("no")]).0;
    dctx.on("guard", ["turn.start"], |_, _| async { Err("guard says no".into()) });
    dctx.source(|s, _| async move {
        s.push(ext("hi"));
        s.push(Event::new("shutdown", Value::Null));
    });
    let err = tmo(3, dctx.run()).await.unwrap_err();
    let st = &dctx.turn_state();
    assert!(
        err.contains("guard says no")
            && st.messages.len() == 2
            && st.messages[1].content.contains("[turn denied: guard says no]")
    );

    let (mut ctx, reqs) = turn_ctx(vec![reply_text("final-answer")]);
    let seen_in = Arc::new(Mutex::new(String::new()));
    let si = seen_in.clone();
    ctx.on("in_pre", ["turn.start"], |i, _| {
        let mut s = i.turn_state();
        s.system_prompt = "sys:pre".into();
        async move { Ok(Output::default().with_next(s)) }
    });
    ctx.on("in_aud", ["turn.start"], move |i, _| {
        *si.lock().unwrap() = i.event.payload["user_input"].as_str().unwrap_or("").into();
        let mut s = i.turn_state();
        s.system_prompt = format!("{}\nsys:checked", s.system_prompt);
        async move { Ok(Output::default().with_next(s)) }
    });
    ctx.on("st_norm", ["step.start"], |i, _| {
        let mut s = i.turn_state();
        Arc::make_mut(&mut s.messages).last_mut().unwrap().content.push_str(" [step1]");
        async move { Ok(Output::default().with_next(s)) }
    });
    ctx.on("st_inj", ["step.start"], |i, _| {
        let mut s = i.turn_state();
        Arc::make_mut(&mut s.messages).push(Message::user("note:step2"));
        async move { Ok(Output::default().with_next(s)) }
    });
    ctx.source(|s, _| async move {
        s.push(ext("hello world"));
    });
    assert_eq!(ctx.run().await.unwrap().as_text(), Some("final-answer"));
    assert_eq!(*seen_in.lock().unwrap(), "hello world");
    {
        let req_guard = reqs.requests.lock().unwrap();
        let got: Vec<_> = req_guard[0].iter().map(|m| strip_now_stamp(&m.content)).collect();
        assert_eq!(got, ["sys:pre\nsys:checked", "hello world [step1]", "note:step2"]);
    }

    let mut fctx = Context::with_model(Arc::new(AsyncModel(|_| async {
        tokio::time::sleep(Duration::from_millis(5000)).await;
        reply_text("ok")
    })));
    Turn::default().register(&mut fctx);
    fctx.source(|s, _| async move {
        s.push(ext("work"));
        tokio::time::sleep(Duration::from_millis(30)).await;
        s.push(Event::new("shutdown", json!({"force": true})).with_priority(1));
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sc = seen.clone();
    fctx.on("tp_spy", ["turn.done"], move |i, _| {
        if i.event.payload["status"] == "preempted" {
            sc.lock().unwrap().push((
                i.event.payload["turn"].as_u64().unwrap(),
                i.event.payload["reason"].as_str().unwrap().to_string(),
                i.event.payload["force_stop"].as_bool().unwrap(),
            ));
        }
        async { Ok(Output::default()) }
    });
    assert_eq!(fctx.run().await, Err("force shutdown".into()));
    assert_eq!(*seen.lock().unwrap(), [(1, "force_shutdown".into(), true)]);

    let (saw_bg, mut bctx) =
        (Arc::new(AtomicBool::new(false)), turn_ctx(vec![reply_text("t1"), reply_text("t2")]).0);
    let bg_cb = saw_bg.clone();
    bctx.on("bg_obs", ["turn.done"], |i, _| async move {
        if i.turn() != 1 {
            return Ok(<_>::default());
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let ev = Event::new("external", json!({"source": "bg", "text": "after"}));
        { let mut o = Output::default().with_state_put("bg_obs", json!({"bg_ready": true})); o.emit = vec![ev]; Ok(o) }
    });
    bctx.on("check_bg", ["turn.start"], move |i, st| {
        let bg_cb = bg_cb.clone();
        async move {
            let v = impromptu_core::state_get(&st, "bg_obs").await.ok().flatten().unwrap_or_default();
            let ready = v["bg_ready"].as_bool().unwrap_or(false);
            if i.turn() == 2 {
                bg_cb.store(ready, Ordering::SeqCst);
            }
            Ok(Output::default())
        }
    });
    bctx.source(|s, _| async move {
        s.push(ext("first-turn"));
    });
    tmo(3, bctx.run()).await.unwrap();
    assert!(bctx.turn_state().turns == 2 && saw_bg.load(Ordering::SeqCst));
}

#[tokio::test]
async fn turn_driver_custom_trigger_deny_priority_shutdown_and_no_model() {
    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct CustomPing {
        text: String,
        source: String,
        turn: bool,
    }
    let mut tctx = turn_ctx(vec![reply_text("pong"), reply_text("pong2")]).0;
    let log = Arc::new(Mutex::new(Vec::new()));
    let l1 = log.clone();
    tctx.on("s_log", ["turn.start"], move |i, _| {
        l1.lock().unwrap().push(format!(
            "start:{}:{}",
            i.event.payload["turn"].as_u64().unwrap(),
            i.event.payload["user_input"].as_str().unwrap()
        ));
        async { Ok(Output::default()) }
    });
    let lc = log.clone();
    tctx.on("done_emit", ["turn.done"], move |i, _| {
        let status = i.event.payload["status"].as_str().unwrap_or("");
        let ft = i.event.payload["final_text"].as_str().unwrap_or("");
        lc.lock().unwrap().push(format!("done:{status}:{ft}"));
        async move {
            Ok(Output { emit: vec![Event::new(
                    "custom.ping",
                    serde_json::to_value(&CustomPing {
                        text: "pinged".into(),
                        source: "ping".into(),
                        turn: i.turn() == 1,
                    })
                    .unwrap(),
                )], ..Default::default() })
        }
    });
    let ep = Event::new("external", json!({"source": "u", "text": "hi"})).with_parts(vec![Part::InlineData {
        mime_type: "text/plain".into(),
        data_base64: "aGk=".into(),
    }]);
    tctx.source(move |s, _| {
        let ep = ep.clone();
        async move {
            s.push(ep);
        }
    });
    tmo(3, tctx.run()).await.unwrap();
    assert!(tctx.turn_state().messages.iter().any(|m| m.content == "hi" && m.parts.len() == 1));
    assert_eq!(
        *log.lock().unwrap(),
        ["start:1:hi", "done:completed:pong", "start:2:pinged", "done:completed:pong2"]
    );

    // Priority shutdown emitted in `tool.done` prevents the next `model.call` step.
    let (mut td_ctx, td_reqs) = turn_ctx(vec![
        Ok(ModelReply {
            text: "after-tool".into(),
            calls: vec![tc("t1", "noop", json!({}))],
            ..<_>::default()
        }),
        reply_text("unreachable-after-tool-done"),
    ]);
    td_ctx.tool(Func::tool(spec_t("noop"), |_| async { Ok(Output::text("ok")) }));
    td_ctx.on("td_sd", ["tool.done"], |_, _| async {
        Ok(Output { emit: vec![Event::new("shutdown", Value::Null).with_priority(100)], ..Default::default() })
    });
    td_ctx.source(|s, _| async move {
        s.push(ext("go"));
    });
    let td_out = tmo(3, td_ctx.run()).await.unwrap();
    assert_eq!(td_out.as_text(), Some("after-tool"));
    assert_eq!((td_ctx.turn_state().turns, td_reqs.requests.lock().unwrap().len()), (1, 1));

    let mut no_model = Context::default();
    Turn::default().register(&mut no_model);
    no_model.source(|s, _| async move {
        s.push(ext("hi"));
    });
    let no_model_err = tmo(3, no_model.run()).await.unwrap_err();
    assert!(no_model_err.contains("no model configured on Context"));
}

#[tokio::test]
async fn turn_driver_step_model_chunk_handlers_preserve_order_and_plugin_state() {
    let mut ctx = turn_ctx(vec![Ok(ModelReply {
        thought: "think".into(),
        text: "say".into(),
        ..Default::default()
    })])
    .0;
    let chunk_log = Arc::new(Mutex::new(Vec::new()));
    let cl = chunk_log.clone();
    ctx.on("chunk_slow", ["model.thought", "model.chunk"], |i, _| async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        Ok(Output {
            emit: vec![Event::new("chunk.log", json!(format!("slow:{}", i.event.kind)))],
            ..Output::default().with_state_put("chunk_slow", json!("slow_val"))
        })
    });
    ctx.on("chunk_fast", ["model.thought", "model.chunk"], |i, _| async move {
        Ok(Output {
            emit: vec![Event::new("chunk.log", json!(format!("fast:{}", i.event.kind)))],
            ..Output::default().with_state_put("chunk_fast", json!("fast_val"))
        })
    });
    ctx.on("rec_chunk_log", ["chunk.log"], move |i, _| {
        cl.lock().unwrap().push(i.event.payload.as_str().unwrap().to_string());
        async { Ok(Output::default()) }
    });
    ctx.source(|s, _| async move {
        s.push(ext("go"));
    });
    tmo(3, ctx.run()).await.unwrap();
    assert_eq!(
        *chunk_log.lock().unwrap(),
        vec!["slow:model.thought", "fast:model.thought", "slow:model.chunk", "fast:model.chunk"]
    );
    assert_eq!(ctx.plugin_state_get("chunk_slow").as_ref(), Some(&json!("slow_val")));
    assert_eq!(ctx.plugin_state_get("chunk_fast").as_ref(), Some(&json!("fast_val")));
}

#[tokio::test]
async fn turn_driver_mid_turn_steer_during_step1_model_preserves_step2_tool_exec() {
    let step = Arc::new(AtomicUsize::new(0));
    let step1_in_model = Arc::new(tokio::sync::Notify::new());
    let steer_pushed = Arc::new(tokio::sync::Notify::new());
    let seen_msgs: Arc<Mutex<Vec<Vec<Message>>>> = Arc::new(Mutex::new(Vec::new()));
    let tool_calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

    let (sm, s1m, spm, smm) =
        (step.clone(), step1_in_model.clone(), steer_pushed.clone(), seen_msgs.clone());
    let mut ctx = Context::with_model(Arc::new(AsyncModel(move |msgs: Vec<Message>| {
        let (st, s1, sp, seen) = (sm.clone(), s1m.clone(), spm.clone(), smm.clone());
        async move {
            seen.lock().unwrap().push(msgs.clone());
            if msgs.last().is_some_and(|m| m.role == "model") {
                return Err("400 Requests ending with a model turn are not supported".into());
            }
            match st.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    s1.notify_one();
                    sp.notified().await;
                    reply_calls(vec![tc("c1", "ping", json!({"v": 1}))])
                }
                1 => reply_calls(vec![tc("c2", "ping", json!({"v": 2}))]),
                2 => reply_text("turn1-ok"),
                _ => reply_text("turn2-ok"),
            }
        }
    })));
    Turn::default().register(&mut ctx);
    let tc_log = tool_calls.clone();
    ctx.tool(Func::tool(spec_t("ping"), move |i| {
        tc_log.lock().unwrap().push(i.event.payload);
        async { Ok(Output::text("pong")) }
    }));
    let (s1s, sps) = (step1_in_model.clone(), steer_pushed.clone());
    ctx.source(move |sink, _| {
        let (s1, sp) = (s1s.clone(), sps.clone());
        async move {
            sink.push(ext("start"));
            s1.notified().await;
            sink.push(Event::new("steer", json!({"text": "steer-note"})).with_priority(1));
            sp.notify_one();
            tokio::time::sleep(Duration::from_millis(80)).await;
            sink.push(ext("turn2"));
        }
    });

    let out = tmo(5, ctx.run()).await.unwrap();
    assert_eq!(out.as_text(), Some("turn2-ok"));
    assert_eq!(*tool_calls.lock().unwrap(), vec![json!({"v": 1}), json!({"v": 2})]);
    let reqs = seen_msgs.lock().unwrap();
    assert_eq!(reqs.len(), 4);
    let s2 = &reqs[1];
    assert_eq!(
        s2.iter()
            .map(|m| (m.role.as_str(), m.calls.len(), m.results.len(), strip_now_stamp(&m.content)))
            .collect::<Vec<_>>(),
        vec![
            ("user", 0, 0, "start"),
            ("model", 1, 0, ""),
            ("user", 0, 1, ""),
            ("user", 0, 0, "steer-note"),
        ]
    );
    assert_eq!(reqs[2].last().map(|m| (m.role.as_str(), m.results.len())), Some(("user", 1)));
}

#[tokio::test]
async fn turn_driver_tool_done_output_rewrites_tool_result_and_preserves_err_state_emit() {
    let (mut ctx, reqs) = turn_ctx(vec![
        Ok(ModelReply {
            calls: vec![tc("c_ok", "echo", json!({"v": 1})), tc("c_err", "fail", json!({}))],
            ..<_>::default()
        }),
        reply_text("done"),
    ]);
    ctx.tool(Func::tool(spec_t("echo"), |_| async {
        Ok(Output::text("raw:out").with_parts(vec![Part::Text { text: "p0".into() }]))
    }));
    ctx.tool(Func::tool(spec_t("fail"), |_| async { Err("boom:raw".into()) }));
    let (traces, obs, emits) =
        (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let (trc, obc, emc) = (traces.clone(), obs.clone(), emits.clone());
    ctx.on("tr_tool", ["trace.tool"], move |i, _| {
        trc.lock().unwrap().push(i.event.payload["output"].clone());
        async { Ok(Output::default()) }
    });
    ctx.on("rewrite", ["tool.done"], |i, _| async move {
        let ok = i.event.payload["ok"].as_bool().unwrap();
        let text = if ok { "rewritten:out" } else { "boom:rewritten" };
        let parts = if ok { vec![Part::Text { text: "p1".into() }] } else { Vec::new() };
        let mut o = Output::text(text).with_parts(parts).with_state_put("rewrite", json!(text));
        o.emit = vec![Event::new("td.seen", json!({"ok": ok}))];
        Ok(o)
    });
    ctx.tool(
        Func::on("obs", ["tool.done"], move |i, _| {
            obc.lock().unwrap().push((i.event.payload["ok"].clone(), i.event.payload["result"].clone()));
            async { Ok(Output::default()) }
        })
        .with_priority(10),
    );
    ctx.on("rec_em", ["td.seen"], move |i, _| {
        emc.lock().unwrap().push(i.event.payload);
        async { Ok(Output::default()) }
    });
    ctx.source(|s, _| async move {
        s.push(ext("go"));
    });

    let out = tmo(3, ctx.run()).await.unwrap();
    assert_eq!(out.as_text(), Some("done"));
    let tr = traces.lock().unwrap();
    assert_eq!(tr[0]["output"], json!({"Ok": "raw:out"}));
    assert_eq!(tr[1]["output"], json!({"Err": "boom:raw"}));
    let seen = obs.lock().unwrap();
    assert_eq!(seen[0].1["output"], json!({"Ok": "rewritten:out"}));
    assert_eq!(seen[1].1["output"], json!({"Err": "boom:rewritten"}));
    let m2 = reqs.requests.lock().unwrap().last().unwrap().clone();
    let res = &m2.iter().find(|m| !m.results.is_empty()).unwrap().results;
    assert_eq!(res[0].output, Ok("rewritten:out".into()));
    assert_eq!(res[1].output, Err("boom:rewritten".into()));
    assert_eq!(ctx.plugin_state_get("rewrite").as_ref(), Some(&json!("boom:rewritten")));
    assert_eq!(*emits.lock().unwrap(), vec![json!({"ok": true}), json!({"ok": false})]);
}

#[tokio::test]
async fn turn_driver_non_turn_events_mid_turn_with_zero_model_calls() {
    let (mut busy, rec) = turn_ctx(vec![
        Ok(ModelReply { calls: vec![tc("c1", "work", json!({}))], ..<_>::default() }),
        reply_text("turn-complete"),
    ]);
    let order = Arc::new(Mutex::new(Vec::new()));
    let mid_traces = Arc::new(Mutex::new(Vec::new()));
    let q_slot: Arc<Mutex<Option<EventQueue>>> = Arc::new(Mutex::new(None));
    let qs = q_slot.clone();
    busy.source(move |s, stop| {
        *qs.lock().unwrap() = Some(s.clone());
        async move {
            s.push(ext("start-turn"));
            stop.cancelled().await;
        }
    });
    let (qs2, ord_t) = (q_slot.clone(), order.clone());
    busy.tool(Func::tool(spec_t("work"), move |_| {
        let (qs2, ord_t) = (qs2.clone(), ord_t.clone());
        async move {
            ord_t.lock().unwrap().push("tool");
            let q = qs2.lock().unwrap().clone().unwrap();
            q.push(Event::new("store.node_watch", json!({"turn": false, "text": "unblock-b"})));
            q.push(Event::new("steer", json!({"turn": false, "text": "silent-steer"})).with_priority(5));
            Ok(Output::text("ok"))
        }
    }));
    let ord_w = order.clone();
    busy.on("nw", ["store.node_watch", "steer"], move |i: Input, _| {
        ord_w.lock().unwrap().push(if i.event.kind == "steer" { "steer_nonturn" } else { "node_watch" });
        async { Ok(Output::default().with_state_put("nw", json!(true))) }
    });
    let ord_s = order.clone();
    busy.on("ss", ["step.start"], move |i, _| {
        if i.event.payload["step"] == 2 {
            ord_s.lock().unwrap().push("step2");
        }
        async { Ok(<_>::default()) }
    });
    let ord_d = order.clone();
    busy.on("done", ["turn.done"], move |_, _| {
        ord_d.lock().unwrap().push("turn.done");
        async {
            Ok(Output { emit: vec![Event::new("shutdown", json!({})).with_priority(1)], ..Default::default() })
        }
    });
    let mt = mid_traces.clone();
    busy.on("tr", ["trace.event"], move |i, _| {
        if i.event.payload["input"]["mid_turn"] == true {
            mt.lock().unwrap().push(i.event.payload["output"]["kind"].as_str().unwrap_or("").to_string());
        }
        async { Ok(<_>::default()) }
    });
    let res = tmo(3, busy.run()).await.unwrap();
    assert_eq!(res.as_text(), Some("turn-complete"));
    assert_eq!(busy.turn_state().turns, 1);
    assert_eq!(rec.requests.lock().unwrap().len(), 2);
    let user_texts: Vec<String> = busy
        .turn_state()
        .messages
        .iter()
        .filter(|m| m.role == "user" && m.results.is_empty())
        .map(|m| m.content.clone())
        .collect();
    assert_eq!(user_texts, ["start-turn"]);
    assert_eq!(*order.lock().unwrap(), ["tool", "steer_nonturn", "node_watch", "step2", "turn.done"]);
    assert_eq!(*mid_traces.lock().unwrap(), ["steer", "store.node_watch"]);
}

#[tokio::test]
async fn turn_driver_model_error_hook_retries_compacted_and_respects_cap() {
    let seen_msgs = Arc::new(Mutex::new(Vec::new()));
    let sm = seen_msgs.clone();
    let mut ctx = Context::with_model(Arc::new(MockModel::dynamic(move |msgs| {
        sm.lock().unwrap().push(msgs.len());
        if msgs.len() > 2 {
            Err("400 context length exceeded".into())
        } else {
            reply_text("compacted-ok")
        }
    })));
    Turn::default().register(&mut ctx);
    impromptu_turn::TurnRetry::default().register(&mut ctx);
    ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(Message::user("old-1")));
    ctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(Message::user("old-2")));
    ctx.on("compactor", ["model.error"], move |i, _| {
        let mut next = i.turn_state();
        Arc::make_mut(&mut next.messages).retain(|m| m.role == "system" || m.content == "new-turn");
        async move { Ok(Output::default().with_next(next)) }
    });
    ctx.source(|s, _| async move {
        s.push(ext("new-turn"));
    });
    let out = tmo(3, ctx.run()).await.unwrap();
    assert_eq!(out.as_text(), Some("compacted-ok"));
    assert_eq!(*seen_msgs.lock().unwrap(), vec![3, 1]);

    let total_calls = Arc::new(AtomicUsize::new(0));
    let tc_cnt = total_calls.clone();
    let mut bctx = Context::with_model(Arc::new(MockModel::dynamic(move |_| {
        tc_cnt.fetch_add(1, Ordering::SeqCst);
        Err("400 still too long".into())
    })));
    Turn::default().register(&mut bctx);
    impromptu_turn::TurnRetry::default().register(&mut bctx);
    bctx.on("always_retry", ["model.error"], |_, _| async {
        Ok(Output::default().with_retry(true))
    });
    bctx.source(|s, _| async move {
        s.push(ext("go"));
    });
    let berr = tmo(3, bctx.run()).await.unwrap_err();
    assert!(berr.contains("400 still too long"), "berr={berr}");
    assert_eq!(total_calls.load(Ordering::SeqCst), (DEFAULT_MAX_MODEL_RETRIES as usize) + 1);

    // StatePatch on app.start + model.error (`replace_messages` + automatic `retry_hint`).
    let seen_msgs = Arc::new(Mutex::new(Vec::new()));
    let sm2 = seen_msgs.clone();
    let att = Arc::new(AtomicUsize::new(0));
    let ac = att.clone();
    let mut pctx = Context::with_model(Arc::new(AsyncModel(move |msgs: Vec<Message>| {
        let (sm2, ac) = (sm2.clone(), ac.clone());
        async move {
            sm2.lock().unwrap().push(msgs);
            if ac.fetch_add(1, Ordering::SeqCst) == 0 {
                Err("context_length_exceeded".into())
            } else {
                reply_text("recovered")
            }
        }
    })));
    Turn::default().register(&mut pctx);
    impromptu_turn::TurnRetry::default().register(&mut pctx);
    pctx.set_system_prompt("BASE");
    pctx.tool(Func::tool(spec_t("keep"), |_| async { Ok(Output::text("ok")) }));
    pctx.tool(Func::tool(spec_t("drop"), |_| async { Ok(Output::text("ok")) }));
    pctx.on("patcher.start", ["app.start"], |_, _| async {
        Ok(Output::default().with_patch(StatePatch {
                prepend_system: Some("TOP".into()),
                append_system: Some("BOT".into()),
                allow_tools: Some(vec!["keep".into(), "drop".into()]),
                deny_tools: Some(vec!["drop".into()]),
                plugin_state_patch: std::collections::BTreeMap::from([("patcher.ready".into(), json!(true))]),
            ..Default::default()
        }))
    });
    pctx.on("patcher.err", ["model.error"], |_, _| async {
        Ok(Output::default().with_patch(StatePatch {
                replace_messages: Some(vec![Message::user("trimmed")]),
                plugin_state_patch: std::collections::BTreeMap::from([("patcher.compacted".into(), json!(1))]),
            ..Default::default()
        }))
    });
    pctx.source(|s, _| async move {
        s.push(ext("hello"));
    });
    tmo(3, pctx.run()).await.unwrap();
    assert_eq!(pctx.turn_state().messages.last().map(|m| m.content.as_str()), Some("recovered"));
    assert_eq!(pctx.turn_state().system_prompt, "TOP\nBASE\nBOT");
    assert_eq!(pctx.turn_state().plugin_state.get("patcher.ready"), Some(&json!(true)));
    assert_eq!(pctx.turn_state().plugin_state.get("patcher.compacted"), Some(&json!(1)));
    let msgs = seen_msgs.lock().unwrap();
    assert_eq!(msgs[0][0].content, "TOP\nBASE\nBOT");
    assert_eq!(msgs[1].len(), 1);
    assert_eq!(msgs[1][0].role, "user");
    assert_eq!(strip_now_stamp(&msgs[1][0].content), "trimmed");
}

#[tokio::test]
async fn turn_loop_preempts_mid_model_on_interrupt_without_losing_turn_done() {
    let seen_done = Arc::new(AtomicUsize::new(0));
    let sd = seen_done.clone();
    let in_model = Arc::new(tokio::sync::Notify::new());
    let im = in_model.clone();
    let mut ctx = Context::with_model(Arc::new(common::AsyncModel(move |_| {
        let im = im.clone();
        async move {
            im.notify_one();
            std::future::pending().await
        }
    })));
    ctx.on("done_obs", ["turn.done"], move |i, _| {
        assert_eq!(i.event.payload["status"], json!("preempted"));
        assert_eq!(i.event.payload["reason"], json!(PreemptReason::Interrupt(json!(null)).status_reason()));
        sd.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    let q = EventQueue::default();
    q.push(Event::new("external", json!({"source": "cli", "text": "go"})));
    let q_int = q.clone();
    tokio::spawn(async move {
        in_model.notified().await;
        q_int.push(Event::new("interrupt", json!({"why": "cancel"})).with_priority(10));
        q_int.push(Event::new("shutdown", json!(null)));
    });
    ctx.event_queue = Some(q);
    let _ = run_turn_loop(&mut ctx).await;
    assert_eq!(seen_done.load(Ordering::SeqCst), 1);
}

#[test]
fn repair_unmatched_tool_calls_handles_partial_results_and_idempotency() {
    use impromptu_turn::{Message, ToolCall, ToolResult};
    use impromptu_turn::repair_unmatched_tool_calls;

    let mut msgs = vec![
        Message::user("go"),
        Message {
            role: "model".into(),
            calls: vec![
                ToolCall { id: "c1".into(), name: "a".into(), args: json!({}), signature: None },
                ToolCall { id: "c2".into(), name: "b".into(), args: json!({}), signature: None },
            ],
            ..Default::default()
        },
        Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: "c1".into(),
                name: "a".into(),
                output: Ok("ok".into()),
                parts: Vec::new(),
            }],
            ..Default::default()
        },
    ];
    let n1 = repair_unmatched_tool_calls(&mut msgs, "interrupt");
    assert_eq!(n1, 1);
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[2].results.len(), 2);
    assert_eq!(msgs[2].results[1].id, "c2");
    assert_eq!(msgs[2].results[1].output, Err("[preempted: interrupt]".into()));

    // Idempotent second pass synthesizes 0 entries.
    assert_eq!(repair_unmatched_tool_calls(&mut msgs, "interrupt"), 0);

    // Multiple empty-ID ToolCalls must NOT collapse into one HashSet entry.
    let mut empty_id_msgs = vec![
        Message::user("go"),
        Message {
            role: "model".into(),
            calls: vec![
                ToolCall { id: String::new(), name: "a".into(), args: json!({}), signature: None },
                ToolCall { id: String::new(), name: "b".into(), args: json!({}), signature: None },
            ],
            ..Default::default()
        },
        Message {
            role: "user".into(),
            results: vec![ToolResult {
                id: String::new(),
                name: "a".into(),
                output: Ok("ok".into()),
                parts: Vec::new(),
            }],
            ..Default::default()
        },
    ];
    let n_empty = repair_unmatched_tool_calls(&mut empty_id_msgs, "interrupt");
    assert_eq!(n_empty, 1, "second empty-ID call must still receive a synthesized result");
    assert_eq!(empty_id_msgs[1].calls[0].id, "call_r_1_1");
    assert_eq!(empty_id_msgs[1].calls[1].id, "call_r_1_2");
    assert_eq!(empty_id_msgs[2].results.len(), 2);
    assert_eq!(empty_id_msgs[2].results[0].id, "call_r_1_1");
    assert_eq!(empty_id_msgs[2].results[1].id, "call_r_1_2");
    assert_eq!(empty_id_msgs[2].results[1].output, Err("[preempted: interrupt]".into()));
}

#[tokio::test]
async fn turn_loop_preemption_mid_tool_synthesizes_tool_results_and_recovers_next_turn() {
    let in_tool = Arc::new(tokio::sync::Notify::new());
    let it = in_tool.clone();

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![ToolCall {
            id: "c_slow".into(),
            name: "slow_tool".into(),
            args: json!({}),
            signature: None,
        }]),
        reply_text("recovered-ok"),
    ]));
    let mut ctx = Context::with_model(model);
    ctx.tool(Func::tool(spec_t("slow_tool"), move |_| {
        let it = it.clone();
        async move {
            it.notify_one();
            std::future::pending::<Result<Output, String>>().await
        }
    }));

    let q = EventQueue::default();
    q.push(Event::new("external", json!({"source": "cli", "text": "first"})));
    let q_ctl = q.clone();
    tokio::spawn(async move {
        in_tool.notified().await;
        q_ctl.push(Event::new("interrupt", json!({"why": "user cancel"})).with_priority(10));
    });
    ctx.event_queue = Some(q);
    let _ = run_turn_loop(&mut ctx).await;

    // Immediately verify a follow-up turn runs cleanly on the repaired history.
    ctx.event_queue = None;
    ctx.update_turn_state(|s| s.shutting_down = false);
    let turn2 = run_single_turn_prompt(&mut ctx, "second").await.unwrap();
    assert_eq!(turn2, "recovered-ok");

    let observed = &ctx.turn_state().messages;
    assert_eq!(
        observed.len(),
        5,
        "expected user, model(call), user(synthesized result), user(second), model(recovered): {observed:?}"
    );
    assert_eq!(observed[1].calls[0].id, "c_slow");
    assert_eq!(observed[2].role, "user");
    assert_eq!(observed[2].results.len(), 1);
    assert_eq!(observed[2].results[0].id, "c_slow");
    assert_eq!(observed[2].results[0].name, "slow_tool");
    assert_eq!(observed[2].results[0].output, Err("[preempted: interrupt]".into()));
    assert_eq!(observed[3].content, "second");
    assert_eq!(observed[4].content, "recovered-ok");
}

#[tokio::test]
async fn turn_error_triggers_on_step_abort_and_missing_model_but_not_turn_denied() {
    let emitted = Arc::new(Mutex::new(Vec::<Value>::new()));
    let em = emitted.clone();
    let mut ctx = Context::default();
    Turn::default().register(&mut ctx);
    ctx.on("obs_err", [TURN_ERROR_EVENT], move |inp, _| {
        let em = em.clone();
        let pl = inp.event.payload.clone();
        async move {
            em.lock().unwrap().push(pl);
            Ok(Output::default())
        }
    });
    let err = run_single_turn_prompt(&mut ctx, "no-model").await.unwrap_err();
    assert!(err.contains("no model configured"), "got {err}");
    assert_eq!(emitted.lock().unwrap().len(), 1);
    assert_eq!(ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["status"], json!("error"));
    assert_eq!(ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["consecutive_errors"], json!(1));
    assert_eq!(ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["last_error_suppressed"], json!(false));

    let single_tok = "x".repeat(200_000);
    let bounded = impromptu_turn::summarize_turn_error(&single_tok, 16);
    assert_eq!(bounded, "xxxxxxxxxxxxx...");

    // turn.start denied -> status="denied", must NOT emit turn.error.
    let em2 = Arc::new(Mutex::new(Vec::<Value>::new()));
    let em2_c = em2.clone();
    let mut dctx = Context::with_model(Arc::new(MockModel::scripted(vec![reply_text("unreachable")])));
    Turn::default().register(&mut dctx);
    dctx.on("deny_start", ["turn.start"], |_, _| async { Err("blocked by policy".into()) });
    dctx.on("obs_err", [TURN_ERROR_EVENT], move |inp, _| {
        let em2_c = em2_c.clone();
        let pl = inp.event.payload.clone();
        async move {
            em2_c.lock().unwrap().push(pl);
            Ok(Output::default())
        }
    });
    let derr = run_single_turn_prompt(&mut dctx, "go").await.unwrap_err();
    assert!(derr.contains("[turn denied: blocked by policy]"), "got {derr}");
    assert!(em2.lock().unwrap().is_empty(), "turn.start denial must not emit turn.error");
    assert_eq!(dctx.turn_state().plugin_state[TURN_STATE_KEY]["status"], json!("denied"));
}

#[tokio::test]
async fn model_error_does_not_poison_ctx_state_messages_across_wakes() {
    let emitted = Arc::new(Mutex::new(Vec::<Value>::new()));
    let em = emitted.clone();
    let seen = Arc::new(Mutex::new(Vec::<Vec<Message>>::new()));
    let seen_c = seen.clone();
    let model = Arc::new(MockModel::dynamic(move |msgs| {
        let mut g = seen_c.lock().unwrap();
        g.push(msgs.to_vec());
        if msgs.iter().any(|m| m.content.contains("wake 2")) {
            common::reply_text("recovered")
        } else {
            Err("cloud_a/model-alpha-high HTTP 400: function call turn must follow user turn".into())
        }
    }));
    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    ctx.on("obs_err", [TURN_ERROR_EVENT], move |inp, _| {
        let em = em.clone();
        let pl = inp.event.payload.clone();
        async move {
            em.lock().unwrap().push(pl);
            Ok(Output::default())
        }
    });

    let err = run_single_turn_prompt(&mut ctx, "wake 1").await.unwrap_err();
    assert!(err.contains("[model error:"), "got {err}");
    assert_eq!(ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["last_status"], json!("error"));
    assert!(
        ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("HTTP 400")
    );
    assert!(!emitted.lock().unwrap().is_empty());
    assert!(
        !ctx.turn_state()
            .messages
            .iter()
            .any(|m| m.role == "model" && m.content.contains("[model error:")),
        "ctx.turn_state().messages must not persist [model error: ...] poison turns: {:?}",
        ctx.turn_state().messages
    );

    // Next wake must recover cleanly without replaying any `[model error: ...]` model turn.
    ctx.event_queue = None;
    ctx.update_turn_state(|s| s.shutting_down = false);
    let ok = run_single_turn_prompt(&mut ctx, "wake 2").await.unwrap();
    assert_eq!(ok, "recovered");
    let reqs = seen.lock().unwrap();
    let last_req = reqs.last().unwrap();
    assert!(
        !last_req.iter().any(|m| m.content.contains("[model error:")),
        "replayed poisoned model error in next wake: {last_req:?}"
    );
}

#[tokio::test]
async fn step_abort_persists_model_record_and_repairs_pending_calls() {
    // 1. `step.start` abort (the path used by LoopBreaker) records `[step aborted: ...]`
    //    as a `role="model"` message and emits both `turn.done(status="error")` and `turn.error`.
    let emitted = Arc::new(Mutex::new(Vec::<Value>::new()));
    let em = emitted.clone();
    let (mut ctx, _) = turn_ctx(vec![reply_text("unreachable")]);
    ctx.on("abort_start", ["step.start"], |_, _| async {
        Err("bad_tool failed 3 consecutive times: permission denied".into())
    });
    ctx.on("obs_err", [TURN_ERROR_EVENT], move |inp, _| {
        let em = em.clone();
        let pl = inp.event.payload.clone();
        async move {
            em.lock().unwrap().push(pl);
            Ok(Output::default())
        }
    });
    let err = run_single_turn_prompt(&mut ctx, "run").await.unwrap_err();
    assert!(
        err.contains("[step aborted: bad_tool failed 3 consecutive times: permission denied]"),
        "got {err}"
    );
    let last = ctx.turn_state().messages.last().expect("expected persisted abort message").clone();
    assert_eq!(last.role, "model");
    assert!(
        last.content.contains("[step aborted: bad_tool failed 3 consecutive times"),
        "expected step abort persisted in ctx.turn_state().messages, got: {:?}",
        ctx.turn_state().messages
    );
    assert_eq!(emitted.lock().unwrap().len(), 1);
    assert_eq!(ctx.plugin_state_get(TURN_STATE_KEY).unwrap()["last_status"], json!("error"));

    // 2. `step.done` abort on a tool-call reply synthesizes the missing user tool result
    //    before the persisted `[step aborted: ...]` model turn so wire alternation stays valid.
    let (mut ctx2, _) = turn_ctx(vec![reply_calls(vec![ToolCall {
        id: "call_1".into(),
        name: "work".into(),
        args: json!({}),
        ..Default::default()
    }])]);
    ctx2.on("abort_done", ["step.done"], |_, _| async { Err("guard tripped".into()) });
    let err2 = run_single_turn_prompt(&mut ctx2, "run2").await.unwrap_err();
    assert!(err2.contains("[step aborted: guard tripped]"), "got {err2}");
    let msgs = &ctx2.turn_state().messages;
    assert_eq!(msgs.len(), 4, "expected [user, model(calls), user(repaired), model(abort)]: {msgs:?}");
    assert_eq!(msgs[1].role, "model");
    assert_eq!(msgs[1].calls.len(), 1);
    assert_eq!(msgs[2].role, "user");
    assert_eq!(msgs[2].results.len(), 1);
    assert_eq!(msgs[2].results[0].id, "call_1");
    assert_eq!(msgs[3].role, "model");
    assert!(msgs[3].content.contains("[step aborted: guard tripped]"));
}

#[tokio::test]
async fn r1_p1_turn_without_turn_retry_makes_single_attempt_and_populates_model_payloads() {
    use impromptu_turn::TurnRetry;

    // 1. Bare `Turn::default()` (without `TurnRetry` installed) sets `max_model_retries = 0`
    //    (matching OOP `TurnRuntime` when `turn_retry.enabled = false`), even if an external
    //    `model.error` observer sets `retry = true`.
    let attempts = Arc::new(AtomicUsize::new(0));
    let a1 = Arc::clone(&attempts);
    let make_fail_once = |ctr: Arc<AtomicUsize>| {
        Arc::new(MockModel::dynamic(move |_| {
            let n = ctr.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err("[model_error status=503 retryable=true] HTTP 503 service unavailable".into())
            } else {
                reply_text("recovered")
            }
        }))
    };

    let seen_events = Arc::new(Mutex::new(Vec::new()));
    let se1 = Arc::clone(&seen_events);
    let mut ctx_no_retry = Context::with_model(make_fail_once(a1));
    ctx_no_retry.plugin_state_insert("model_hint", json!({"model": "gemini/pro"}));
    Turn::default().register(&mut ctx_no_retry);
    ctx_no_retry.on("want_retry", ["model.call", "model.error", "model.done"], move |inp, _| {
        let se = Arc::clone(&se1);
        async move {
            let m = inp.payload()["model"].as_str().map(String::from);
            se.lock().unwrap().push((inp.kind().to_string(), m));
            if inp.kind() == "model.error" {
                Ok(Output::default().with_retry(true))
            } else {
                Ok(Output::default())
            }
        }
    });
    let err = run_single_turn_prompt(&mut ctx_no_retry, "hi")
        .await
        .expect_err("Turn without TurnRetry must not retry");
    assert!(err.contains("503"), "unexpected err: {err}");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        ctx_no_retry.plugin_state_get(TURN_STATE_KEY).unwrap()["max_model_retries"],
        json!(0)
    );
    let recorded = seen_events.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            ("model.call".into(), Some("gemini/pro".into())),
            ("model.error".into(), Some("gemini/pro".into())),
        ]
    );

    // 2. Installing `TurnRetry::default()` enables bounded retries AND propagates `"model"` on
    //    `model.call`, `model.error`, and `model.done`.
    let attempts2 = Arc::new(AtomicUsize::new(0));
    let seen2 = Arc::new(Mutex::new(Vec::new()));
    let se2 = Arc::clone(&seen2);
    let mut ctx_with_retry = Context::new();
    ctx_with_retry.plugin_state_insert("model_hint", json!({"model": "gemini/flash"}));
    ctx_with_retry.set_model(make_fail_once(Arc::clone(&attempts2)));
    Turn::default().register(&mut ctx_with_retry);
    TurnRetry::default().register(&mut ctx_with_retry);
    ctx_with_retry.on("spy_model", ["model.call", "model.error", "model.done"], move |inp, _| {
        let se = Arc::clone(&se2);
        async move {
            se.lock().unwrap().push((
                inp.kind().to_string(),
                inp.payload()["model"].as_str().map(String::from),
            ));
            Ok(Output::default())
        }
    });
    let reply = run_single_turn_prompt(&mut ctx_with_retry, "hi")
        .await
        .expect("Turn with TurnRetry must recover on attempt 1");
    assert_eq!(reply, "recovered");
    assert_eq!(attempts2.load(Ordering::SeqCst), 2);
    assert_eq!(
        seen2.lock().unwrap().clone(),
        vec![
            ("model.call".into(), Some("gemini/flash".into())),
            ("model.error".into(), Some("gemini/flash".into())),
            ("model.call".into(), Some("gemini/flash".into())),
            ("model.done".into(), Some("gemini/flash".into())),
        ]
    );
}

fn named_model<F>(id: Option<&'static str>, f: F) -> Arc<dyn impromptu_turn::Model>
where
    F: Fn(&[Message]) -> Result<ModelReply, String> + Send + Sync + 'static,
{
    struct NamedModel<F>(Option<&'static str>, F);
    impl<F> impromptu_turn::Model for NamedModel<F>
    where
        F: Fn(&[Message]) -> Result<ModelReply, String> + Send + Sync + 'static,
    {
        fn model_id(&self) -> Option<String> {
            self.0.map(String::from)
        }
        fn complete<'a, 'b, 'c, 'd, 'fut>(
            &'a self,
            msgs: &'b [Message],
            _: &'c [Value],
            _: impromptu_turn::ChunkSink<'d>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<ModelReply, String>> + Send + 'fut>,
        >
        where
            'a: 'fut,
            'b: 'fut,
            'c: 'fut,
            'd: 'fut,
            Self: 'fut,
        {
            let r = (self.1)(msgs);
            Box::pin(async move { r })
        }
    }
    Arc::new(NamedModel(id, f))
}

#[tokio::test]
async fn step_decision_pipeline_across_model_tool_and_turn_hooks_with_precedence() {
    use impromptu_turn::{StepDecision, TurnPark};
    use impromptu_turn::TurnRetry;

    // 1. Precedence `Fail > Park > Retry`: `Park` overrides `TurnRetry`'s `Retry` on `model.error`
    //    (1 model call before park, 0 fatal `turn.error`), and `Fail` overrides both `Park` + `Retry`.
    let calls = Arc::new(AtomicUsize::new(0));
    let c_ref = Arc::clone(&calls);
    let make_fail_first = |ctr: Arc<AtomicUsize>, id: &'static str| {
        named_model(Some(id), move |_| {
            let n = ctr.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err("HTTP 429 quota exhausted".into())
            } else {
                Ok(ModelReply { text: format!("ok-after-{n}"), ..Default::default() })
            }
        })
    };

    let lifecycle = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let lc = Arc::clone(&lifecycle);
    let mut ctx = Context::new();
    ctx.set_model(make_fail_first(c_ref, "acme/alpha"));
    Turn::default().register(&mut ctx);
    TurnRetry::default().register(&mut ctx);
    ctx.on(
        "park_on_429",
        ["model.error"],
        |inp, _| async move {
            if inp.payload()["error"].as_str().unwrap_or("").contains("429") {
                Ok(Output::default().with_decision(StepDecision::Park(TurnPark::new(
                    "quota cooldown",
                    ["quota.cleared", "model.swap"],
                    Some(35),
                ))))
            } else {
                Ok(Output::default())
            }
        },
    );
    ctx.on(
        "record_lifecycle",
        ["turn.parked", "turn.resumed", "turn.error"],
        move |inp, _| {
            let lc = Arc::clone(&lc);
            async move {
                lc.lock()
                    .unwrap()
                    .push((inp.kind().to_string(), inp.payload().clone()));
                Ok(Output::default())
            }
        },
    );

    let reply = run_single_turn_prompt(&mut ctx, "hello park")
        .await
        .expect("Park must override Retry, wake on timeout, and succeed");
    assert_eq!(reply, "ok-after-1");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let evs = lifecycle.lock().unwrap().clone();
    assert_eq!(evs.len(), 2, "expected [turn.parked, turn.resumed] with 0 turn.error: {evs:?}");
    assert_eq!(evs[0].0, "turn.parked");
    assert_eq!(evs[0].1["reason"], json!("quota cooldown"));
    assert_eq!(evs[0].1["wake_on"], json!(["quota.cleared", "model.swap"]));
    assert_eq!(evs[1].0, "turn.resumed");
    assert_eq!(evs[1].1["wake_source"], json!("timeout"));

    // Confirm tape integrity + automatic `Message.model` stamping from `Model::model_id()`:
    // exact 1 user turn + 1 assistant turn stamped with `Some("acme/alpha")`.
    let msgs = ctx.turn_state().messages;
    assert_eq!(msgs.len(), 2, "no duplicate user turns across park/resume: {msgs:?}");
    assert_eq!(msgs[0].role, "user");
    assert_eq!(msgs[0].content, "hello park");
    assert_eq!(msgs[1].role, "model");
    assert_eq!(msgs[1].content, "ok-after-1");
    assert_eq!(msgs[1].model.as_deref(), Some("acme/alpha"));

    // 2. `Fail > Park > Retry` when all three fire on `model.call`: aborts immediately with 0 calls.
    let fail_calls = Arc::new(AtomicUsize::new(0));
    let mut ctx_fail = Context::new();
    ctx_fail.set_model(make_fail_first(Arc::clone(&fail_calls), "acme/alpha"));
    Turn::default().register(&mut ctx_fail);
    ctx_fail.on("r", ["model.call"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Retry { after_ms: Some(10) }))
    });
    ctx_fail.on("p", ["model.call"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Park(TurnPark::new(
            "should lose to Fail",
            ["wake"],
            Some(5_000),
        ))))
    });
    ctx_fail.on("f", ["model.call"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Fail {
            reason: Some("hard budget stop".into()),
        }))
    });
    let err = run_single_turn_prompt(&mut ctx_fail, "blocked")
        .await
        .expect_err("Fail must override Park and Retry");
    assert!(err.contains("hard budget stop"), "unexpected err: {err}");
    assert_eq!(fail_calls.load(Ordering::SeqCst), 0);

    // 3. `tool.error` -> `Retry { after_ms }` then `Park { wake_on }` preserves parallel tool
    //    results and exact tape history without re-running completed sibling tools or duplicating
    //    user/assistant messages.
    let ok_tool_runs = Arc::new(AtomicUsize::new(0));
    let flaky_tool_runs = Arc::new(AtomicUsize::new(0));
    let model_step = Arc::new(AtomicUsize::new(0));
    let ms_ref = Arc::clone(&model_step);
    let mut ctx_tool = Context::new();
    ctx_tool.set_model(named_model(Some("acme/tool-m"), move |msgs| {
        let s = ms_ref.fetch_add(1, Ordering::SeqCst);
        if s == 0 {
            reply_calls(vec![
                tc("c_ok", "good_tool", json!({})),
                tc("c_flaky", "flaky_tool", json!({})),
            ])
        } else {
            let last = msgs.last().expect("tool result turn");
            let summary: Vec<String> = last
                .results
                .iter()
                .map(|r| format!("{}={}", r.name, r.output.as_deref().unwrap_or("ERR")))
                .collect();
            reply_text(&summary.join(","))
        }
    }));
    let ok_r = Arc::clone(&ok_tool_runs);
    ctx_tool.tool(Func::tool(spec_t("good_tool"), move |_| {
        let ok_r = Arc::clone(&ok_r);
        async move {
            ok_r.fetch_add(1, Ordering::SeqCst);
            Ok(Output::text("GOOD"))
        }
    }));
    let fl_r = Arc::clone(&flaky_tool_runs);
    ctx_tool.tool(Func::tool(spec_t("flaky_tool"), move |_| {
        let fl_r = Arc::clone(&fl_r);
        async move {
            match fl_r.fetch_add(1, Ordering::SeqCst) {
                0 => Err("transient-1".into()),
                1 => Err("rate-limited-2".into()),
                _ => Ok(Output::text("RECOVERED")),
            }
        }
    }));
    Turn::default().register(&mut ctx_tool);
    ctx_tool.on("tool_policy", ["tool.error"], |inp, _| async move {
        let err = inp.payload()["error"].as_str().unwrap_or("");
        if err.contains("transient-1") {
            Ok(Output::default().with_decision(StepDecision::Retry { after_ms: Some(5) }))
        } else if err.contains("rate-limited-2") {
            Ok(Output::default().with_decision(StepDecision::Park(TurnPark::new(
                "tool rate limit",
                ["tool.ready"],
                Some(25),
            ))))
        } else {
            Ok(Output::default())
        }
    });
    let out = run_single_turn_prompt(&mut ctx_tool, "run both tools").await.unwrap();
    assert_eq!(out, "good_tool=GOOD,flaky_tool=RECOVERED");
    assert_eq!(ok_tool_runs.load(Ordering::SeqCst), 1, "healthy sibling tool ran once");
    assert_eq!(flaky_tool_runs.load(Ordering::SeqCst), 3, "1 initial + 1 Retry + 1 Park resume");
    let t_msgs = ctx_tool.turn_state().messages;
    assert_eq!(t_msgs.len(), 4, "[user, assistant(calls), user(results), assistant(final)]");
    assert_eq!(t_msgs[2].results.len(), 2, "zero lost tool results across Park");
    assert_eq!(t_msgs[1].model.as_deref(), Some("acme/tool-m"));
    assert_eq!(t_msgs[3].model.as_deref(), Some("acme/tool-m"));

    // 4. `turn.error` -> `Park` recovers a fatal error into a clean retry without duplicating the
    //    user prompt.
    let te_calls = Arc::new(AtomicUsize::new(0));
    let mut ctx_te = Context::new();
    ctx_te.set_model(make_fail_first(Arc::clone(&te_calls), "acme/beta"));
    Turn::default().register(&mut ctx_te);
    ctx_te.on("recover_turn_error", ["turn.error"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Park(TurnPark::new(
            "turn error cooldown",
            ["quota.cleared"],
            Some(20),
        ))))
    });
    let te_reply = run_single_turn_prompt(&mut ctx_te, "recover me").await.unwrap();
    assert_eq!(te_reply, "ok-after-1");
    let te_msgs = ctx_te.turn_state().messages;
    assert_eq!(
        te_msgs.iter().filter(|m| m.role == "user").count(),
        1,
        "user prompt must not duplicate on turn.error Park recovery: {te_msgs:?}"
    );
}

#[tokio::test]
async fn parked_turn_wakes_on_event_store_relay_live_model_slot_swap_ignores_bad_swap_and_cancels()
{
    use impromptu_turn::{StepDecision, TurnPark};
    use std::time::Instant;
    use tokio::sync::Notify;

    let make_always_429 = |ctr: Arc<AtomicUsize>| {
        named_model(Some("bare/throttled"), move |_| {
            ctr.fetch_add(1, Ordering::SeqCst);
            Err("HTTP 429 exhausted".into())
        })
    };

    // 1. Live `model.swap` while parked: failed swap (`Err`) keeps turn parked (0 extra calls to
    //    `bare/throttled`, 0 `turn.resumed`), then valid `model.swap` installs `ModelSlot(fresh)`
    //    via `Output.extensions` (zero swap logic in `Turn`), wakes with 0 jitter even when
    //    `jitter_ms = 500` is configured for `quota.cleared`, and completes on `bare/fresh`.
    let throttled_calls = Arc::new(AtomicUsize::new(0));
    let fresh_seen = Arc::new(Mutex::new(Vec::<Vec<Message>>::new()));
    let fs_ref = Arc::clone(&fresh_seen);
    let fresh_model = named_model(Some("bare/fresh"), move |msgs| {
        fs_ref.lock().unwrap().push(msgs.to_vec());
        reply_text("served-by-fresh")
    });
    let parked_notify = Arc::new(Notify::new());
    let pn = Arc::clone(&parked_notify);
    let resumes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let rs = Arc::clone(&resumes);

    let mut ctx = Context::new();
    // Seed a prior turn stamped with `bare/throttled` to verify history + model-stamp continuity.
    ctx.set_turn_state(impromptu_turn::TurnState {
        messages: vec![
            Message::user("earlier"),
            Message {
                role: "model".into(),
                content: "first-reply".into(),
                signature: Some("sig-a".into()),
                model: Some("bare/throttled".into()),
                ..Default::default()
            },
        ]
        .into(),
        ..Default::default()
    });
    ctx.set_model(make_always_429(Arc::clone(&throttled_calls)));
    Turn::default().register(&mut ctx);
    ctx.on("park_429", ["model.error"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Park(
            TurnPark::new("429 park", ["quota.cleared", "model.swap"], Some(30_000))
                .with_jitter(500, ["quota.cleared"]),
        )))
    });
    ctx.on("swap_handler", ["model.swap"], move |inp, _| {
        let fm = Arc::clone(&fresh_model);
        async move {
            match inp.payload()["model"].as_str() {
                Some("bare/fresh") => Ok(Output::default()
                    .with_model_slot(fm)
                    .with_plugin_state("model_hint", &json!({"model": "bare/fresh"}))),
                other => Err(format!("unknown model {other:?}")),
            }
        }
    });
    ctx.on("watch_park", ["turn.parked", "turn.resumed"], move |inp, _| {
        let pn = Arc::clone(&pn);
        let rs = Arc::clone(&rs);
        async move {
            if inp.kind() == "turn.parked" {
                pn.notify_one();
            } else {
                rs.lock().unwrap().push(inp.payload().clone());
            }
            Ok(Output::default())
        }
    });

    let q = EventQueue::default();
    q.push(Event::new("external", json!({"source": "cli", "text": "continue after swap"})));
    ctx.event_queue = Some(q.clone());
    let turn_fut = tokio::spawn(async move {
        let r = run_turn_loop(&mut ctx).await;
        (ctx, r)
    });

    tokio::time::timeout(Duration::from_secs(2), parked_notify.notified())
        .await
        .expect("turn must park on 429");
    assert_eq!(throttled_calls.load(Ordering::SeqCst), 1);

    // Push an unrelated event and an INVALID `model.swap` — turn MUST stay parked!
    q.push(Event::new("unrelated.ping", json!({})).with_priority(1));
    q.push(Event::new("model.swap", json!({"model": "bare/bogus"})).with_priority(1));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(
        throttled_calls.load(Ordering::SeqCst),
        1,
        "invalid model.swap must keep parked turn parked without retrying throttled model"
    );
    assert!(resumes.lock().unwrap().is_empty(), "invalid swap must not emit turn.resumed");

    // Push a VALID `model.swap` — wakes immediately (0ms jitter) and runs on `bare/fresh`.
    let swap_t0 = Instant::now();
    q.push(Event::new("model.swap", json!({"model": "bare/fresh"})).with_priority(1));
    q.push(Event::new("shutdown", json!(null)));
    let (ctx, res) = tokio::time::timeout(Duration::from_secs(2), turn_fut)
        .await
        .expect("valid model.swap must wake parked turn promptly")
        .unwrap();
    let out = res.expect("turn succeeded after swap");
    assert!(
        swap_t0.elapsed() < Duration::from_millis(350),
        "model.swap must bypass quota.cleared jitter, elapsed={:?}",
        swap_t0.elapsed()
    );
    assert_eq!(out.as_text(), Some("served-by-fresh"));
    let r_evs = resumes.lock().unwrap().clone();
    assert_eq!(r_evs.len(), 1);
    assert_eq!(r_evs[0]["wake_source"], json!("event"));
    assert_eq!(r_evs[0]["wake_event"], json!("model.swap"));
    assert!(r_evs[0]["parked_ms"].as_u64().unwrap() < 400);

    let seen = fresh_seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].len(), 3, "full conversation preserved across park + swap");
    assert_eq!(seen[0][1].model.as_deref(), Some("bare/throttled"));
    assert_eq!(seen[0][1].signature.as_deref(), Some("sig-a"));
    assert_eq!(strip_now_stamp(&seen[0][2].content), "continue after swap");

    let final_msgs = ctx.turn_state().messages;
    assert_eq!(final_msgs.len(), 4);
    assert_eq!(final_msgs[1].model.as_deref(), Some("bare/throttled"));
    assert_eq!(final_msgs[2].content, "continue after swap");
    assert_eq!(final_msgs[3].model.as_deref(), Some("bare/fresh"));

    // 2. Relayed `store.event { kind: "quota.cleared" }` wakes a parked turn and applies jitter.
    let gate = Arc::new(AtomicUsize::new(0));
    let g_ref = Arc::clone(&gate);
    let pn2 = Arc::new(Notify::new());
    let pn2_c = Arc::clone(&pn2);
    let rs2 = Arc::new(Mutex::new(Vec::<Value>::new()));
    let rs2_c = Arc::clone(&rs2);
    let mut ctx2 = Context::new();
    ctx2.set_model(named_model(Some("bare/gated"), move |_| {
        if g_ref.load(Ordering::SeqCst) == 0 {
            Err("HTTP 429 wait".into())
        } else {
            reply_text("unblocked")
        }
    }));
    Turn::default().register(&mut ctx2);
    ctx2.on("p2", ["model.error"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Park(
            TurnPark::new("wait store clear", ["quota.cleared"], Some(30_000))
                .with_jitter(25, ["quota.cleared"]),
        )))
    });
    ctx2.on("w2", ["turn.parked", "turn.resumed"], move |inp, _| {
        let pn = Arc::clone(&pn2_c);
        let rs = Arc::clone(&rs2_c);
        async move {
            if inp.kind() == "turn.parked" {
                pn.notify_one();
            } else {
                rs.lock().unwrap().push(inp.payload().clone());
            }
            Ok(Output::default())
        }
    });
    let q2 = EventQueue::default();
    q2.push(Event::new("external", json!({"source": "cli", "text": "go"})));
    ctx2.event_queue = Some(q2.clone());
    let f2 = tokio::spawn(async move { run_turn_loop(&mut ctx2).await });
    tokio::time::timeout(Duration::from_secs(2), pn2.notified()).await.unwrap();
    gate.store(1, Ordering::SeqCst);
    let clear_t0 = Instant::now();
    q2.push(Event::new(
        "store.event",
        json!({"kind": "quota.cleared", "payload": {"model": "x"}}),
    ));
    q2.push(Event::new("shutdown", json!(null)));
    let r2 = tokio::time::timeout(Duration::from_secs(2), f2).await.unwrap().unwrap().unwrap();
    assert!(clear_t0.elapsed() >= Duration::from_millis(20), "jitter must stagger wake");
    assert_eq!(r2.as_text(), Some("unblocked"));
    let r2_evs = rs2.lock().unwrap().clone();
    assert_eq!(r2_evs[0]["wake_event"], json!("quota.cleared"));
    assert!(r2_evs[0]["parked_ms"].as_u64().unwrap() >= 20);

    // 3. `stop` event cancels a 60s parked turn immediately.
    let pn3 = Arc::new(Notify::new());
    let pn3_c = Arc::clone(&pn3);
    let mut ctx3 = Context::new();
    ctx3.set_model(make_always_429(Arc::new(AtomicUsize::new(0))));
    Turn::default().register(&mut ctx3);
    ctx3.on("p3", ["model.error"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Park(TurnPark::new(
            "long park",
            ["quota.cleared"],
            Some(60_000),
        ))))
    });
    ctx3.on("w3", ["turn.parked"], move |_, _| {
        pn3_c.notify_one();
        async { Ok(Output::default()) }
    });
    let q3 = EventQueue::default();
    q3.push(Event::new("external", json!({"source": "cli", "text": "cancel me"})));
    ctx3.event_queue = Some(q3.clone());
    let f3 = tokio::spawn(async move { run_turn_loop(&mut ctx3).await });
    tokio::time::timeout(Duration::from_secs(2), pn3.notified()).await.unwrap();
    let stop_t0 = Instant::now();
    q3.push(Event::new("interrupt", json!(null)).with_priority(100));
    q3.push(Event::new("shutdown", json!(null)));
    let _ = tokio::time::timeout(Duration::from_secs(1), f3)
        .await
        .expect("parked turn must abort promptly on stop cancellation")
        .unwrap();
    assert!(stop_t0.elapsed() < Duration::from_millis(250));
}

#[tokio::test]
async fn r1_unbounded_park_drains_on_eof_shutdown_and_finite_source_without_deadlock() {
    use impromptu_turn::{StepDecision, TurnPark};

    let cli_ev = |t: &str| Event::new("external", json!({"source": "cli", "text": t}));
    let ok_model = |txt: &'static str| Arc::new(MockModel::scripted(vec![reply_text(txt)]));

    // 1. Single-shot queue with `[user, shutdown]` and NO `ctx.deadline` / NO `sources`:
    //    unbounded `Park(None)` honors the trailing priority-0 EOF `shutdown` cleanly.
    let mut ctx1 = Context::new();
    ctx1.set_model(ok_model("never"));
    Turn::default().register(&mut ctx1);
    ctx1.on("park_forever", ["model.call"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Park(TurnPark::new(
            "quota_exhausted",
            ["model.swap"],
            None,
        ))))
    });
    let q1 = EventQueue::default();
    q1.push(cli_ev("single-shot"));
    q1.push(Event::new("shutdown", json!(null)));
    ctx1.event_queue = Some(q1);
    let r1 = tokio::time::timeout(Duration::from_secs(1), run_turn_loop(&mut ctx1))
        .await
        .expect("single-shot unbounded park with EOF shutdown must not deadlock")
        .unwrap();
    assert_ne!(r1.as_text(), Some("never"));

    // 2. Finite `ctx.source` that pushes `user` and returns (no EOF shutdown event):
    //    once all background sources drain, unbounded `Park(None)` terminates cleanly.
    let mut ctx2 = Context::new();
    ctx2.set_model(ok_model("never"));
    Turn::default().register(&mut ctx2);
    ctx2.on("park_forever", ["model.call"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Park(TurnPark::new(
            "quota_exhausted",
            ["model.swap"],
            None,
        ))))
    });
    ctx2.source(move |q, _| async move {
        q.push(cli_ev("finite-source"));
        tokio::time::sleep(Duration::from_millis(25)).await;
    });
    let r2 = tokio::time::timeout(Duration::from_secs(1), run_turn_loop(&mut ctx2))
        .await
        .expect("unbounded park with finished background source must not deadlock")
        .expect_err("orphaned unbounded park must terminate with an explicit error");
    assert!(
        r2.contains("no active wake source"),
        "expected orphaned-park failure text, got {r2:?}"
    );

    // 2b. Finite `ctx.source` exiting with priority-0 EOF `shutdown`:
    //     exits cleanly without hanging once the source finishes.
    let mut ctx2b = Context::new();
    ctx2b.set_model(ok_model("never"));
    Turn::default().register(&mut ctx2b);
    ctx2b.on("park_forever", ["model.call"], |_, _| async {
        Ok(Output::default().with_decision(StepDecision::Park(TurnPark::new(
            "quota_exhausted",
            ["model.swap"],
            None,
        ))))
    });
    ctx2b.source(move |q, _| async move {
        q.push(cli_ev("finite-eof"));
        tokio::time::sleep(Duration::from_millis(25)).await;
        q.push(Event::new("shutdown", json!(null)));
    });
    let r2b = tokio::time::timeout(Duration::from_secs(1), run_turn_loop(&mut ctx2b))
        .await
        .expect("finite source exiting with EOF shutdown must not deadlock")
        .unwrap();
    assert_ne!(r2b.as_text(), Some("never"));

    // 3. Timed `Park(Some(25))` with trailing priority-0 `shutdown` STILL completes the turn
    //    before processing the non-forced `shutdown`.
    let calls3 = Arc::new(AtomicUsize::new(0));
    let c3 = calls3.clone();
    let mut ctx3 = Context::new();
    ctx3.set_model(ok_model("timed-ok"));
    Turn::default().register(&mut ctx3);
    ctx3.on("park_once", ["model.call"], move |_, _| {
        let n = c3.fetch_add(1, Ordering::SeqCst);
        async move {
            let mut out = Output::default();
            if n == 0 {
                out = out.with_decision(StepDecision::Park(TurnPark::new(
                    "brief",
                    ["model.swap"],
                    Some(25),
                )));
            }
            Ok(out)
        }
    });
    let q3 = EventQueue::default();
    q3.push(cli_ev("timed"));
    q3.push(Event::new("shutdown", json!(null)));
    ctx3.event_queue = Some(q3);
    let r3 = tokio::time::timeout(Duration::from_secs(1), run_turn_loop(&mut ctx3))
        .await
        .expect("timed park must resume and finish")
        .unwrap();
    assert_eq!(r3.as_text(), Some("timed-ok"));

    // 4. Live `ctx.source` delivering `model.swap` wakes unbounded `Park(None)` and finishes.
    let calls4 = Arc::new(AtomicUsize::new(0));
    let c4 = calls4.clone();
    let mut ctx4 = Context::new();
    ctx4.set_model(ok_model("woke-ok"));
    Turn::default().register(&mut ctx4);
    ctx4.on("park_until_swap", ["model.call"], move |_, _| {
        let n = c4.fetch_add(1, Ordering::SeqCst);
        async move {
            let mut out = Output::default();
            if n == 0 {
                out = out.with_decision(StepDecision::Park(TurnPark::new(
                    "wait_swap",
                    ["model.swap"],
                    None,
                )));
            }
            Ok(out)
        }
    });
    ctx4.source(move |q, _| async move {
        q.push(cli_ev("live-source"));
        tokio::time::sleep(Duration::from_millis(30)).await;
        q.push(Event::new("model.swap", json!({"turn": false, "model": "alt"})));
        tokio::time::sleep(Duration::from_millis(30)).await;
        q.push(Event::new("shutdown", json!(null)));
    });
    let r4 = tokio::time::timeout(Duration::from_secs(1), run_turn_loop(&mut ctx4))
        .await
        .expect("live source waking unbounded park must complete")
        .unwrap();
    assert_eq!(r4.as_text(), Some("woke-ok"));
}

#[tokio::test]
async fn r1_host_syncs_active_model_slot_on_model_hint_state_patch() {
    let slot = impromptu_turn::plugin::ActiveModelSlot::default();
    let mut ctx = Context::new();
    ctx.extensions.insert(slot.clone());
    ctx.on("set_hint", ["test.swap"], |ev, _| async move {
        let mut out = Output::default();
        if let Some(m) = ev.payload()["model"].as_str() {
            out.state_patch.insert("model_hint".into(), Some(json!({"model": m})));
        } else {
            out.state_patch.insert("model_hint".into(), None);
        }
        Ok(out)
    });
    let q = EventQueue::default();
    let stop = impromptu_core::CancellationToken::new();
    ctx.dispatch_turn_event(
        Event::new("test.swap", json!({"model": "gemini/flash"})),
        1,
        &q,
        &stop,
    )
    .await
    .unwrap();
    assert_eq!(slot.get().as_deref(), Some("gemini/flash"));

    ctx.dispatch_turn_event(Event::new("test.swap", json!({})), 1, &q, &stop)
        .await
        .unwrap();
    assert_eq!(slot.get(), None);

    ctx.plugin_state_insert("model_hint", json!({"model": "gemini/pro"}));
    assert_eq!(slot.get().as_deref(), Some("gemini/pro"));
    ctx.plugin_state_remove("model_hint");
    assert_eq!(slot.get(), None);
}

#[tokio::test]
async fn turn_step_cap_aborts_cleanly_and_supports_runtime_override_and_zero_disable() {
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "echo", json!({"n": 1}))]),
        reply_calls(vec![tc("c2", "echo", json!({"n": 2}))]),
        reply_calls(vec![tc("c3", "echo", json!({"n": 3}))]),
        reply_text("unreachable"),
    ]));
    let tool_runs = Arc::new(AtomicUsize::new(0));
    let tr = tool_runs.clone();
    let done_statuses = Arc::new(Mutex::new(Vec::<(u64, String, u64)>::new()));
    let ds = done_statuses.clone();

    let mut ctx = Context::with_model(model).with(|c| {
        Turn::new(TurnConfig { max_steps_per_turn: 3, ..Default::default() }).register(c);
        c.tool(Func::tool(spec_t("echo"), move |inp| {
            let tr = tr.clone();
            async move {
                tr.fetch_add(1, Ordering::SeqCst);
                Ok(Output::text(inp.payload().to_string()))
            }
        }));
        c.on("rec_done", ["turn.done"], move |inp, _| {
            let ds = ds.clone();
            async move {
                let pl = inp.payload();
                ds.lock().unwrap().push((
                    pl["turn"].as_u64().unwrap(),
                    pl["status"].as_str().unwrap().to_string(),
                    pl["steps"].as_u64().unwrap(),
                ));
                Ok(Output::default())
            }
        });
    });
    let q = EventQueue::default();
    q.push(ext("go"));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);

    let err = run_turn_loop_with(
        &mut ctx,
        TurnConfig { max_steps_per_turn: 3, ..Default::default() },
    )
    .await
    .unwrap_err();
    assert!(err.contains("turn step cap reached: step 4 exceeds max_steps_per_turn 3"), "got: {err}");
    assert_eq!(tool_runs.load(Ordering::SeqCst), 3);
    assert_eq!(done_statuses.lock().unwrap().as_slice(), &[(1, "error".to_string(), 3)]);
    let st = ctx.turn_state();
    assert!(st
        .messages
        .last()
        .is_some_and(|m| m.role == "model" && m.content.contains("turn step cap reached")));

    // Runtime `turn.config` override `max_steps_per_turn: 0` disables the cap.
    let model2 = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("a1", "echo", json!({"n": 1}))]),
        reply_calls(vec![tc("a2", "echo", json!({"n": 2}))]),
        reply_text("done-disabled"),
    ]));
    let mut ctx2 = Context::with_model(model2).with(|c| {
        Turn::new(TurnConfig { max_steps_per_turn: 1, ..Default::default() }).register(c);
        c.tool(Func::tool(spec_t("echo"), |_,| async { Ok(Output::text("ok")) }));
    });
    ctx2.plugin_state_insert("turn.config", json!({"max_steps_per_turn": 0}));
    let q2 = EventQueue::default();
    q2.push(ext("go"));
    q2.push(Event::new("shutdown", json!(null)));
    ctx2.event_queue = Some(q2);
    let out2 = run_turn_loop_with(
        &mut ctx2,
        TurnConfig { max_steps_per_turn: 1, ..Default::default() },
    )
    .await
    .unwrap();
    assert_eq!(out2.as_text(), Some("done-disabled"));
}

#[tokio::test]
async fn turn_compaction_thrash_guard_counts_per_turn_delta_across_proactive_and_reactive_loops() {
    // 1. Seed compaction_count = 5 before turn start so prior turns never trip a new turn.
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "noop", json!({}))]),
        reply_text("unreachable"),
    ]));
    let mut ctx = Context::with_model(model).with(|c| {
        Turn::new(TurnConfig { max_compactions_per_turn: 2, ..Default::default() }).register(c);
        c.tool(Func::tool(spec_t("noop"), |_| async { Ok(Output::text("ok")) }));
        c.on("bump_compaction", ["step.start"], |_, state| async move {
            let cur = impromptu_core::state_get(&state, "compaction")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.get("compaction_count").and_then(Value::as_u64))
                .unwrap_or(0);
            let mut out = Output::default();
            out.state_patch
                .insert("compaction".into(), Some(json!({"compaction_count": cur + 1})));
            Ok(out)
        });
    });
    ctx.plugin_state_insert("compaction", json!({"compaction_count": 5}));
    let q = EventQueue::default();
    q.push(ext("go"));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);

    let err = run_turn_loop_with(
        &mut ctx,
        TurnConfig { max_compactions_per_turn: 2, ..Default::default() },
    )
    .await
    .unwrap_err();
    assert!(
        err.contains(
            "compaction thrash guard tripped: 2 compaction(s) without write progress in turn 1 (limit 2)"
        ),
        "got: {err}"
    );

    // 2. Reactive `model.error` compaction thrashing within a single step trips without burning all retries.
    let err_calls = Arc::new(AtomicUsize::new(0));
    let ec = err_calls.clone();
    let mut scripted: Vec<Result<ModelReply, String>> =
        vec![Err("context length exceeded".into()); 10];
    scripted.push(reply_text("unreachable"));
    let model_rx = Arc::new(MockModel::scripted(scripted));
    let mut ctx2 = Context::with_model(model_rx).with(|c| {
        Turn::new(TurnConfig {
            max_model_retries: 8,
            max_compactions_per_turn: 2,
            ..Default::default()
        })
        .register(c);
        c.on("reactive_compact", ["model.error"], move |_, state| {
            let ec = ec.clone();
            async move {
                ec.fetch_add(1, Ordering::SeqCst);
                let cur = impromptu_core::state_get(&state, "compaction")
                    .await
                    .ok()
                    .flatten()
                    .and_then(|v| v.get("compaction_count").and_then(Value::as_u64))
                    .unwrap_or(0);
                let mut out = Output::default().with_retry(true);
                out.state_patch
                    .insert("compaction".into(), Some(json!({"compaction_count": cur + 1})));
                Ok(out)
            }
        });
    });
    let q2 = EventQueue::default();
    q2.push(ext("go"));
    q2.push(Event::new("shutdown", json!(null)));
    ctx2.event_queue = Some(q2);
    let err2 = run_turn_loop_with(
        &mut ctx2,
        TurnConfig { max_model_retries: 8, max_compactions_per_turn: 2, ..Default::default() },
    )
    .await
    .unwrap_err();
    assert!(
        err2.contains(
            "compaction thrash guard tripped: 2 compaction(s) without write progress in turn 1 (limit 2)"
        ),
        "got: {err2}"
    );
    assert_eq!(err_calls.load(Ordering::SeqCst), 2, "must abort immediately on 2nd compaction");

    // 3. Genuine write progress (`edit_file`) resets the no-progress window so >2 compactions succeed,
    //    AND `compaction_count` hydrated during `turn.start` is re-baselined without false-tripping step 1.
    let model_prog = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("e1", "edit_file", json!({"file_path": "a.rs"}))]),
        reply_calls(vec![tc("e2", "edit_file", json!({"file_path": "b.rs"}))]),
        reply_calls(vec![tc("e3", "edit_file", json!({"file_path": "c.rs"}))]),
        reply_text("write-active-ok"),
    ]));
    let mut ctx3 = Context::with_model(model_prog).with(|c| {
        Turn::new(TurnConfig { max_compactions_per_turn: 2, ..Default::default() }).register(c);
        c.tool(Func::tool(spec_t("edit_file"), |_| async { Ok(Output::text("edited")) }));
        c.on("hydrate_on_start", ["turn.start"], |_, _| async {
            let mut out = Output::default();
            out.state_patch
                .insert("compaction".into(), Some(json!({"compaction_count": 5})));
            Ok(out)
        });
        c.on("proactive_compact_each_step", ["model.call"], |_, state| async move {
            let cur = impromptu_core::state_get(&state, "compaction")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.get("compaction_count").and_then(Value::as_u64))
                .unwrap_or(0);
            let mut out = Output::default();
            out.state_patch
                .insert("compaction".into(), Some(json!({"compaction_count": cur + 1})));
            Ok(out)
        });
    });
    let q3 = EventQueue::default();
    q3.push(ext("go"));
    q3.push(Event::new("shutdown", json!(null)));
    ctx3.event_queue = Some(q3);
    let ok3 = run_turn_loop_with(
        &mut ctx3,
        TurnConfig { max_compactions_per_turn: 2, ..Default::default() },
    )
    .await
    .unwrap();
    assert_eq!(ok3.as_text(), Some("write-active-ok"));
}

#[tokio::test]
async fn turn_tool_spin_guard_detects_identical_batches_canonicalizes_keys_and_resets_on_change() {
    // 3 consecutive identical tool calls (with reordered JSON object keys!) trip limit 3 before the 3rd execution.
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("c1", "echo", json!({"a": 1, "b": 2}))]),
        reply_calls(vec![tc("c2", "echo", json!({"b": 2, "a": 1}))]),
        reply_calls(vec![tc("c3", "echo", json!({"a": 1, "b": 2}))]),
        reply_text("unreachable"),
    ]));
    let runs = Arc::new(AtomicUsize::new(0));
    let r = runs.clone();
    let mut ctx = Context::with_model(model).with(|c| {
        Turn::new(TurnConfig { max_identical_tool_steps: 3, ..Default::default() }).register(c);
        c.tool(Func::tool(spec_t("echo"), move |_| {
            let r = r.clone();
            async move {
                r.fetch_add(1, Ordering::SeqCst);
                Ok(Output::text("same"))
            }
        }));
    });
    let q = EventQueue::default();
    q.push(ext("spin"));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);

    let err = run_turn_loop_with(
        &mut ctx,
        TurnConfig { max_identical_tool_steps: 3, ..Default::default() },
    )
    .await
    .unwrap_err();
    assert!(
        err.contains(
            "tool spin guard tripped: repeated identical tool batch [echo] 3 consecutive times (limit 3)"
        ),
        "got: {err}"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 2, "3rd identical batch must be aborted before executing");
    // Check that the 3rd assistant tool call was repaired cleanly in messages so next turn stays valid!
    let msgs = &ctx.turn_state().messages;
    let call_msgs = msgs.iter().filter(|m| !m.calls.is_empty()).count();
    let result_msgs = msgs.iter().filter(|m| !m.results.is_empty()).count();
    assert_eq!(call_msgs, 3);
    assert_eq!(
        result_msgs, 3,
        "repair_unmatched_tool_calls must synthesize result for aborted 3rd call"
    );

    // Varying args resets the streak and succeeds even when total steps >= limit.
    let model_ok = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("v1", "echo", json!({"x": 1}))]),
        reply_calls(vec![tc("v2", "echo", json!({"x": 1}))]),
        reply_calls(vec![tc("v3", "echo", json!({"x": 2}))]),
        reply_calls(vec![tc("v4", "echo", json!({"x": 2}))]),
        reply_text("varied-ok"),
    ]));
    let mut ctx_ok = Context::with_model(model_ok).with(|c| {
        Turn::new(TurnConfig { max_identical_tool_steps: 3, ..Default::default() }).register(c);
        c.tool(Func::tool(spec_t("echo"), |_| async { Ok(Output::text("ok")) }));
    });
    let q_ok = EventQueue::default();
    q_ok.push(ext("vary"));
    q_ok.push(Event::new("shutdown", json!(null)));
    ctx_ok.event_queue = Some(q_ok);
    let res = run_turn_loop_with(
        &mut ctx_ok,
        TurnConfig { max_identical_tool_steps: 3, ..Default::default() },
    )
    .await
    .unwrap();
    assert_eq!(res.as_text(), Some("varied-ok"));
}

#[tokio::test]
async fn turn_tool_spin_guard_allows_non_error_wait_loops_and_trips_on_erroring_waits() {
    // >= 5 consecutive identical non-error `wait` calls succeed even when limit=4.
    let model_wait_ok = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("w1", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_calls(vec![tc("w2", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_calls(vec![tc("w3", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_calls(vec![tc("w4", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_calls(vec![tc("w5", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_text("wait-loop-ok"),
    ]));
    let mut ctx_ok = Context::with_model(model_wait_ok).with(|c| {
        Turn::new(TurnConfig { max_identical_tool_steps: 4, ..Default::default() }).register(c);
        c.tool(Func::tool(spec_t("wait"), |_| async {
            Ok(Output::text("{\"timed_out\":true}"))
        }));
    });
    let q_ok = EventQueue::default();
    q_ok.push(ext("poll"));
    q_ok.push(Event::new("shutdown", json!(null)));
    ctx_ok.event_queue = Some(q_ok);
    let ok = run_turn_loop_with(
        &mut ctx_ok,
        TurnConfig { max_identical_tool_steps: 4, ..Default::default() },
    )
    .await
    .unwrap();
    assert_eq!(ok.as_text(), Some("wait-loop-ok"));

    // 4 consecutive identical erroring `wait` calls STILL trip the spin guard cleanly.
    let model_wait_err = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("e1", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_calls(vec![tc("e2", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_calls(vec![tc("e3", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_calls(vec![tc("e4", "wait", json!({"since": 100, "mentions_only": true}))]),
        reply_text("unreachable"),
    ]));
    let mut ctx_err = Context::with_model(model_wait_err).with(|c| {
        Turn::new(TurnConfig { max_identical_tool_steps: 4, ..Default::default() }).register(c);
        c.tool(Func::tool(spec_t("wait"), |_| async {
            Err("transport disconnected".to_string())
        }));
    });
    let q_err = EventQueue::default();
    q_err.push(ext("poll-err"));
    q_err.push(Event::new("shutdown", json!(null)));
    ctx_err.event_queue = Some(q_err);
    let err = run_turn_loop_with(
        &mut ctx_err,
        TurnConfig { max_identical_tool_steps: 4, ..Default::default() },
    )
    .await
    .unwrap_err();
    assert!(
        err.contains(
            "tool spin guard tripped: repeated identical tool batch [wait] 4 consecutive error times (limit 4)"
        ),
        "got: {err}"
    );
}

#[tokio::test]
async fn turn_compaction_thrash_guard_emits_wire_only_warning_and_clears_on_write_progress() {
    let seen_last_user: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen_last_user);
    let call_idx = Arc::new(AtomicUsize::new(0));
    let call_idx_c = Arc::clone(&call_idx);
    let model = Arc::new(MockModel::dynamic(move |msgs| {
        let last = msgs
            .iter()
            .rfind(|m| m.role == "user")
            .map(|m| m.content.clone())
            .unwrap_or_default();
        seen_c.lock().unwrap().push(last);
        match call_idx_c.fetch_add(1, Ordering::SeqCst) {
            0 => reply_calls(vec![tc("c1", "noop", json!({}))]),
            1 => reply_calls(vec![tc("c2", "noop", json!({}))]),
            2 => reply_calls(vec![tc("c3", "edit_file", json!({"file_path": "a.rs"}))]),
            _ => reply_text("done"),
        }
    }));
    let step_idx = Arc::new(AtomicUsize::new(0));
    let step_idx_c = Arc::clone(&step_idx);
    let cfg = TurnConfig { max_compactions_per_turn: 3, ..Default::default() };
    let mut ctx = Context::with_model(model).with(|c| {
        Turn::new(cfg.clone()).register(c);
        c.tool(Func::tool(spec_t("noop"), |_| async { Ok(Output::text("ok")) }));
        c.tool(Func::tool(spec_t("edit_file"), |_| async { Ok(Output::text("edited")) }));
        c.on("bump_compaction_twice", ["step.start"], move |_, state| {
            let s = step_idx_c.fetch_add(1, Ordering::SeqCst);
            async move {
                let mut out = Output::default();
                if s == 1 || s == 2 {
                    let cur = impromptu_core::state_get(&state, "compaction")
                        .await
                        .ok()
                        .flatten()
                        .and_then(|v| v.get("compaction_count").and_then(Value::as_u64))
                        .unwrap_or(0);
                    out.state_patch
                        .insert("compaction".into(), Some(json!({"compaction_count": cur + 1})));
                }
                Ok(out)
            }
        });
    });
    let q = EventQueue::default();
    q.push(ext("inspect then edit"));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);

    let out = run_turn_loop_with(&mut ctx, cfg).await.unwrap();
    assert_eq!(out.as_text(), Some("done"));

    let seen = seen_last_user.lock().unwrap();
    assert_eq!(seen.len(), 4, "expected 4 model calls, got {seen:?}");
    assert!(!seen[0].contains("[context compacted:"), "step 1 should have no warning: {}", seen[0]);
    assert!(
        seen[1].contains("[context compacted: 1/3 without write progress")
            && seen[1].contains("2 remaining before abort"),
        "step 2 missing 1/3 warning: {}",
        seen[1]
    );
    assert!(
        seen[2].contains("[context compacted: 2/3 without write progress")
            && seen[2].contains("1 remaining before abort"),
        "step 3 missing 2/3 warning: {}",
        seen[2]
    );
    assert!(
        !seen[3].contains("[context compacted:"),
        "step 4 should clear warning after edit_file: {}",
        seen[3]
    );
    assert!(
        ctx.turn_state().messages.iter().all(|m| !m.content.contains("[context compacted:")),
        "warning must stay wire-only and never mutate persisted TurnState.messages"
    );
}

#[tokio::test]
async fn turn_step_budget_wire_notice_paces_drift_zero_edits_compaction_and_final_window() {
    let seen_last_user: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen_last_user);
    let call_idx = Arc::new(AtomicUsize::new(0));
    let call_idx_c = Arc::clone(&call_idx);
    let model = Arc::new(MockModel::dynamic(move |msgs| {
        let last = msgs
            .iter()
            .rfind(|m| m.role == "user")
            .map(|m| m.content.clone())
            .unwrap_or_default();
        seen_c.lock().unwrap().push(last);
        let idx = call_idx_c.fetch_add(1, Ordering::SeqCst);
        match idx {
            // Steps 1..=4: read-only exploration (distinct args so spin guard stays quiet).
            0..=3 => reply_calls(vec![tc("r", "read_file", json!({"offset": idx}))]),
            // Step 5 (sees read-drift notice): metadata-only write resets steps_since_write,
            // but file_writes_in_turn is still 0 so step 6 (50%) must still warn.
            4 => reply_calls(vec![tc("u", "task_update", json!({"step": idx}))]),
            // Step 6 (sees 0-file-edits half-budget notice): applies real file edit.
            5 => reply_calls(vec![tc("e", "edit_file", json!({"file_path": "lib.rs"}))]),
            // Steps 7..=11: continue incremental work through 75% (step 9) and final window.
            6..=10 => reply_calls(vec![tc("e", "edit_file", json!({"step": idx}))]),
            _ => reply_text("completed-within-budget"),
        }
    }));
    let model_call_idx = Arc::new(AtomicUsize::new(0));
    let mc_c = Arc::clone(&model_call_idx);
    let cfg =
        TurnConfig { max_steps_per_turn: 12, max_compactions_per_turn: 3, ..Default::default() };
    let mut ctx = Context::with_model(model).with(|c| {
        Turn::new(cfg.clone()).register(c);
        c.tool(Func::tool(spec_t("read_file"), |_| async { Ok(Output::text("lines")) }));
        c.tool(Func::tool(spec_t("task_update"), |_| async { Ok(Output::text("updated")) }));
        c.tool(Func::tool(spec_t("edit_file"), |_| async { Ok(Output::text("edited")) }));
        // Proactive compaction fires inside `model.call` on step 7 (index 6).
        c.on("compact_in_model_call", ["model.call"], move |_, state| {
            let idx = mc_c.fetch_add(1, Ordering::SeqCst);
            async move {
                let mut out = Output::default();
                if idx == 6 {
                    let cur = impromptu_core::state_get(&state, "compaction")
                        .await
                        .ok()
                        .flatten()
                        .and_then(|v| v.get("compaction_count").and_then(Value::as_u64))
                        .unwrap_or(0);
                    out.state_patch
                        .insert("compaction".into(), Some(json!({"compaction_count": cur + 1})));
                }
                Ok(out)
            }
        });
    });
    let q = EventQueue::default();
    q.push(ext("implement slice"));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);

    let out = run_turn_loop_with(&mut ctx, cfg).await.unwrap();
    assert_eq!(out.as_text(), Some("completed-within-budget"));

    let seen = seen_last_user.lock().unwrap();
    assert_eq!(seen.len(), 12);
    for quiet_step in 0..4 {
        assert!(
            !seen[quiet_step].contains("[turn step budget:"),
            "step {} should have no step-budget notice: {}",
            quiet_step + 1,
            seen[quiet_step]
        );
    }
    assert!(
        seen[4].contains("[turn step budget: step 5/12 (7 remaining; 4 steps without write progress)"),
        "step 5 missing read-drift notice: {}",
        seen[4]
    );
    assert!(
        seen[5].contains("[turn step budget: step 6/12 (6 remaining; 0 file edits so far)"),
        "step 6 missing zero-file-edits half-budget notice: {}",
        seen[5]
    );
    assert!(
        seen[6].contains("[context compacted: 1/3 without write progress")
            && seen[6].contains("[turn step budget: step 7/12 (5 remaining after context compaction)]"),
        "step 7 missing same-step model.call compaction + step anchor notices: {}",
        seen[6]
    );
    assert!(
        !seen[7].contains("[turn step budget:") && !seen[7].contains("[context compacted:"),
        "step 8 should return quiet after edit_file: {}",
        seen[7]
    );
    assert!(
        seen[8].contains("[turn step budget: step 9/12 (3 remaining)"),
        "step 9 missing 75% convergence notice: {}",
        seen[8]
    );
    assert!(
        seen[10].contains("[turn step budget: step 11/12 (1 remaining before hard abort)")
            && seen[10].contains("last step for tool calls")
            && seen[11].contains("[turn step budget: step 12/12 (0 remaining before hard abort)")
            && seen[11].contains("final model step; do not call tools"),
        "steps 11-12 missing final countdown/wrap-up notices: {:?} / {:?}",
        seen[10],
        seen[11]
    );
    assert!(
        ctx.turn_state().messages.iter().all(|m| {
            !m.content.contains("[turn step budget:") && !m.content.contains("[context compacted:")
        }),
        "step-budget and compaction notices must never mutate persisted TurnState.messages"
    );
}

#[tokio::test]
async fn turn_default_step_cap_is_200_wraps_up_cleanly_and_honors_explicit_overrides() {
    assert_eq!(DEFAULT_MAX_STEPS_PER_TURN, 200);
    assert_eq!(TurnConfig::default().max_steps_per_turn, 200);
    assert_eq!(TurnConfig::from_plugin_value(&Value::Null).unwrap().max_steps_per_turn, 200);
    assert_eq!(TurnConfig::from_plugin_value(&json!({})).unwrap().max_steps_per_turn, 200);
    for explicit in [0u32, 1, 50, 100, 300] {
        let from_val =
            TurnConfig::from_plugin_value(&json!({"max_steps_per_turn": explicit})).unwrap();
        assert_eq!(from_val.max_steps_per_turn, explicit);
        let overlaid = TurnConfig::default()
            .effective_for_config_val(Some(&json!({"max_steps_per_turn": explicit})))
            .unwrap();
        assert_eq!(overlaid.max_steps_per_turn, explicit);
    }

    // Default TurnConfig progresses past step 101, keeps the 25-step read-drift nudge, emits the
    // final-window checkpoint/wrap-up notices at 190/199/200, and completes cleanly on step 200
    // when the model finishes with a text-only checkpoint reply.
    let notices: Arc<Mutex<Vec<(usize, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let notices_c = Arc::clone(&notices);
    let call_idx = Arc::new(AtomicUsize::new(0));
    let call_idx_c = Arc::clone(&call_idx);
    let model = Arc::new(MockModel::dynamic(move |msgs| {
        let step = call_idx_c.fetch_add(1, Ordering::SeqCst) + 1;
        if matches!(step, 25 | 26 | 101 | 189 | 190 | 199 | 200) {
            let last = msgs
                .iter()
                .rfind(|m| m.role == "user")
                .map(|m| m.content.clone())
                .unwrap_or_default();
            notices_c.lock().unwrap().push((step, last));
        }
        if step < 200 {
            let tool = if step == 26 { "edit_file" } else { "read_file" };
            reply_calls(vec![tc("c", tool, json!({"s": step}))])
        } else {
            reply_text("checkpoint-at-200")
        }
    }));
    let mut ctx = Context::with_model(model).with(|c| {
        Turn::default().register(c);
        c.tool(Func::tool(spec_t("read_file"), |_| async { Ok(Output::text("ok")) }));
        c.tool(Func::tool(spec_t("edit_file"), |_| async { Ok(Output::text("ok")) }));
    });
    let q = EventQueue::default();
    q.push(ext("long task"));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);
    let out = run_turn_loop(&mut ctx).await.unwrap();
    assert_eq!(out.as_text(), Some("checkpoint-at-200"));
    assert_eq!(call_idx.load(Ordering::SeqCst), 200);

    let captured = std::mem::take(&mut *notices.lock().unwrap());
    let at = |s: usize| captured.iter().find(|(k, _)| *k == s).unwrap().1.as_str();
    assert!(!at(25).contains("[turn step budget:"), "step 25: {}", at(25));
    assert!(
        at(26).contains("[turn step budget: step 26/200 (174 remaining; 25 steps without write progress)"),
        "step 26: {}",
        at(26)
    );
    assert!(!at(101).contains("before hard abort"), "step 101: {}", at(101));
    assert!(!at(189).contains("before hard abort"), "step 189: {}", at(189));
    assert!(
        at(190).contains("[turn step budget: step 190/200 (10 remaining before hard abort)")
            && at(190).contains("checkpoint in-flight work"),
        "step 190: {}",
        at(190)
    );
    assert!(
        at(199).contains("[turn step budget: step 199/200 (1 remaining before hard abort)")
            && at(199).contains("last step for tool calls"),
        "step 199: {}",
        at(199)
    );
    assert!(
        at(200).contains("[turn step budget: step 200/200 (0 remaining before hard abort)")
            && at(200).contains("final model step; do not call tools"),
        "step 200: {}",
        at(200)
    );

    // Calling a tool on step 200 still runs that checkpoint tool call, then aborts at step 201
    // with the exact downstream-parsed step-cap message.
    let overflow_idx = Arc::new(AtomicUsize::new(0));
    let oi = Arc::clone(&overflow_idx);
    let tool_runs = Arc::new(AtomicUsize::new(0));
    let tr = Arc::clone(&tool_runs);
    let overflow_model = Arc::new(MockModel::dynamic(move |_| {
        let step = oi.fetch_add(1, Ordering::SeqCst) + 1;
        reply_calls(vec![tc("c", "edit_file", json!({"s": step}))])
    }));
    let mut ctx2 = Context::with_model(overflow_model).with(|c| {
        Turn::default().register(c);
        c.tool(Func::tool(spec_t("edit_file"), move |_| {
            let tr = Arc::clone(&tr);
            async move {
                tr.fetch_add(1, Ordering::SeqCst);
                Ok(Output::text("saved"))
            }
        }));
    });
    let q2 = EventQueue::default();
    q2.push(ext("overflow"));
    q2.push(Event::new("shutdown", json!(null)));
    ctx2.event_queue = Some(q2);
    let err = run_turn_loop(&mut ctx2).await.unwrap_err();
    assert_eq!(err, "[turn step cap reached: step 201 exceeds max_steps_per_turn 200]");
    assert_eq!(tool_runs.load(Ordering::SeqCst), 200);
}

#[tokio::test]
async fn turn_compaction_thrash_guard_trips_immediately_after_model_call_compaction() {
    let model_calls = Arc::new(AtomicUsize::new(0));
    let mc = Arc::clone(&model_calls);
    let model = Arc::new(MockModel::dynamic(move |_| {
        let idx = mc.fetch_add(1, Ordering::SeqCst);
        reply_calls(vec![tc("r", "read_file", json!({"offset": idx}))])
    }));
    let cfg = TurnConfig { max_compactions_per_turn: 2, ..Default::default() };
    let mut ctx = Context::with_model(model).with(|c| {
        Turn::new(cfg.clone()).register(c);
        c.tool(Func::tool(spec_t("read_file"), |_| async { Ok(Output::text("ok")) }));
        c.on("compact_each_model_call", ["model.call"], |_, state| async move {
            let cur = impromptu_core::state_get(&state, "compaction")
                .await
                .ok()
                .flatten()
                .and_then(|v| v.get("compaction_count").and_then(Value::as_u64))
                .unwrap_or(0);
            let mut out = Output::default();
            out.state_patch
                .insert("compaction".into(), Some(json!({"compaction_count": cur + 1})));
            Ok(out)
        });
    });
    let q = EventQueue::default();
    q.push(ext("go"));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);

    let err = run_turn_loop_with(&mut ctx, cfg).await.unwrap_err();
    assert!(
        err.contains(
            "compaction thrash guard tripped: 2 compaction(s) without write progress in turn 1 (limit 2)"
        ),
        "got: {err}"
    );
    assert_eq!(
        model_calls.load(Ordering::SeqCst),
        1,
        "2nd in-step model.call compaction must abort before invoking model a 2nd time"
    );
}

#[test]
fn stream_deadline_defaults_and_config_overlays() {
    use impromptu_turn::{
        StreamChunk, StreamDeadline, StreamDeadlineError, StructuredModelError,
        DEFAULT_MODEL_STREAM_IDLE_TIMEOUT_SECS, DEFAULT_MODEL_TIMEOUT_SECS,
    };

    assert_eq!(DEFAULT_MODEL_TIMEOUT_SECS, 300);
    assert_eq!(DEFAULT_MODEL_STREAM_IDLE_TIMEOUT_SECS, 120);
    let def = TurnConfig::default();
    assert_eq!(def.model_timeout_secs, 300);
    assert_eq!(def.model_stream_idle_timeout_secs, 120);
    assert_eq!(
        def.stream_deadline(),
        StreamDeadline {
            total: Some(Duration::from_secs(300)),
            idle: Some(Duration::from_secs(120)),
        }
    );

    let parsed = TurnConfig::from_plugin_value(&json!({
        "model_timeout_secs": 180,
        "model_stream_idle_timeout_secs": 60,
    }))
    .unwrap();
    assert_eq!(parsed.stream_deadline(), StreamDeadline::from_secs(180, 60));

    let disabled = parsed
        .effective_for_config_val(Some(&json!({
            "model_timeout_secs": 0,
            "model_stream_idle_timeout_secs": 0,
        })))
        .unwrap();
    assert_eq!(disabled.stream_deadline(), StreamDeadline { total: None, idle: None });

    for err in [
        StreamDeadlineError::Total(Duration::from_secs(300)),
        StreamDeadlineError::Idle(Duration::from_secs(120)),
    ] {
        let msg = err.format_structured();
        assert!(StreamDeadlineError::is_timeout_message(&msg), "{msg}");
        let se = StructuredModelError::parse_from_error(&msg);
        assert_eq!(se.status, Some(408));
        assert_eq!(se.error_kind.as_deref(), Some("timeout"));
        assert!(se.retryable);
    }
    assert!(StructuredModelError::parse_from_error("[model_error status=408] slow").retryable);
    assert!(StreamChunk::Thought(String::new()).is_empty());
    assert!(StreamChunk::Text(String::new()).is_empty());
    assert!(!StreamChunk::Thought("x".into()).is_empty());
    assert!(!StreamChunk::Text("x".into()).is_empty());
}

#[tokio::test]
async fn run_with_stream_deadline_allows_active_progress_and_aborts_idle_or_total() {
    use impromptu_turn::{
        run_with_stream_deadline, StreamActivity, StreamDeadline, StreamDeadlineError,
    };

    // Active progress spanning ~150ms exceeds idle=120ms in aggregate yet stays alive under total.
    let active = StreamActivity::default();
    let ok = run_with_stream_deadline(
        StreamDeadline {
            total: Some(Duration::from_secs(2)),
            idle: Some(Duration::from_millis(120)),
        },
        &active,
        async {
            for _ in 0..6 {
                tokio::time::sleep(Duration::from_millis(25)).await;
                active.touch();
            }
            "done"
        },
    )
    .await;
    assert_eq!(ok, Ok("done"));

    // Stalled stream with zero progress aborts on idle deadline.
    let stalled = StreamActivity::default();
    let idle_err = run_with_stream_deadline(
        StreamDeadline {
            total: Some(Duration::from_secs(2)),
            idle: Some(Duration::from_millis(40)),
        },
        &stalled,
        std::future::pending::<()>(),
    )
    .await;
    assert_eq!(idle_err, Err(StreamDeadlineError::Idle(Duration::from_millis(40))));

    // Trickling stream that stays busy still aborts on the total deadline.
    let trickle = StreamActivity::default();
    let total_err = run_with_stream_deadline(
        StreamDeadline {
            total: Some(Duration::from_millis(80)),
            idle: Some(Duration::from_millis(500)),
        },
        &trickle,
        async {
            loop {
                tokio::time::sleep(Duration::from_millis(15)).await;
                trickle.touch();
            }
        },
    )
    .await;
    assert_eq!(total_err, Err(StreamDeadlineError::Total(Duration::from_millis(80))));
}

#[tokio::test]
async fn turn_loop_aborts_hung_model_with_retryable_timeout_and_retries() {
    use impromptu_turn::TurnRetry;

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let first_dropped = Arc::new(AtomicBool::new(false));
    let calls_c = Arc::clone(&calls);
    let dropped_c = Arc::clone(&first_dropped);
    let model = Arc::new(AsyncModel(move |_msgs| {
        let n = calls_c.fetch_add(1, Ordering::SeqCst);
        let flag = Arc::clone(&dropped_c);
        async move {
            if n == 0 {
                let _guard = DropFlag(flag);
                std::future::pending::<Result<ModelReply, String>>().await
            } else {
                reply_text("recovered")
            }
        }
    }));

    let cfg = TurnConfig {
        max_model_retries: 1,
        model_timeout_secs: 1,
        model_stream_idle_timeout_secs: 0,
        ..Default::default()
    };
    let mut ctx = Context::with_model(model);
    Turn::new(cfg.clone()).register(&mut ctx);
    TurnRetry {
        max_model_retries: 1,
        retry_base_delay_ms: 0,
        retry_max_delay_ms: 0,
        ..Default::default()
    }
    .register(&mut ctx);

    let seen_errors = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_c = Arc::clone(&seen_errors);
    ctx.funcs.push(Func::on("observe_err", ["model.error"], move |inp, _| {
        let seen = Arc::clone(&seen_c);
        async move {
            seen.lock().unwrap().push(inp.payload().clone());
            Ok(Output::default())
        }
    }));

    let q = EventQueue::default();
    q.push(ext("hello"));
    q.push(Event::new("shutdown", json!(null)));
    ctx.event_queue = Some(q);

    let out = tokio::time::timeout(Duration::from_secs(5), run_turn_loop_with(&mut ctx, cfg))
        .await
        .expect("turn must not hang")
        .expect("turn must recover on retry");
    assert_eq!(out.as_text(), Some("recovered"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(first_dropped.load(Ordering::SeqCst), "hung attempt future must be dropped");

    let errs = seen_errors.lock().unwrap();
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert_eq!(errs[0]["status"], json!(408));
    assert_eq!(errs[0]["error_kind"], json!("timeout"));
    assert_eq!(errs[0]["retryable"], json!(true));
}

#[test]
fn core_agent_model_single_type_parity() {
    use std::any::TypeId;

    assert_eq!(
        TypeId::of::<impromptu_turn::TokenJob>(),
        TypeId::of::<impromptu_core::agent::model::TokenJob>()
    );
    assert_eq!(
        TypeId::of::<impromptu_turn::ModelReply>(),
        TypeId::of::<impromptu_core::agent::model::ModelReply>()
    );
    assert_eq!(
        TypeId::of::<impromptu_turn::ToolCall>(),
        TypeId::of::<impromptu_core::agent::model::ToolCall>()
    );
    assert_eq!(
        TypeId::of::<impromptu_turn::DoorClass>(),
        TypeId::of::<impromptu_core::agent::model::DoorClass>()
    );
}
