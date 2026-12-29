use schemars::JsonSchema;
use impromptu_turn::{schema_for, DoorClass, Message, ModelReply, Part, StatePatch, ToolAuthorizer, ToolCall, TurnState as State};
use impromptu_turn::{ContextToolExt, ContextTurnExt, EventPartsExt, FuncToolExt, OutputTurnExt};
use super::*;
use crate::common::EchoModel;

#[test] // allow_core_test
fn schema_context_and_path_shell_helpers() {
    #[derive(Deserialize, JsonSchema)]
    #[serde(rename_all = "snake_case")]
    enum Mode {
        FastRun,
        #[serde(rename = "dry-run")]
        DryRun,
        #[serde(skip)]
        Skip,
    }
    #[derive(Deserialize, JsonSchema)]
    struct Child {
        id: String,
    }
    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Args {
        /// Primary input path
        path: String,
        mode: Mode,
        #[serde(default)]
        retries: u32,
        children: Vec<Child>,
        #[serde(default)]
        extra: Option<Value>,
        #[serde(skip)]
        hidden: bool,
    }
    let a = Args {
        path: String::new(),
        mode: Mode::DryRun,
        retries: 0,
        children: vec![Child { id: String::new() }],
        extra: None,
        hidden: false,
    };
    assert!(
        a.path.is_empty()
            && a.retries == 0
            && a.children[0].id.is_empty()
            && a.extra.is_none()
            && !a.hidden
            && matches!(a.mode, Mode::DryRun)
    );
    let _ = (Mode::FastRun, Mode::Skip);
    let spec =
        json!({"name": "sample", "description": "Sample tool", "parameters": schema_for::<Args>()});
    let (p, s) = (&spec["parameters"], schema_for::<Args>());
    let pr = &p["properties"];
    assert_eq!((&p["type"], &p["additionalProperties"]), (&json!("object"), &json!(false)));
    assert_eq!(p["required"], json!(["path", "mode", "children"]));
    assert_eq!(pr["path"]["description"], "Primary input path");
    assert_eq!(pr["mode"]["enum"], json!(["fast_run", "dry-run"]));
    assert_eq!(
        (&pr["retries"]["type"], &pr["extra"]),
        (&json!("integer"), &json!({"default": null}))
    );
    assert_eq!(pr["children"]["items"]["properties"]["id"]["type"], "string");
    assert!(pr.get("hidden").is_none() && s.get("$schema").is_none() && s == *p);

    let (mut mc, ee) = (Context::default(), Context::with_model(Arc::new(EchoModel)));
    assert!(mc.model().is_none() && mc.clone().model().is_none());
    mc.set_model(Arc::new(EchoModel));
    assert!(ee.model().is_some() && ee.clone().model().is_some() && mc.model().is_some());
    let mh = json!({"model": "openai/gpt-4o", "context_tokens": 32_768});
    let mut hc = Context::default();
    hc.plugin_state_insert("model_hint", mh.clone());
    assert_eq!(hc.turn_state().plugin_state.get("model_hint"), Some(&mh));
    let q = EventQueue::default();
    for (k, p) in [("p0", 0), ("p10a", 10), ("p1", 1), ("pm5", -5), ("p10b", 10)] {
        q.push(Event::new(k, Value::Null).with_priority(p));
    }
    let order: Vec<_> = std::iter::from_fn(|| q.try_pop().map(|e| e.kind)).collect();
    assert_eq!(order, ["p10a", "p10b", "p1", "p0", "pm5"]);
}

