use impromptu_host::{ContextToolExt, ContextTurnExt, FuncToolExt, InputTurnExt, OutputTurnExt};
use crate::common::*;
use impromptu_host::rpc::validate_json_schema;
use impromptu_host::schema_for;
use impromptu_tape::Tape;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

fn attach_return_output(ctx: &mut Context, schema: Value) -> Arc<Mutex<Option<Value>>> {
    let slot = Arc::new(Mutex::new(None));
    let slot2 = Arc::clone(&slot);
    let queue = ctx.event_queue.get_or_insert_with(impromptu_core::EventQueue::default).clone();
    let spec = json!({
        "name": "return_output",
        "description": "Return typed verdict",
        "parameters": schema,
    });
    ctx.tool(Func::tool(spec, move |inp| {
        let (slot, schema, queue, args) =
            (Arc::clone(&slot2), schema.clone(), queue.clone(), inp.event.payload);
        async move {
            validate_json_schema(&schema, &args)
                .map_err(|e| format!("Invalid arguments for 'return_output': {e}"))?;
            *slot.lock().unwrap() = Some(args);
            queue.push(Event::new("shutdown", Value::Null).with_priority(100));
            Ok(Output::text("ok"))
        }
    }));
    slot
}

async fn rec_run<O: JsonSchema + DeserializeOwned + Send + 'static>(
    ctx: &Context,
    input: &str,
    root: &Path,
    sess: &str,
) -> Result<(O, PathBuf), String> {
    let (path, tape) = Tape::session(root, sess).into_tape()?;
    let err = tape.error_slot();
    let mut child = ctx.fork();
    child.set_turn_state(Default::default());
    child.event_queue = None;
    let slot = attach_return_output(&mut child, schema_for::<O>());
    tape.attach(&mut child);
    let run_res = impromptu_turn::run_single_turn_prompt(&mut child, input).await;
    let err_msg = err.lock().unwrap().take();
    if let Some(e) = err_msg {
        return Err(e);
    }
    run_res?;
    let val = slot.lock().unwrap().take().ok_or("missing return_output")?;
    let out: O = serde_json::from_value(val).map_err(|e| e.to_string())?;
    Ok((out, path))
}

#[tokio::test] // allow_core_test
async fn spawn_tool_local_output_schema_trace_and_replay() {
    let tmp = td();
    let ok = tok_r("", vec![tc("r1", "return_output", json!({"passed": true, "score": 95}))], 6, 3);
    let sp1 = json!({"input": "compute grade", "output_schema": schema_for::<VerdictOut>()});
    let (out, t_sp) = rec_run::<VerdictOut>(&ctx_m(vec![ok.clone()]).0, "g", tmp.path(), "cv")
        .await
        .unwrap();
    assert!(
        out == VerdictOut { passed: true, score: 95 } && replay_ok(&t_sp).await.turn_state().turns == 1
    );

    let (c0, backend) =
        ctx_m(vec![tok_r("", vec![tc("p1", "sub_run", sp1)], 10, 5), ok, ok_text("done")]);
    let mut ctx = c0.with(|c| {
        c.tool(simple_tool(
            "sub_run",
            json!({"input": {"type": "STRING"}, "output_schema": {"type": "OBJECT"}}),
            |inp| async move {
                let parent = inp.ctx().unwrap();
                let mut child = parent.fork();
                child.set_turn_state(Default::default());
                child.event_queue = None;
                child.funcs.retain(|f| !f.name.starts_with("tape"));
                child.set_system_prompt("Call return_output.");
                let slot = attach_return_output(&mut child, inp.event.payload["output_schema"].clone());
                impromptu_turn::run_single_turn_prompt(
                    &mut child,
                    inp.event.payload["input"].as_str().unwrap_or_default(),
                )
                .await?;
                let val = slot.lock().unwrap().take().unwrap();
                Ok(Output::text(json!({"ok": true, "output": val}).to_string()))
            },
        ));
    });
    ctx.set_trusted("trace_id", "trace-ct");
    let seen = push_on(&mut ctx, false, "trace_rec", &["turn.start"], |i| {
        i.ctx().and_then(|c| c.trusted().get("trace_id").and_then(|v| v.as_str()).map(String::from))
    });
    let (_tmp, tape, ctx) = rec_texts(ctx, "call-tool-local", &["parent root"]).await;
    let raw = ctx.turn_state().messages[2].results[0].output.as_ref().unwrap().clone();
    let p1: Value = serde_json::from_str(&raw).unwrap();
    assert!(ctx.turn_state().messages.last().unwrap().content == "done" && p1["ok"] == true);
    assert_eq!(p1["output"], json!({"passed": true, "score": 95}));
    assert!(
        backend.reqs().len() == 3
            && (backend.reqs()[1][1].content == "compute grade"
                || backend.reqs()[1][1].content.starts_with("compute grade\nnow: "))
    );
    assert!(seen.lock().unwrap().iter().all(|t| t.as_deref() == Some("trace-ct")));
    replay_ok(&tape).await;
}

