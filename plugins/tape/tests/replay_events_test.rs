use impromptu_turn::{ContextToolExt, ContextTurnExt, InputTurnExt, OutputTurnExt};
use crate::common::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test] // allow_core_test
async fn observer_isolation_and_replace_messages_replay() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let lc = log.clone();
    let (mut ctx, reqs) = ctx_m(vec![ok_text("t1"), ok_text("t2")]);
    ctx.set_system_prompt("sys");
    ctx.on("ctx-reset", ["turn.start"], |inp, _st| async move {
        let n = inp.turn_state()
            .plugin_state
            .get(&inp.name)
            .and_then(|v| serde_json::from_value::<u64>(v.clone()).ok())
            .unwrap_or(0)
            + 1;
        let out = if n >= 2 && !inp.turn_state().messages.is_empty() {
            let mut s = inp.turn_state();
            Arc::make_mut(&mut s.messages).clear();
            Output::default().with_next(s)
        } else {
            Output::default()
        };
        Ok(out.with_plugin_state(&inp.name, &n))
    });
    ctx.on("startup_note", ["app.start"], |inp, _st| async move {
        let mut s = inp.turn_state();
        if !s.system_prompt.is_empty() {
            s.system_prompt.push('\n');
        }
        s.system_prompt.push_str("[startup:u]");
        Ok(Output::default().with_next(s))
    });
    ctx.on("unified_obs", ["app.start", "model.*", "turn.done"], move |inp, _| {
        let lc = lc.clone();
        async move {
            lc.lock().unwrap().push(inp.event.kind.clone());
            let mut out = Output::default();
            if inp.event.kind == "app.start" {
                out.emit = vec![Event::new("external", json!({"source": "a", "text": "b"}))];
            }
            Ok(out)
        }
    });
    let (_tmp, tape, ctx) = rec_texts(ctx, "multi-replace", &["first"]).await;
    let r = reqs.reqs();
    assert!(log.lock().unwrap().contains(&"app.start".into()) && ctx.turn_state().turns == 2);
    assert!(r.len() == 2 && r[0][0].content.contains("[startup:u]") && r[1].len() == 2);
    let subs = &read_tape_log(&tape).unwrap().header.subscriptions;
    assert!(subs.iter().any(|s| s.name == "unified_obs"));
    let mut rctx = Context::default();
    let r_seen = push_on(&mut rctx, false, "unified_obs", &["*"], |inp| inp.event.kind);
    check_replay(&mut rctx, &tape, None).await;
    assert!(r_seen.lock().unwrap().is_empty());
}