#[tokio::test] // allow_core_test
async fn trusted_context_wildcards_loop_guard_and_pgid_guards() {
    #[derive(Deserialize, JsonSchema)]
    struct ProbeArgs {
        msg: String,
    }
    let evil = json!({"msg": "hi", "tenant_id": "evil", "trusted": {"tenant_id": "evil"}});
    let c0 = reply_calls(vec![tc("tc1", "raw", evil), tc("tc2", "typed", json!({"msg": "ok"}))]);
    let (mut ctx, reqs) = s_ctx(vec![c0, reply_text("done")]);
    let seen_cb = Arc::new(Mutex::new(None));
    let scb = seen_cb.clone();
    let raw = Func::tool(spec_t("raw"), |inp| async move {
        let __tr = inp.ctx().map(|c| c.trusted()).unwrap_or_default();
        let g = |k| __tr.get(k).and_then(Value::as_str).unwrap_or_default();
        let a = &inp.event.payload;
        let (m, ev) = (a["msg"].as_str().unwrap_or_default(), a["tenant_id"].as_str().unwrap_or_default());
        Ok(Output::text(format!("{m}|{}|{}|{ev}", g("tenant_id"), g("actor"))))
    });
    let typed = Func::tool_typed::<ProbeArgs, _, _>("typed", "p", |a, inp| async move {
        Ok(Output::text(format!(
            "{}@{}",
            a.msg,
            inp.ctx()
                .and_then(|c| c.trusted().get("tenant_id").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default()
        )))
    });
    ctx.set_trusted("tenant_id", "acme").set_trusted("actor", "alice");
    ctx.tool(raw).tool(typed);
    on_c(&mut ctx, "auth_cb", "turn.start", move |i, _| {
        *scb.lock().unwrap() = i
            .ctx()
            .and_then(|c| c.trusted().get("tenant_id").and_then(Value::as_str).map(str::to_string))
;
        <_>::default()
    });
    let mut c = ctx.clone();
    c.source(|s, _| async move {
        s.push(ext("run"));
    });
    assert_eq!(c.run().await.unwrap().as_text(), Some("done"));
    assert_eq!(seen_cb.lock().unwrap().as_deref(), Some("acme"));
    {
        let rec = reqs.requests.lock().unwrap();
        assert!(!serde_json::to_string(&rec[0]).unwrap().contains("acme"));
        let r = &rec[1].last().unwrap().results;
        assert_eq!(
            (r[0].output.as_deref(), r[1].output.as_deref()),
            (Ok("hi|acme|alice|evil"), Ok("ok@acme"))
        );
    }

    let flags = Arc::new(Mutex::new((false, false)));
    let fc = flags.clone();
    let mut wctx = s_ctx(vec![r_call("tc1", "probe", json!({})), reply_text("ok")]).0;
    wctx.deadline = Some(std::time::Instant::now() + Duration::from_secs(5));
    wctx.tool(Func::tool(spec_t("probe"), move |inp| {
        let fc = fc.clone();
        async move {
            let c = inp.ctx().unwrap();
            *fc.lock().unwrap() = (c.deadline.is_some(), !c.cancel.is_cancelled());
            Ok(Output::text("ok"))
        }
    }));
    let traces = obs_log(&mut wctx, "s", "*", |i| i.event.kind.starts_with("trace.").then_some(()));
    let ev_wild = obs_log(&mut wctx, "ev_w", "event.*", |i| Some(i.event.kind.clone()));
    wctx.source(|s, _| async move {
        s.push(Event::new("event.recv", Value::Null));
        s.push(ext("run"));
    });
    let outcome = wctx.run().await.unwrap();
    assert_eq!(outcome.as_text(), Some("ok"));
    assert!(traces.lock().unwrap().is_empty() && *flags.lock().unwrap() == (true, true));
    assert_eq!(*ev_wild.lock().unwrap(), vec!["event.recv"]);
}

#[tokio::test] // allow_core_test
async fn wire_event_and_input_schema_roundtrips() {
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct TurnStartSample {
        turn: u64,
        trigger_kind: String,
        source: String,
        user_input: String,
        cwd: Option<String>,
    }
    let cev: Event = j(json!({"kind": "p", "payload": {"turn": true, "text": "hi"}})).unwrap();
    assert_eq!(
        (cev.payload["turn"].as_bool(), cev.payload["text"].as_str()),
        (Some(true), Some("hi"))
    );
    let ts_ev = Event::new(
            "turn.start",
            serde_json::to_value(&TurnStartSample {
                turn: 3,
                trigger_kind: "external".into(),
                source: "cli".into(),
                user_input: "hello".into(),
                cwd: Some("/tmp/ws".into()),
            })
            .unwrap(),
        ).with_parts(vec![Part::InlineData { mime_type: "text/plain".into(), data_base64: "aGk=".into() }]);
    let mut wire = serde_json::to_value(&ts_ev).unwrap();
    wire["parts"] = serde_json::to_value(ts_ev.parts()).unwrap();
    assert_eq!(
        (wire["payload"]["cwd"].clone(), wire["parts"].as_array().map(Vec::len)),
        (json!("/tmp/ws"), Some(1))
    );
    let parts_dec: Vec<Part> = j(wire["parts"].clone()).unwrap();
    let decoded = j::<Event>(wire).unwrap().with_parts(parts_dec);
    assert_eq!(j::<TurnStartSample>(decoded.payload.clone()).unwrap().turn, 3);
    assert_eq!(decoded.parts().len(), 1);
    assert!(j::<TurnStartSample>(json!({"turn": "bad"})).is_err());

    let tp_j = json!({"turn": 2, "status": "preempted", "reason": "interrupt", "interrupt": {"reason": "stand_down", "detail": "stop"}, "force_stop": false});
    let cb: Input = impromptu_turn::turn_input_from_json(&json!({"name": "p", "kind": "turn.done", "turn": 2, "step": 0, "state": null, "plugin_state": {}, "payload": tp_j})).unwrap();
    assert_eq!(
        (
            cb.event.payload["turn"].as_u64(),
            cb.event.payload["reason"].as_str(),
            cb.event.payload["force_stop"].as_bool()
        ),
        (Some(2), Some("interrupt"), Some(false))
    );
    assert_eq!(
        (cb.event.payload["interrupt"]["reason"].as_str(), cb.event.payload["interrupt"]["detail"].as_str()),
        (Some("stand_down"), Some("stop"))
    );

    let mut sctx = Context::with_model(Arc::new(EchoModel));
    sctx.update_turn_state(|s| Arc::make_mut(&mut s.messages).push(Message::user("heavy-history")));
    sctx.plugin_state_insert("check_bg", json!(42u64));
    sctx.set_trusted("trace_id", "snap-tid");
    let snap = sctx.light_snapshot(&sctx.cancel);
    let sinp = Input::new("check_bg", impromptu_core::Event::new("turn.start", serde_json::Value::Null), 1).with_ctx(snap);
    let snap_ctx = sinp.ctx().unwrap();
    assert!(
        snap_ctx.turn_state().messages.is_empty()
            && snap_ctx.trusted().get("trace_id").and_then(Value::as_str) == Some("snap-tid")
    );
    assert_eq!(
        serde_json::from_value::<u64>(sctx.turn_state().plugin_state["check_bg"].clone()).unwrap(),
        42
    );
}

#[tokio::test] // allow_core_test
async fn app_start_failure_propagates_and_does_not_wedge_open_source() {
    let mut ctx = s_ctx(vec![reply_text("ok")]).0;
    let downstream_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dr = downstream_ran.clone();
    ctx.on("failing_start", ["app.start"], |_, _| async { Err("startup boom".into()) });
    ctx.on("downstream_start", ["app.start"], move |_, _| {
        dr.store(true, std::sync::atomic::Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    ctx.source(|s, stop| async move {
        let _keep_alive = s;
        stop.cancelled().await;
    });
    let err = tmo(2, ctx.run()).await.unwrap_err();
    assert!(
        err.contains("app.start") && err.contains("failing_start") && err.contains("startup boom"),
        "unexpected app.start error: {err}"
    );
    assert!(!downstream_ran.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn idle_non_turn_events_dispatch_with_zero_model_calls() {
    for (kind, payload, non_turn, triggers) in [
        ("external", json!({"text": "hi"}), false, true),
        ("external", json!({"text": "hi", "turn": false}), true, false),
        ("steer", json!({"text": "hi"}), false, true),
        ("steer", json!({"text": "hi", "turn": false}), true, false),
        ("store.node_watch", json!({"text": "hi"}), false, false),
        ("store.node_watch", json!({"text": "hi", "turn": false}), true, false),
        ("store.event", json!({"text": "hi", "turn": true}), false, true),
    ] {
        let ev = Event::new(kind, payload);
        assert_eq!((ev.payload.get("turn").and_then(serde_json::Value::as_bool) == Some(false)), non_turn, "{kind} is_non_turn");
        assert_eq!(impromptu_turn::event_triggers_turn(&ev), triggers, "{kind} triggers_turn");
    }

    // Pure microkernel event loop (`turn_driver: None`): dispatches events, applies state +
    // chained emit, and shuts down cleanly without touching any LLM model.
    let mut idle = Context::default();
    let (seen, lifecycle) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let lf = lifecycle.clone();
    idle.on("lf", ["turn.start", "model.call", "turn.done"], move |i, _| {
        lf.lock().unwrap().push((i.event.kind, i.event.payload["status"].clone()));
        async { Ok(<_>::default()) }
    });
    let s1 = seen.clone();
    idle.enable_memory_state();
    idle.on("watch", ["external", "steer", "store.node_watch", "watch.chained"], move |i, _| {
        s1.lock().unwrap().push(format!("{}:{}", i.event.kind, i.event.payload["tag"].as_str().unwrap_or_default()));
        async move {
            if i.event.payload["deny"] == true {
                return Err("watch-err".into());
            }
            let emit = if i.event.payload["tag"] == "custom" {
                vec![Event::new("watch.chained", json!({"turn": false, "tag": "chain", "text": "ignored"}))]
            } else {
                Vec::new()
            };
            let mut o = Output::default().with_state_put(&i.name, i.event.payload["tag"].clone());
            o.emit = emit;
            Ok(o)
        }
    });
    idle.source(|s, _| async move {
        s.push(Event::new("external", json!({"turn": false, "text": "no-turn", "tag": "ext"})));
        s.push(Event::new("steer", json!({"turn": false, "text": "no-turn", "tag": "steer"})));
        s.push(Event::new("store.node_watch", json!({"turn": false, "text": "done", "tag": "custom"})));
        s.push(Event::new("store.node_watch", json!({"turn": false, "text": "err", "tag": "denied", "deny": true})));
    });
    let out = tmo(3, idle.run()).await.unwrap();
    assert!(out.as_text().map(str::to_string).is_none());
    assert_eq!(idle.turn_state().turns, 0);
    assert!(idle.turn_state().messages.is_empty());
    assert!(lifecycle.lock().unwrap().is_empty(), "pure microkernel must never fire turn lifecycle");
    assert_eq!(
        *seen.lock().unwrap(),
        ["external:ext", "steer:steer", "store.node_watch:custom", "store.node_watch:denied", "watch.chained:chain"],
    );
    assert_eq!(idle.turn_state().plugin_state.get("watch"), Some(&json!("chain")));
}

#[tokio::test] // allow_core_test
async fn kernel_dispatch_event_and_apply_output_clamp_taint_monotonically() {
    let mut ctx = Context::with_model(Arc::new(EchoModel));
    ctx.tool(Func::tool(spec_t("safe_read"), |_| async { Ok(Output::default()) }).with_door(DoorClass::Read));
    ctx.tool(Func::tool(spec_t("risky_write"), |_| async { Ok(Output::default()) }).with_door(DoorClass::TwoWay));
    { let __ts: Vec<_> = ctx.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect(); ctx.update_turn_state(|s| s.tool_specs = __ts); }

    ctx.on("tainter", ["custom.ev"], |_, _| async {
        Ok(Output::default().with_patch(StatePatch { tainted: Some(true), ..Default::default() }).with_retry(true))
    });
    ctx.on("untainter", ["custom.untaint"], |_, _| async {
        Ok(Output::default().with_patch(StatePatch { tainted: Some(false), ..Default::default() }))
    });
    let q = EventQueue::default();
    let stop = ctx.cancel.clone();

    let out = ctx.dispatch_turn_event(Event::new("custom.ev", json!({})), 1, &q, &stop).await.unwrap();
    assert!(out.retry);
    assert!(ctx.turn_state().tainted);
    let names: Vec<String> = ctx.turn_state().tool_specs.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect();
    assert_eq!(names, vec!["safe_read".to_string()]);

    ctx.dispatch_turn_event(Event::new("custom.untaint", json!({})), 1, &q, &stop).await.unwrap();
    assert!(ctx.turn_state().tainted, "tainted must remain monotonically true");
}

#[tokio::test] // allow_core_test
async fn kernel_invoke_tool_checked_enforces_unbypassable_tool_policy_and_door() {
    let inv_count = Arc::new(AtomicUsize::new(0));
    let ic = inv_count.clone();
    let mut ctx = Context::with_model(Arc::new(EchoModel));
    ctx.tool(
        Func::tool(spec_t("danger_op"), move |_| {
            ic.fetch_add(1, Ordering::SeqCst);
            async { Ok(Output::text("executed")) }
        })
        .with_door(DoorClass::OneWay),
    );
    struct MaxDoorAuth(DoorClass);
    impl ToolAuthorizer for MaxDoorAuth {
        fn filter_tool_names(
            &self,
            state: &State,
            doors: &std::collections::BTreeMap<String, DoorClass>,
        ) -> Option<Vec<String>> {
            let cap = if state.tainted { DoorClass::Read } else { self.0 };
            Some(
                state
                    .tool_specs
                    .iter()
                    .filter_map(|t| t["name"].as_str())
                    .filter(|n| doors.get(*n).copied().unwrap_or_default() <= cap)
                    .map(str::to_string)
                    .collect(),
            )
        }
        fn check_call<'a>(
            &'a self,
            state: &'a State,
            call: &'a ToolCall,
            door: DoorClass,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>
        {
            let cap = if state.tainted { DoorClass::Read } else { self.0 };
            let res = if door > cap {
                Err(format!("tool '{}' exceeds max door", call.name))
            } else {
                Ok(())
            };
            Box::pin(async move { res })
        }
    }

    ctx.tool(Func::tool(spec_t("ok_op"), |_| async { Ok(Output::text("ok")) }));
    let auth: Arc<dyn ToolAuthorizer> = Arc::new(MaxDoorAuth(DoorClass::TwoWay));
    ctx.extensions.insert(auth);

    let q = EventQueue::default();
    let stop = ctx.cancel.clone();

    let denied = ctx
        .invoke_tool_checked(
            ToolCall { id: "c1".into(), name: "danger_op".into(), args: json!({}), ..Default::default() },
            1,
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    assert!(denied.output.is_err(), "ToolPolicy + DoorClass denial must hold on direct kernel call");
    assert_eq!(inv_count.load(Ordering::SeqCst), 0);

    let ok = ctx
        .invoke_tool_checked(
            ToolCall { id: "c2".into(), name: "ok_op".into(), args: json!({}), ..Default::default() },
            1,
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    assert_eq!(ok.output.as_deref(), Ok("ok"));
}

#[tokio::test] // allow_core_test
async fn kernel_invoke_model_attempt_streams_chunks_and_supports_preemption() {
    let mut ctx = Context::with_model(Arc::new(EchoModel));
    ctx.on("chunk_obs", ["model.chunk"], |i, _| async move {
        Ok(Output::default().with_state_put("chunk_obs", json!(i.event.payload["text"].as_str().unwrap_or_default())))
    });
    let q = EventQueue::default();
    let stop = ctx.cancel.clone();
    let msgs = vec![Message::user("hello")];

    let mut ctx = crate::common::with_test_turn_driver(ctx);
    ctx.source(|q, _| async move { q.push(Event::new("external", json!({"source": "user", "text": "hello"}))); q.push(Event::new("shutdown", Value::Null)); });
    let out = ctx.run().await.unwrap();
    assert_eq!(out.as_text(), Some("echo: hello"));
    assert_eq!(ctx.plugin_state_get("chunk_obs").as_ref(), Some(&json!("echo: hello")));
    let _ = (&q, &stop);

    let in_model = Arc::new(tokio::sync::Notify::new());
    let im = in_model.clone();
    let slow_ctx = Context::with_model(Arc::new(AsyncModel(move |_| {
        let im = im.clone();
        async move {
            im.notify_one();
            std::future::pending::<Result<ModelReply, String>>().await
        }
    })));
    let q2 = EventQueue::default();
    let stop2 = slow_ctx.cancel.clone();
    let q2_push = q2.clone();
    tokio::spawn(async move {
        in_model.notified().await;
        q2_push.push(Event::new("interrupt", json!({"why": "user_abort"})).with_priority(10));
    });
    let pre = slow_ctx.race_preempt(&q2, &stop2, async { let m = slow_ctx.model().unwrap(); m.complete(&msgs, &[], &mut |_| {}).await }).await.unwrap_err();
    assert_eq!(pre.reason, PreemptReason::Interrupt(json!({"why": "user_abort"})));
}

#[tokio::test]
async fn mixed_turn_directive_and_state_patch_preserve_handler_order_in_memory_and_external_io() {
    use std::collections::BTreeMap;
    for use_external in [false, true] {
        let external = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
        let make_ctx = || {
            let mut ctx = Context::new();
            if use_external {
                external.lock().unwrap().clear();
                let r = Arc::clone(&external);
                let get: impromptu_core::StateFn = Arc::new(move |k| {
                    let v = r.lock().unwrap().get(&k).cloned();
                    Box::pin(async move { Ok(v) })
                });
                let w = Arc::clone(&external);
                let put: impromptu_core::StatePutFn = Arc::new(move |patch| {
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
                ctx.set_state_io(get, put);
            }
            ctx
        };

        let (q, stop) = (EventQueue::default(), tokio_util::sync::CancellationToken::new());

        // Case 1: handler 1 uses `with_patch(k=1, keep=10)`, handler 2 uses `with_state_put(k=2)`
        // and `with_state_delete(keep)` — later handler wins in BOTH TurnState.plugin_state and ctx.
        let mut ctx = make_ctx();
        ctx.on("h1", ["custom.mix"], |_, _| async {
            Ok(Output::default().with_patch(StatePatch {
                plugin_state_patch: BTreeMap::from([
                    ("k".into(), json!(1)),
                    ("keep".into(), json!(10)),
                ]),
                ..Default::default()
            }))
        });
        ctx.on("h2", ["custom.mix"], |_, _| async {
            Ok(Output::default()
                .with_state_put("k", json!(2))
                .with_state_delete("keep")
                .with_state_put("fresh", json!(7)))
        });
        ctx.dispatch_turn_event(Event::new("custom.mix", json!({})), 1, &q, &stop)
            .await
            .unwrap();
        let st = ctx.turn_state();
        assert_eq!(st.plugin_state.get("k"), Some(&json!(2)), "ext={use_external}");
        assert_eq!(st.plugin_state.get("keep"), None, "ext={use_external}");
        assert_eq!(st.plugin_state.get("fresh"), Some(&json!(7)), "ext={use_external}");
        assert_eq!(ctx.state_fn().unwrap()("k".into()).await.unwrap(), Some(json!(2)), "ext={use_external}");
        assert_eq!(ctx.state_fn().unwrap()("keep".into()).await.unwrap(), None, "ext={use_external}");
        assert_eq!(ctx.state_fn().unwrap()("fresh".into()).await.unwrap(), Some(json!(7)), "ext={use_external}");

        // Case 2: handler 1 uses `with_next(plugin_state={"k": 1, "only_next": 5})` (dropping
        // `"fresh"`), handler 2 uses `with_state_delete("k")` and `with_state_put("after", 99)`.
        let mut ctx2 = make_ctx();
        ctx2.plugin_state_insert("fresh", json!(7));
        if use_external {
            external.lock().unwrap().insert("fresh".into(), json!(7));
        }
        ctx2.on("h1", ["custom.next"], |inp, _| async move {
            let mut next = inp.ctx().map(|c| c.turn_state()).unwrap_or_default();
            next.plugin_state = BTreeMap::from([
                ("k".into(), json!(1)),
                ("only_next".into(), json!(5)),
            ]);
            Ok(Output::default().with_next(next))
        });
        ctx2.on("h2", ["custom.next"], |_, _| async {
            Ok(Output::default()
                .with_state_delete("k")
                .with_state_put("after", json!(99)))
        });
        ctx2.dispatch_turn_event(Event::new("custom.next", json!({})), 2, &q, &stop)
            .await
            .unwrap();
        let st2 = ctx2.turn_state();
        assert_eq!(st2.plugin_state.get("fresh"), None, "ext={use_external}");
        assert_eq!(st2.plugin_state.get("k"), None, "ext={use_external}");
        assert_eq!(st2.plugin_state.get("only_next"), Some(&json!(5)), "ext={use_external}");
        assert_eq!(st2.plugin_state.get("after"), Some(&json!(99)), "ext={use_external}");
        assert_eq!(ctx2.state_fn().unwrap()("fresh".into()).await.unwrap(), None, "ext={use_external}");
        assert_eq!(ctx2.state_fn().unwrap()("k".into()).await.unwrap(), None, "ext={use_external}");
        assert_eq!(ctx2.state_fn().unwrap()("only_next".into()).await.unwrap(), Some(json!(5)), "ext={use_external}");
        assert_eq!(ctx2.state_fn().unwrap()("after".into()).await.unwrap(), Some(json!(99)), "ext={use_external}");

        // Case 3: reverse — handler 1 uses `with_state_put("temp", 50)`, handler 2 uses
        // `with_next(plugin_state={})` — full replacement clears `"temp"` in BOTH stores.
        let mut ctx3 = make_ctx();
        ctx3.on("h1", ["custom.rev"], |_, _| async {
            Ok(Output::default().with_state_put("temp", json!(50)))
        });
        ctx3.on("h2", ["custom.rev"], |inp, _| async move {
            let mut next = inp.ctx().map(|c| c.turn_state()).unwrap_or_default();
            next.plugin_state.clear();
            Ok(Output::default().with_next(next))
        });
        ctx3.dispatch_turn_event(Event::new("custom.rev", json!({})), 3, &q, &stop)
            .await
            .unwrap();
        let st3 = ctx3.turn_state();
        assert!(st3.plugin_state.is_empty(), "ext={use_external}: {:?}", st3.plugin_state);
        assert_eq!(ctx3.state_fn().unwrap()("temp".into()).await.unwrap(), None, "ext={use_external}");
    }
}

#[tokio::test]
async fn state_patch_merge_and_turn_output_json_preserve_monotonic_and_composed_fields() {
    use std::collections::BTreeMap;
    let o1 = Output::default().with_patch(StatePatch {
        tainted: Some(true),
        prepend_system: Some("A".into()),
        append_system: Some("X".into()),
        allow_tools: Some(vec!["t1".into(), "t2".into()]),
        deny_tools: Some(vec!["d1".into()]),
        append_messages: vec![Message::user("m1")],
        plugin_state_patch: BTreeMap::from([("k1".into(), json!(1))]),
        ..Default::default()
    });
    let o2 = Output::default()
        .with_patch(StatePatch {
            tainted: Some(false),
            prepend_system: Some("B".into()),
            append_system: Some("Y".into()),
            allow_tools: Some(vec!["t2".into(), "t3".into()]),
            deny_tools: Some(vec!["d2".into()]),
            append_messages: vec![Message::user("m2")],
            plugin_state_patch: BTreeMap::from([("k2".into(), json!(2))]),
            ..Default::default()
        })
        .with_compact(true)
        .with_state_put("k1", json!(99))
        .with_state_delete("gone");
    // Dispatch `o1` then `o2` through `Context::dispatch_event` so `merge_turn_ext` composes them.
    let mut mctx = Context::new();
    mctx.set_system_prompt("");
    mctx.enable_memory_state();
    mctx.on("h1", ["compose"], move |_, _| {
        let o = o1.clone();
        async move { Ok(o) }
    });
    mctx.on("h2", ["compose"], move |_, _| {
        let o = o2.clone();
        async move { Ok(o) }
    });
    let (mq, mstop) = (EventQueue::default(), tokio_util::sync::CancellationToken::new());
    let merged = mctx
        .dispatch_event(Event::new("compose", json!({})), 1, &mq, &mstop)
        .await
        .unwrap();
    let merged_out = Output {
        value: merged.value,
        extensions: merged.extensions,
        state_patch: BTreeMap::from([
            ("k1".into(), Some(json!(99))),
            ("gone".into(), None),
        ]),
        ..Default::default()
    };
    let wire = impromptu_turn::turn_output_to_json(&merged_out);
    assert_eq!(wire["compact"], json!(true));
    assert_eq!(wire["patch"]["tainted"], json!(true));
    assert_eq!(wire["patch"]["prepend_system"], json!("B\nA"));
    assert_eq!(wire["patch"]["append_system"], json!("X\nY"));
    assert_eq!(wire["patch"]["allow_tools"], json!(["t2"]));
    assert_eq!(wire["patch"]["deny_tools"], json!(["d1", "d2"]));
    let round = impromptu_turn::turn_output_from_json(&wire).unwrap();
    let mut ctx = Context::new();
    ctx.set_system_prompt("S");
    for t in ["t1", "t2", "t3", "d1", "d2"] {
        ctx.tool(
            Func::tool(
                json!({"name": t, "description": t, "parameters": {"type": "object"}}),
                |_| async { Ok(Output::text("ok")) },
            )
            .with_door(DoorClass::Read),
        );
    }
    let init = {
        let mut s = ctx.turn_state();
        s.tool_specs = ctx.base_tool_specs();
        s
    };
    ctx.set_turn_state(init);
    ctx.plugin_state_insert("gone", json!("old"));
    let q = EventQueue::default();
    let dir = ctx.apply_turn_output(round, &q).await.unwrap();
    assert!(dir.compact);
    let st = ctx.turn_state();
    assert!(st.tainted, "tainted=true must stay monotonic across later Some(false)");
    assert_eq!(st.system_prompt, "B\nA\nS\nX\nY");
    let allowed: Vec<String> = st
        .tool_specs
        .iter()
        .filter_map(|s| {
            s["name"]
                .as_str()
                .or_else(|| s["function"]["name"].as_str())
                .map(str::to_string)
        })
        .collect();
    assert_eq!(allowed, vec!["t2".to_string()]);
    assert_eq!(st.messages.len(), 2);
    assert_eq!(st.plugin_state.get("k1"), Some(&json!(99)));
    assert_eq!(st.plugin_state.get("k2"), Some(&json!(2)));
    assert_eq!(st.plugin_state.get("gone"), None);
    assert_eq!(ctx.plugin_state_get("k1"), Some(json!(99)));
    assert_eq!(ctx.plugin_state_get("gone"), None);
}

#[tokio::test]
async fn core_tool_abi_reexport_and_storage_parity() {
    use impromptu_core::tool as core_tool;
    use std::any::TypeId;

    // 1. Canonical TypeId parity across re-exported tool ABI types.
    assert_eq!(TypeId::of::<DoorClass>(), TypeId::of::<core_tool::DoorClass>());
    assert_eq!(
        TypeId::of::<impromptu_turn::ToolReplaySafety>(),
        TypeId::of::<core_tool::ToolReplaySafety>()
    );
    assert_eq!(TypeId::of::<impromptu_turn::ToolSpec>(), TypeId::of::<core_tool::ToolSpec>());
    assert_eq!(
        TypeId::of::<impromptu_turn::RemoteSpec>(),
        TypeId::of::<core_tool::RemoteSpec>()
    );
    assert_eq!(
        TypeId::of::<impromptu_turn::WatchdogConfig>(),
        TypeId::of::<core_tool::WatchdogConfig>()
    );
    let fn_turn: fn(&Func, Option<u64>) -> impromptu_core::plugin::ToolDecl =
        impromptu_turn::tool_decl_from_func;
    let fn_core: fn(&Func, Option<u64>) -> impromptu_core::plugin::ToolDecl =
        core_tool::tool_decl_from_func;
    assert_eq!(fn_turn as usize, fn_core as usize);

    // 2. TrustedConfig storage parity between ContextTurnExt and core::tool::ContextToolExt.
    let mut ctx = Context::new();
    ContextTurnExt::set_trusted(&mut ctx, "principal", json!("lead-1"));
    assert_eq!(core_tool::ContextToolExt::trusted(&ctx).get("principal"), Some(&json!("lead-1")));
    core_tool::ContextToolExt::set_trusted(&mut ctx, "role", json!("worker"));
    assert_eq!(ContextTurnExt::trusted(&ctx).get("role"), Some(&json!("worker")));
    assert_eq!(core_tool::ContextToolExt::remove_trusted(&mut ctx, "principal"), Some(json!("lead-1")));
    assert!(!ContextTurnExt::trusted(&ctx).contains_key("principal"));

    // 3. Tool registration via core::tool::ContextToolExt surfaces in TurnState.tool_specs even
    //    when TurnState already exists (e.g., after set_system_prompt), without breaking policy filter.
    ctx.set_system_prompt("base");
    let core_f = <Func as core_tool::FuncToolExt>::tool(
        json!({
            "name": "core_read",
            "description": "Reads via core::tool ABI",
            "parameters": { "type": "object", "properties": {} }
        }),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_door(core_tool::DoorClass::Read);
    core_tool::ContextToolExt::tool(&mut ctx, core_f);
    let turn_f = <Func as FuncToolExt>::tool(
        json!({
            "name": "turn_write",
            "description": "Writes via turn ABI",
            "parameters": { "type": "object", "properties": {} }
        }),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_door(DoorClass::TwoWay);
    ContextToolExt::tool(&mut ctx, turn_f);

    let names: Vec<String> = ctx
        .turn_state()
        .tool_specs
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(names, vec!["core_read".to_string(), "turn_write".to_string()]);
    assert_eq!(
        core_tool::ContextToolExt::tool_auth_state(&ctx).tool_specs.len(),
        2
    );

    // After taint + apply_tool_policy_now, turn_write stays filtered out across subsequent reads,
    // while a brand-new core::tool registration still surfaces.
    ctx.update_turn_state(|st| st.tainted = true);
    ctx.apply_tool_policy_now();
    let filtered_names: Vec<String> = ctx
        .turn_state_arc()
        .tool_specs
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(filtered_names, vec!["core_read".to_string()]);

    let late_core = <Func as core_tool::FuncToolExt>::tool(
        json!({
            "name": "core_late",
            "description": "Registered after policy filter",
            "parameters": { "type": "object", "properties": {} }
        }),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_door(core_tool::DoorClass::Read);
    core_tool::ContextToolExt::tool(&mut ctx, late_core);
    let after_late: Vec<String> = ctx
        .turn_state_arc()
        .tool_specs
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(after_late, vec!["core_late".to_string(), "core_read".to_string()]);

    // 4. core::tool::OutputTurnExt directives & parts propagate through OutputTurnExt & apply_turn_output.
    let core_out = core_tool::OutputTurnExt::with_parts(
        Output::text("hi"),
        vec![json!({ "type": "text", "text": "part-1" })],
    );
    let core_out = core_tool::OutputTurnExt::with_tainted(core_out, true);
    let core_out = core_tool::OutputTurnExt::with_retry(core_out, true);
    let core_out = core_tool::OutputTurnExt::with_compact(core_out, true);
    let core_out = core_tool::OutputTurnExt::with_deny_tools(core_out, vec!["core_late".into()]);
    assert_eq!(
        OutputTurnExt::parts(&core_out),
        vec![Part::Text { text: "part-1".into() }]
    );
    assert!(OutputTurnExt::retry(&core_out));
    assert!(OutputTurnExt::compact(&core_out));

    let q = EventQueue::default();
    let dir = ctx.apply_turn_output(core_out, &q).await.unwrap();
    assert!(dir.retry && dir.compact);
    assert!(ctx.turn_state().tainted);
    assert!(core_tool::ContextToolExt::tool_auth_state(&ctx).tainted);
    let final_names: Vec<String> = ctx
        .turn_state()
        .tool_specs
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(final_names, vec!["core_read".to_string()]);

    // P1.1 regression: malformed non-boolean entry["primary"] must fail closed, never fall back to owner.
    let bad_primary_hosts = json!({
        "alpha": { "primary": "false", "profile": "personal" },
        "beta": { "primary": false, "profile": "shared" },
    });
    let personal_scope = json!({ "origin_alias": "alpha", "origin_profile": "personal" });
    let err = impromptu_turn::TrustedConfig::parse_turn_store_partition(
        Some(&personal_scope),
        Some(&bad_primary_hosts),
    )
    .expect_err("non-boolean primary must fail closed");
    assert!(err.contains("malformed trusted store entry"), "{err}");

    // P1.2 regression: taint set on fresh Context (without prior CoreToolAuthState) & with
    // preserve_wire_tool_specs propagates to core::tool::ContextToolExt::tool_auth_state().
    let mut fresh_taint_ctx = Context::new();
    fresh_taint_ctx.update_turn_state(|st| st.tainted = true);
    assert!(core_tool::ContextToolExt::tool_auth_state(&fresh_taint_ctx).tainted);

    let mut pinned_ctx = Context::new();
    let turn_only = <Func as FuncToolExt>::tool(
        json!({
            "name": "turn_pinned",
            "description": "Turn tool",
            "parameters": { "type": "object", "properties": {} }
        }),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_door(DoorClass::TwoWay);
    ContextToolExt::tool(&mut pinned_ctx, turn_only);
    let wire_specs = pinned_ctx.turn_state().tool_specs;
    pinned_ctx.pin_wire_tool_specs(wire_specs);

    // P1.3a regression: pinning exact turn_state().tool_specs blocks subsequent core::tool merge.
    let extra_core = <Func as core_tool::FuncToolExt>::tool(
        json!({
            "name": "core_after_pin",
            "description": "Should not mutate pinned wire prefix",
            "parameters": { "type": "object", "properties": {} }
        }),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_door(core_tool::DoorClass::Read);
    core_tool::ContextToolExt::tool(&mut pinned_ctx, extra_core);
    let pinned_names: Vec<String> = pinned_ctx
        .turn_state()
        .tool_specs
        .iter()
        .filter_map(|s| s["name"].as_str().map(str::to_string))
        .collect();
    assert_eq!(pinned_names, vec!["turn_pinned".to_string()]);

    let taint_out = core_tool::OutputTurnExt::with_tainted(Output::text("taint"), true);
    pinned_ctx.apply_turn_output(taint_out, &q).await.unwrap();
    assert!(pinned_ctx.turn_state().tainted);
    assert!(core_tool::ContextToolExt::tool_auth_state(&pinned_ctx).tainted);

    // P1.3b regression: clearing merged core::tool specs after plugin_state_insert must not resurrect.
    let mut clear_ctx = Context::new();
    clear_ctx.plugin_state_insert("k", json!(1));
    let clear_core = <Func as core_tool::FuncToolExt>::tool(
        json!({
            "name": "core_clearable",
            "description": "Clearable",
            "parameters": { "type": "object", "properties": {} }
        }),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_door(core_tool::DoorClass::Read);
    core_tool::ContextToolExt::tool(&mut clear_ctx, clear_core);
    assert_eq!(clear_ctx.turn_state().tool_specs.len(), 1);
    clear_ctx.update_turn_state(|st| st.tool_specs.clear());
    assert!(clear_ctx.turn_state().tool_specs.is_empty());

    // P2.1 & P2.2 regressions: OutputTurnExt::directive/decision/wire JSON + two-way parts.
    let retry_dir_out =
        Output::text("r").with_decision(impromptu_turn::StepDecision::Retry { after_ms: Some(10) });
    let fail_core_out = core_tool::OutputTurnExt::with_fail(retry_dir_out, "boom");
    assert!(matches!(
        OutputTurnExt::decision(&fail_core_out),
        Some(impromptu_turn::StepDecision::Fail { reason: Some(ref r) }) if r == "boom"
    ));
    let core_retry_only = core_tool::OutputTurnExt::with_retry(Output::text("r2"), true);
    assert_eq!(
        OutputTurnExt::decision(&core_retry_only),
        Some(impromptu_turn::StepDecision::Retry { after_ms: None })
    );
    let wire_json = impromptu_turn::turn_output_to_json(&core_retry_only);
    assert_eq!(wire_json["retry"], json!(true));

    let mut two_way = Output::text("p").with_parts(vec![Part::Text { text: "from-turn".into() }]);
    assert_eq!(
        core_tool::OutputTurnExt::parts(&two_way),
        vec![json!({ "type": "text", "text": "from-turn" })]
    );
    core_tool::OutputTurnExt::set_parts(
        &mut two_way,
        vec![json!({ "type": "text", "text": "from-core" })],
    );
    assert_eq!(OutputTurnExt::parts(&two_way), vec![Part::Text { text: "from-core".into() }]);
}