#[tokio::test] // allow_core_test
async fn exported_tape_with_sibling_blobs_replays_after_original_state_dir_deleted() {
    let tmp = td();
    let (sd, ed) = (tmp.path().join("state"), tmp.path().join("exported"));
    let orig = sd.join("trajectories/2026-11-24/sess-blob.jsonl");
    fs::create_dir_all(orig.parent().unwrap()).unwrap();
    let big = "X".repeat(4096);
    let mut ctx = Context::with_model(Arc::new(EchoModel));
    impromptu_turn::Turn::default().register(&mut ctx);
    Tape::new(&orig).attach(&mut ctx);
    ctx.set_system_prompt("blob");
    assert!(impromptu_turn::run_single_turn_prompt(&mut ctx, &big).await.unwrap().contains(&big));
    assert!(fs::read_to_string(&orig).unwrap().contains("\"$blob\""));
    fs::create_dir_all(ed.join("blobs")).unwrap();
    let exp = ed.join("trajectory.jsonl");
    fs::copy(&orig, &exp).unwrap();
    for e in fs::read_dir(sd.join("blobs")).unwrap().flatten() {
        fs::copy(e.path(), ed.join("blobs").join(e.file_name())).unwrap();
    }
    fs::remove_dir_all(&sd).unwrap();
    assert!(replay_ok(&exp).await.turn_state().messages.iter().any(|m| m.content.contains(&big)));
}