#[tokio::test] // allow_core_test
async fn priority_steer_buffers_across_tool_calls_with_replay() {
    let tmp = td();
    let (c0, reqs) =
        ctx_m(vec![tok_r("", vec![tc("t1", "slow", json!({}))], 0, 0), ok_text("pivoted")]);
    let slow = simple_tool("slow", json!({}), |_| async {
        tokio::time::sleep(Duration::from_millis(80)).await;
        Ok(Output::text("slow_done"))
    });
    let mut ctx = c0;
    ctx.tool(slow);
    ctx.on("steer_tracker", ["steer"], |inp, _st| async move {
        let val = json!({"last_steer": inp.event.payload["text"].as_str().unwrap_or("").trim()});
        let mut s = inp.turn_state();
        Arc::make_mut(&mut s.messages).push(Message::user("[steer-ack]"));
        Ok(Output::default().with_next(s).with_plugin_state(&inp.name, &val))
    });
    ctx.source(move |sink, _| async move {
        sink.push(Event::new("external", json!({"source": "u", "text": "go"})));
        tokio::time::sleep(Duration::from_millis(25)).await;
        sink.push(Event::new("steer", json!({"text": "pivot to B"})).with_priority(1));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let tape = Tape::session(tmp.path(), "steer-mid").run(&mut ctx).await.unwrap();
    assert!(reqs.reqs()[1]
        .iter()
        .any(|m| m.content == "[steer-ack]" || m.content.starts_with("[steer-ack]\nnow: ")));
    assert_eq!(ctx.plugin_state_get("steer_tracker").unwrap(), json!({"last_steer": "pivot to B"}));
    assert_eq!(replay_ok(&tape).await.turn_state().messages, ctx.turn_state().messages);
}

#[tokio::test] // allow_core_test
async fn rerun_plugin_receives_recorded_callback_input_across_directories_and_compat_is_scoped() {
    struct Cwd(PathBuf);
    impl Drop for Cwd {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }
    let _restore = Cwd(std::env::current_dir().unwrap());
    let (dir_a, dir_b) = (td(), td());
    let canon_a = std::fs::canonicalize(dir_a.path()).unwrap();
    let reg = |mut c: Context| -> Context {
        for (n, k) in [("cwd_echo", "seen_cwd"), ("cwd_mirror", "mirror_cwd")] {
            c.on(n, ["turn.start"], move |inp, _| async move {
                let s = json!({k: inp.event.payload["cwd"].as_str()});
                Ok(Output::default().with_plugin_state(&inp.name, &s))
            });
        }
        c
    };
    std::env::set_current_dir(&canon_a).unwrap();
    let mut ctx_live = send_exts(reg(ctx_m(vec![ok_text("ok")]).0), &["hello"], true);
    let tape = Tape::session(dir_a.path(), "cwd-rerun").run(&mut ctx_live).await.unwrap();
    std::env::set_current_dir(dir_b.path()).unwrap();
    let rep = check_replay(&mut reg(Context::default()), &tape, Some("cwd_echo")).await;
    drop(_restore);
    assert_eq!(
        rep.reruns[0].fresh.as_ref().unwrap().state_patch.values().next().and_then(Clone::clone),
        Some(json!({"seen_cwd": canon_a.to_string_lossy()}))
    );

    let raw = std::fs::read_to_string(&tape).unwrap();
    for (file, tamper, ok) in [("legacy.jsonl", false, true), ("tampered.jsonl", true, false)] {
        let (mut seen, mut out) = (0usize, String::new());
        for l in raw.lines() {
            let mut v: Value = serde_json::from_str(l).unwrap();
            if v["kind"] == "callback" && v["input"]["kind"] == "turn.start" {
                seen += 1;
                if !tamper {
                    let inp = v["input"].as_object_mut().unwrap();
                    inp.insert("step".into(), json!(0));
                    inp.insert("plugin_state".into(), json!({"legacy": true}));
                    inp.insert("trace_id".into(), json!("legacy-trace"));
                }
                let p = v["input"]["payload"].as_object_mut().unwrap();
                if !tamper {
                    p.remove("cwd");
                } else if seen == 2 {
                    p.insert("cwd".into(), json!("/x"));
                }
            }
            out.push_str(&format!("{v}\n"));
        }
        let path = dir_b.path().join(file);
        std::fs::write(&path, out).unwrap();
        let mut rctx = Context::default();
        impromptu_turn::Turn::default().register(&mut rctx);
        let rep = replay(&mut rctx, &path, None).await.unwrap();
        assert_eq!(rep.mismatches.is_empty(), ok);
        assert!(ok || rep.mismatches.iter().any(|m| m.contains("input mismatch")));
    }
}

#[tokio::test] // allow_core_test
async fn multi_step_turn_exceeding_24_steps_forwards_uncompacted_outputs() {
    let s: Vec<_> = (1..=25)
        .map(|i| tok_r("", vec![tc(&format!("s{i}"), "step", json!({"s": i}))], 500, 0))
        .chain(std::iter::once(tok_r("done after 25", vec![], 6_000, 0)))
        .collect();
    let (calls, big) = (Arc::new(AtomicUsize::new(0)), "X".repeat(20_000));
    let mk_tool = || {
        let (c, big) = (calls.clone(), big.clone());
        simple_tool("step", json!({"s": {"type": "INTEGER"}}), move |inp| {
            let n = c.fetch_add(1, Ordering::SeqCst);
            let res = if n == 24 { big.clone() } else { format!("ok:{}", inp.event.payload["s"]) };
            async move { Ok(Output::text(res)) }
        })
    };
    let (c0, reqs) = ctx_m(s);
    let mut c0 = c0;
    c0.set_system_prompt("sys");
    c0.tool(mk_tool());
    let (_tmp, tape, ctx) = rec_texts(c0, "25", &["run"]).await;
    let r = reqs.reqs();
    assert_eq!((calls.load(Ordering::SeqCst), ctx.turn_state().turns, r.len()), (25, 1, 26));
    let last_idx = r[25].len() - 1;
    assert_eq!(r[25][..last_idx], ctx.turn_state().messages[..last_idx]);
    let prev_content = &r[24][r[24].len() - 1].content;
    assert!(
        prev_content.starts_with("now: ") && prev_content.ends_with(" (UTC)"),
        "expected bare trailing now: stamp before 25-step drift interval, got {prev_content:?}",
    );
    let mut last_req = r[25][last_idx].clone();
    let (now_line, budget_line) = last_req
        .content
        .split_once('\n')
        .unwrap_or_else(|| panic!("expected now: + step-budget lines at step 26, got {:?}", last_req.content));
    assert!(
        now_line.starts_with("now: ") && now_line.ends_with(" (UTC)"),
        "expected leading now: stamp on outgoing tool-result envelope, got {:?}",
        last_req.content
    );
    assert!(
        budget_line.starts_with("[turn step budget: step 26/200 (174 remaining; 25 steps without write progress)")
            && budget_line.ends_with(']')
            && !budget_line.contains('\n'),
        "expected single trailing ephemeral step-budget line at step 26, got {:?}",
        last_req.content
    );
    last_req.content.clear();
    assert_eq!(last_req, ctx.turn_state().messages[last_idx]);
    assert!(r[25].iter().flat_map(|m| &m.results).any(|x| x.output.as_ref() == Ok(&big)));
    let ns = nodes(&tape);
    let td = &ns.iter().rfind(|n| n.record.kind == "turn.done").unwrap().record;
    let got = (&td.input["steps"], &td.input["status"], &td.output["reply"]);
    assert_eq!(got, (&json!(26), &json!("completed"), &json!("done after 25")));
    let mut rctx = Context::default();
    rctx.set_system_prompt("sys");
    rctx.tool(mk_tool());
    check_replay(&mut rctx, &tape, None).await;
    assert_eq!(recon(&tape, None).state.messages, ctx.turn_state().messages);
}

#[tokio::test] // allow_core_test
async fn callback_emit_priority_before_app_shutdown_replays_in_order() {
    let tmp = td();
    let mut ctx = send_exts(ctx_m(vec![ok_text("done")]).0, &["ping"], true);
    ctx.on("handoff", ["turn.done"], |_, _| async {
        Ok(Output { emit: vec![Event::new("peer.send", json!({"to": "w2"})).with_priority(10)], ..Default::default() })
    });
    ctx.on("peer.route", ["peer.send"], |inp, _| async move {
        Ok(Output::default().with_plugin_state(&inp.name, &json!({"routed": inp.event.payload["to"]})))
    });
    ctx.on("telemetry", ["turn.done", "app.shutdown"], |inp, _| async move {
        Ok(Output::default().with_plugin_state(&inp.name, &json!({"last": inp.event.kind})))
    });
    ctx.on("guard", ["turn.done", "app.shutdown"], |inp, _| async move {
        Ok(Output::default().with_plugin_state(&inp.name, &json!({"guard_last": inp.event.kind})))
    });
    let tape = Tape::session(tmp.path(), "emit-shutdown").run(&mut ctx).await.unwrap();
    let kinds: Vec<_> = nodes(&tape)
        .into_iter()
        .map(|n| (n.record.kind, n.record.input["kind"].as_str().map(str::to_string)))
        .collect();
    let route_i = kinds
        .iter()
        .position(|(k, e)| k == "callback" && e.as_deref() == Some("peer.send"))
        .unwrap();
    let sd_i = kinds
        .iter()
        .position(|(k, e)| k == "callback" && e.as_deref() == Some("app.shutdown"))
        .unwrap();
    assert!(route_i < sd_i);
    let mut rctx = Context::default();
    check_replay(&mut rctx, &tape, None).await;
    assert_eq!(rctx.turn_state().messages, ctx.turn_state().messages);
    assert_eq!(rctx.turn_state().plugin_state, ctx.turn_state().plugin_state);
}

#[tokio::test] // allow_core_test
async fn mid_turn_force_shutdown_and_interrupt_preempt_replay_in_order() {
    let reg = |mut c: Context| -> Context {
        c.on("ctx-track", ["turn.start", "turn.done"], |inp, _| async move {
            Ok(Output::default().with_plugin_state(&inp.name, &json!({"last": inp.event.kind})))
        });
        c.on("telemetry", ["step.done", "turn.done", "app.shutdown"], |inp, _| async move {
            Ok(Output::default().with_plugin_state(&inp.name, &json!({"last": inp.event.kind})))
        });
        c.on("guard", ["turn.done", "app.shutdown"], |inp, _| async move {
            Ok(Output::default().with_plugin_state(&inp.name, &json!({"last": inp.event.kind})))
        });
        c
    };

    // Case A: force=true shutdown arrives during model.complete after tool.done.
    let tmp_a = td();
    let model_entered = Arc::new(tokio::sync::Notify::new());
    let me_m = model_entered.clone();
    let s1 = MockStep {
        result: Some(tok_r("", vec![tc("c1", "ping", json!({"msg": "hi"}))], 5, 2)),
        ..Default::default()
    };
    let s2 = MockStep {
        chunks: vec![(StreamChunk::Thought("thinking".into()), Duration::from_secs(5))],
        result: Some(ok_text("unreachable")),
        ..Default::default()
    };
    let mut ctx_a = reg(Context::with_model(Arc::new(MockModel::streamed(vec![s1, s2]))));
    impromptu_turn::Turn::default().register(&mut ctx_a);
    ctx_a.tool(echo_tool());
    ctx_a.on("entered", ["model.thought"], move |_, _| {
        let me_m = me_m.clone();
        async move {
            me_m.notify_one();
            Ok(Output::default())
        }
    });
    ctx_a.source(move |sink, _| {
        let model_entered = model_entered.clone();
        async move {
            sink.push(Event::new("external", json!({"source": "u", "text": "go"})));
            model_entered.notified().await;
            sink.push(Event::new("shutdown", json!({"force": true})).with_priority(1));
        }
    });
    let (path_a, tape_a) =
        impromptu_tape::Tape::session(tmp_a.path(), "force-preempt").into_tape().unwrap();
    let err_a = tape_a.run(&mut ctx_a).await.unwrap_err();
    assert_eq!(err_a, "force shutdown");
    let ns_a = nodes(&path_a);
    assert!(ns_a.iter().any(|n| n.record.kind == "event" && n.record.input["mid_turn"] == true));
    let mut rctx_a = Context::default();
    check_replay(&mut rctx_a, &path_a, None).await;
    assert_eq!(rctx_a.turn_state().messages, ctx_a.turn_state().messages);

    // Case B: interrupt arrives during step_tools, followed by recovery turn and shutdown.
    let tmp_b = td();
    let tool_entered = Arc::new(tokio::sync::Notify::new());
    let te_t = tool_entered.clone();
    let mut ctx_b = reg(ctx_m(vec![
        tok_r("", vec![tc("s1", "slow", json!({}))], 4, 1),
        ok_text("recovered"),
    ])
    .0);
    ctx_b.tool(simple_tool("slow", json!({}), move |_| {
        let te_t = te_t.clone();
        async move {
            te_t.notify_one();
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(Output::text("never"))
        }
    }));
    ctx_b.source(move |sink, _| {
        let tool_entered = tool_entered.clone();
        async move {
            sink.push(Event::new("external", json!({"source": "u", "text": "go"})));
            tool_entered.notified().await;
            sink.push(Event::new("interrupt", json!({"reason": "cancel"})).with_priority(1));
            sink.push(Event::new("external", json!({"source": "u", "text": "recover"})));
            sink.push(Event::new("shutdown", Value::Null));
        }
    });
    let tape_b = Tape::session(tmp_b.path(), "tool-interrupt").run(&mut ctx_b).await.unwrap();
    let mut rctx_b = Context::default();
    check_replay(&mut rctx_b, &tape_b, None).await;
    assert_eq!(rctx_b.turn_state().messages, ctx_b.turn_state().messages);
}

#[tokio::test]
async fn replay_preserves_mixed_directive_and_state_patch_handler_order() {
    let dir = tempfile::tempdir().unwrap();
    let (mut ctx, _) = ctx_m(vec![ok_text("done")]);
    let add_mixed_hooks = |c: &mut Context| {
        c.on("first_directive", ["turn.start"], |_, _| async {
            Ok(Output::default().with_patch(impromptu_turn::StatePatch {
                plugin_state_patch: std::collections::BTreeMap::from([
                    ("mix.key".into(), json!("from_directive")),
                    ("mix.deleted".into(), json!("transient")),
                ]),
                ..Default::default()
            }))
        });
        c.on("second_state_patch", ["turn.start"], |_, _| async {
            Ok(Output::default()
                .with_state_put("mix.key", json!("from_state_patch"))
                .with_state_delete("mix.deleted"))
        });
    };
    add_mixed_hooks(&mut ctx);
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "u", "text": "hi"})));
        sink.push(Event::new("shutdown", Value::Null));
    });
    let tape = Tape::session(dir.path(), "mixed-order").run(&mut ctx).await.unwrap();
    assert_eq!(ctx.plugin_state_get("mix.key"), Some(json!("from_state_patch")));
    assert_eq!(ctx.plugin_state_get("mix.deleted"), None);

    let mut rctx = Context::default();
    add_mixed_hooks(&mut rctx);
    check_replay(&mut rctx, &tape, None).await;
    assert_eq!(rctx.plugin_state_get("mix.key"), Some(json!("from_state_patch")));
    assert_eq!(rctx.plugin_state_get("mix.deleted"), None);
}