#[tokio::test] // allow_core_test
async fn tool_call_gates_and_callback_priority_replay_deterministically() {
    let execs = Arc::new(AtomicUsize::new(0));
    let ec = execs.clone();
    let tool = simple_tool("deploy_prod", json!({"env": {"type": "STRING"}}), move |inp| {
        ec.fetch_add(1, Ordering::SeqCst);
        let role =
            inp.ctx().and_then(|c| c.trusted().get("role").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
        let msg = format!("{}@{role}", inp.event.payload["env"].as_str().unwrap_or(""));
        async move { Ok(Output::text(msg)) }
    });
    let order = Arc::new(Mutex::new(Vec::<&str>::new()));
    let calls = vec![
        tc("t1", "deploy_prod", json!({"env": "blk"})),
        tc("d4", "deploy_prod", json!({"env": "prod"})),
    ];
    let mut ctx = ctx_m(vec![tok_r("", calls, 0, 0), ok_text("deployed ok")]).0;
    ctx.set_trusted("role", "release-admin");
    ctx.tool(tool);
    for (n, p) in [("p_late", 100), ("p_early", -50)] {
        let l = order.clone();
        ctx.tool(
            Func::on(n, ["turn.start"], move |_, _| {
                let l = l.clone();
                async move {
                    l.lock().unwrap().push(n);
                    Ok(Output::default())
                }
            })
            .with_priority(p),
        );
    }
    ctx.tool(
        Func::on("approval_gate", ["tool.call"], |inp, _| async move {
            tokio::task::yield_now().await;
            let admin = inp.ctx().and_then(|c| c.trusted().get("role").and_then(Value::as_str).map(str::to_string)).as_deref()
                == Some("release-admin");
            if admin && inp.event.payload["args"]["env"] == "prod" {
                return Ok(Output::default());
            }
            Err((if admin { "denied" } else { "unauth" }).into())
        })
        .with_priority(-10),
    );
    let (_tmp, tape, ctx) = rec_texts(ctx, "approval-gate", &["deploy"]).await;
    let r0 = &ctx.turn_state().messages[2].results[0].output;
    assert_eq!((*order.lock().unwrap()).as_slice(), ["p_early", "p_late"]);
    assert!(execs.load(Ordering::SeqCst) == 1 && *r0 == Err("denied".into()));
    assert_eq!(ctx.turn_state().messages.last().unwrap().content, "deployed ok");
    assert_eq!(replay_ok(&tape).await.turn_state().messages, ctx.turn_state().messages);
}

#[tokio::test] // allow_core_test
async fn imp_call_typed_output_recovers_from_invalid_args_and_replays_cleanly() {
    let tmp = td();
    let (c0, reqs) = ctx_m(vec![
        tok_r("", vec![tc("bad", "return_output", json!({"passed": true}))], 12, 4),
        tok_r("", vec![tc("ok", "return_output", json!({"passed": true, "score": 95}))], 18, 6),
    ]);
    let mut ctx = c0;
    ctx.set_trusted("trace_id", "trace-call-42");
    let seen = push_on(&mut ctx, false, "trace_obs", &["turn.start", "turn.done"], |i| {
        i.ctx().and_then(|c| c.trusted().get("trace_id").and_then(Value::as_str).map(String::from))
    });
    let (out, tape) =
        rec_run::<VerdictOut>(&ctx, "grade", tmp.path(), "call-v").await.unwrap();
    assert!(out == VerdictOut { passed: true, score: 95 } && ctx.turn_state().messages.is_empty());
    assert_eq!(*seen.lock().unwrap(), vec![Some("trace-call-42".into()); 2]);
    let r = reqs.reqs();
    let bad = |x: &impromptu_host::ToolResult| {
        x.output.as_ref().is_err_and(|e| e.contains("Invalid arguments"))
    };
    assert!(r.len() == 2 && r[1].iter().flat_map(|m| &m.results).any(bad));
    assert_eq!(replay_ok(&tape).await.turn_state().turns, 1);
}

#[tokio::test] // allow_core_test
async fn typed_plugin_state_schema_validation_rejects_drift_and_preserves_replay() {
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct CState {
        turns: u64,
        #[serde(default)]
        tag: String,
    }
    const KEY: &str = "typed-counter";
    let add_c = |mut ctx: Context| -> Context {
        if ctx.plugin_state_get(KEY).is_none() {
            ctx.plugin_state_insert(KEY, json!(CState { turns: 0, tag: "init".into() }));
        }
        ctx.on(KEY, ["turn.start"], |inp, _app| async move {
            let mut st: CState = inp.turn_state().plugin_state
                .get(&inp.name)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            (st.turns, st.tag) = (st.turns + 1, "updated".into());
            Ok(Output::default().with_plugin_state(&inp.name, &st))
        });
        ctx
    };
    let tmp = td();
    let mut ctx = add_c(Context::with_model(Arc::new(EchoModel)));
    ctx.on("typed-reader", ["turn.done"], |inp, _app| async move {
        let got: CState = serde_json::from_value(inp.turn_state().plugin_state[KEY].clone()).unwrap();
        assert_eq!(got, CState { turns: 1, tag: "updated".into() });
        Ok(Output::default())
    });
    let mut ctx = send_exts(ctx, &["ping"], false);
    let tape = Tape::session(tmp.path(), "typed-state").run(&mut ctx).await.unwrap();
    let got_st: CState = serde_json::from_value(ctx.plugin_state_get(KEY).unwrap().clone()).unwrap();
    assert_eq!(got_st.turns, 1);

    let mut dctx = send_exts(Context::with_model(Arc::new(EchoModel)), &["ping"], false);
    if dctx.plugin_state_get(KEY).is_none() { dctx.plugin_state_insert(KEY, json!(CState::default())); }
    dctx.on(KEY, ["turn.start"], |_, _| async {
        Ok(Output::default().with_plugin_state(KEY, &json!({"turns": "bad"})))
    });
    dctx.run().await.unwrap();
    let bad = &dctx.turn_state();
    assert!(serde_json::from_value::<CState>(bad.plugin_state[KEY].clone()).is_err());
    check_replay(&mut add_c(Context::default()), &tape, Some(KEY)).await;
    let ps: BTreeMap<String, Value> =
        serde_json::from_value(json!({"typed-counter": {"turns": 7}})).unwrap();
    assert_eq!(serde_json::from_value::<CState>(ps[KEY].clone()).unwrap().turns, 7);
}

#[tokio::test] // allow_core_test
async fn callback_priority_ordering_and_block_precedence_compose_deterministically() {
    let execs = Arc::new(AtomicUsize::new(0));
    let ec = execs.clone();
    let tool = simple_tool("deploy_prod", json!({"env": {"type": "STRING"}}), move |inp| {
        ec.fetch_add(1, Ordering::SeqCst);
        let msg = format!("deployed {}", inp.event.payload["env"].as_str().unwrap_or(""));
        async move { Ok(Output::text(msg)) }
    });
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let reg = |mut c: Context, log: Arc<Mutex<Vec<String>>>| -> Context {
        let mk = |n: &'static str, l: &Arc<Mutex<Vec<String>>>| {
            let l = l.clone();
            move |_, _| {
                let l = l.clone();
                async move {
                    l.lock().unwrap().push(n.into());
                    Ok(Output::default())
                }
            }
        };
        for (n, p) in [("p_late", 100), ("p_mid_1", 0), ("p_early", -50), ("p_mid_2", 0)] {
            c.tool(Func::on(n, ["turn.start"], mk(n, &log)).with_priority(p));
        }
        for (n, p) in [("obs_late", 10), ("obs_early", -10)] {
            c.tool(Func::on(n, ["turn.start"], mk(n, &log)).with_priority(p));
        }
        c
    };
    let steps = vec![
        tok_r("", vec![tc("t1", "deploy_prod", json!({"env": "orig"}))], 0, 0),
        ok_text("after blocked"),
    ];
    let mut c_m = ctx_m(steps).0;
    c_m.tool(tool);
    let mut ctx1 = reg(c_m, order.clone());
    ctx1.tool(
        Func::on("approver", ["tool.call"], |_, _| async { Ok(Output::default()) })
            .with_priority(-20),
    );
    ctx1.tool(
        Func::on("blocker", ["tool.call"], |_, _| async { Err("denied".into()) }).with_priority(10),
    );
    let (_tmp, tape1, ctx1) = rec_texts(ctx1, "precedence-block", &["go"]).await;
    let want = ["p_early", "obs_early", "p_mid_1", "p_mid_2", "obs_late", "p_late"];
    assert!(*order.lock().unwrap() == want && execs.load(Ordering::SeqCst) == 0);
    assert_eq!(ctx1.turn_state().messages[2].results[0].output, Err("denied".into()));
    assert_eq!(recon(&tape1, None).state.messages, ctx1.turn_state().messages);
    check_replay(&mut reg(Context::default(), Arc::default()), &tape1, None).await;
}
