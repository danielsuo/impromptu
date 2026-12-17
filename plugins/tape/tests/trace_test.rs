use impromptu_host::{ContextToolExt, ContextTurnExt, OutputTurnExt};
use crate::common::*;
use impromptu_tape::trace_db::{TraceDb, TraceEntry};
use impromptu_tape::{TapeTrajectory, MAX_TRACE_PREVIEW_BYTES};

#[tokio::test] // allow_core_test
async fn tape_trajectory_coalesces_by_size_flushes_boundaries_and_truncates_tools() {
    let (db, z) = (TraceDb::open_in_memory().unwrap(), Duration::ZERO);
    let parts = ["a".repeat(250), "b".repeat(250), "c".repeat(100)];
    let prefix = parts.concat();
    let txt =
        parts.into_iter().chain(["end1".into(), "end2".into()]).map(|s| (StreamChunk::Text(s), z));
    let s1c: Vec<_> = (0..20).map(|_| (StreamChunk::Thought("t".into()), z)).chain(txt).collect();
    let c1 = tc("call-1", "big_echo", json!({"repeat": 4500, "blob": "Q".repeat(5000)}));
    let s1 = ModelReply {
        thought: "t".repeat(20),
        text: format!("{prefix}end1end2"),
        calls: vec![c1],
        ..Default::default()
    };
    let s2c = vec![(StreamChunk::Text("all ".into()), z), (StreamChunk::Text("done".into()), z)];
    let model = Arc::new(MockModel::streamed(vec![
        step(s1c, 0, Ok(s1)),
        step(s2c, 0, ok_text("all done")),
    ]));
    let sch = json!({"repeat": {"type": "integer"}, "blob": {"type": "string"}});
    let big_echo = simple_tool("big_echo", sch, |inp| async move {
        let sz = inp.event.payload.get("repeat").and_then(Value::as_u64).unwrap_or(4000) as usize;
        Ok(Output::text(format!("{}🚀{}", "x".repeat(2046), "z".repeat(sz.saturating_sub(2050)))))
    });
    let mut ctx = Context::with_model(model);
    TapeTrajectory::new(db.clone(), "w1").attach(&mut ctx);
    ctx.tool(big_echo);
    send_exts(ctx, &["run"], false).run().await.unwrap();

    let tr = db.since("w1", 0, 200).unwrap();
    assert!(tr[0].kind == "turn.start" && tr.last().unwrap().kind == "turn.done");
    let texts = |k: &str, s: Option<u32>| -> Vec<&str> {
        let f = |t: &&TraceEntry| t.kind == k && s.is_none_or(|n| t.step == n);
        tr.iter().filter(f).filter_map(|t| t.payload["text"].as_str()).collect()
    };
    assert_eq!(texts("model.thought", None), vec!["t".repeat(20).as_str()]);
    assert_eq!(texts("model.chunk", Some(1)), vec![prefix.as_str(), "end1end2"]);
    assert_eq!(texts("model.chunk", Some(2)), vec!["all done"]);

    let pos = |k: &str| tr.iter().position(|t| t.kind == k).unwrap();
    let idx_sd = tr.iter().position(|t| t.kind == "step.done" && t.step == 1).unwrap();
    let idx_last = tr.iter().rposition(|t| t.kind == "model.chunk" && t.step == 1).unwrap();
    let (idx_tc, idx_td) = (pos("tool.call"), pos("tool.done"));
    assert!(idx_last < idx_sd && idx_sd < idx_tc && idx_tc < idx_td);
    let (p_tc, p_td) = (&tr[idx_tc].payload, &tr[idx_td].payload);
    assert!(p_tc["truncated"] == json!(true) && p_td["truncated"] == json!(true));
    assert!(p_td["ok"] == json!(true) && p_td["output"].as_str().unwrap().len() == 2046);
    assert!(p_tc["args"].as_str().unwrap().len() <= MAX_TRACE_PREVIEW_BYTES);
}

#[tokio::test] // allow_core_test
async fn tape_trajectory_flushes_on_250ms_timer_before_stream_end() {
    let (db, saw) = (TraceDb::open_in_memory().unwrap(), Arc::new(Mutex::new(Vec::new())));
    let (probe, saw_p) = (db.clone(), saw.clone());
    let cs = vec![
        (StreamChunk::Text("hello ".into()), Duration::from_millis(10)),
        (StreamChunk::Text("world".into()), Duration::ZERO),
    ];
    let mut s = step(cs, 380, ok_text("hello world"));
    s.on_before_return = Some(Box::new(move || {
        let v = probe.since("w-timer", 0, 50).unwrap();
        let it = v.into_iter().filter(|e| e.kind == "model.chunk");
        *saw_p.lock().unwrap() =
            it.filter_map(|e| e.payload["text"].as_str().map(str::to_string)).collect();
    }));
    let mut ctx = Context::with_model(Arc::new(MockModel::streamed(vec![s])));
    TapeTrajectory::new(db, "w-timer").attach(&mut ctx);
    send_exts(ctx, &["t"], false).run().await.unwrap();
    assert_eq!(*saw.lock().unwrap(), vec!["hello world"]);
}

#[tokio::test] // allow_core_test
async fn tape_trajectory_requires_principal_marks_non_record_and_flushes_on_model_error() {
    let bare_db = TraceDb::open_in_memory().unwrap();
    let mut bare = ctx_m(vec![ok_text("hi")]).0;
    TapeTrajectory::new(bare_db.clone(), "").attach(&mut bare);
    send_exts(bare, &["ping"], false).run().await.unwrap();
    assert!(bare_db.since("agent", 0, 20).unwrap().is_empty());

    let db = TraceDb::open_in_memory().unwrap();
    let cs = vec![(StreamChunk::Text("partial-before-err".into()), Duration::ZERO)];
    let mut ctx = Context::with_model(Arc::new(MockModel::streamed(vec![step(
        cs,
        0,
        Err("upstream timeout".into()),
    )])));
    ctx.set_trusted("principal", json!("worker-trusted"));
    TapeTrajectory::new(db.clone(), "").attach(&mut ctx);
    assert!(impromptu_tape::subscriptions(&ctx).iter().any(|s| s.name == "tape_trajectory"));
    assert!(ctx.funcs.iter().any(|f| !f.on.is_empty() && f.name == "tape_trajectory"));
    assert!(send_exts(ctx, &["fail step"], false).run().await.is_err());
    let tr = db.since("worker-trusted", 0, 50).unwrap();
    let (ic, ie) = (
        tr.iter().position(|t| t.kind == "model.chunk").unwrap(),
        tr.iter().position(|t| t.kind == "model.error").unwrap(),
    );
    assert!(ic < ie && tr[ic].payload["text"] == "partial-before-err");
    assert_eq!(tr[ie].payload["error"], json!("upstream timeout"));
}

#[tokio::test] // allow_core_test
async fn tape_trajectory_records_skill_usage_even_when_registered_before_skills() {
    let db = TraceDb::open_in_memory().unwrap();
    let mut ctx = ctx_m(vec![ok_text("done")]).0;
    ctx.set_trusted("principal", json!("skill-observer"));
    // Register TapeTrajectory BEFORE the turn.start skills producer to prove priority ordering.
    TapeTrajectory::new(db.clone(), "").attach(&mut ctx);
    ctx.on("skills", ["turn.start"], |inp, _| async move {
        let state = json!({
            "loaded_count": 2,
            "invocable": ["alpha"],
            "injected_skills": ["alpha"],
            "origin_counts": {"config": 1, "workspace": 1},
            "turn_usage": [{
                "name": "alpha",
                "origin": "workspace",
                "source": "/ws/skills/alpha/SKILL.md",
                "path": "/ws/skills/alpha/SKILL.md",
                "via": "/ws/skills",
                "mode": "injected",
                "trigger": "user_slash",
                "matched": "/alpha"
            }]
        });
        Ok(Output::default().with_plugin_state(&inp.name, &state))
    });
    send_exts(ctx, &["/alpha help"], true).run().await.unwrap();

    let tr = db.since("skill-observer", 0, 50).unwrap();
    let su = tr.iter().find(|e| e.kind == "skills.usage").expect("skills.usage trace entry");
    assert_eq!(su.payload["injected_count"], json!(1));
    assert_eq!(su.payload["skills"][0]["name"], json!("alpha"));
    assert_eq!(su.payload["skills"][0]["origin"], json!("workspace"));
    assert_eq!(su.payload["skills"][0]["trigger"], json!("user_slash"));

    let rows = db.skill_usage(Some("skill-observer"), None, None, 20).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].skill_name, "alpha");
    assert_eq!(rows[0].via.as_deref(), Some("/ws/skills"));
    assert_eq!(rows[0].matched.as_deref(), Some("/alpha"));

    // Legacy SkillsState with `injected_skills` (no `turn_usage`) also persists into skill_usage.
    let db2 = TraceDb::open_in_memory().unwrap();
    let mut ctx2 = ctx_m(vec![ok_text("done")]).0;
    ctx2.set_trusted("principal", json!("legacy-observer"));
    TapeTrajectory::new(db2.clone(), "").attach(&mut ctx2);
    ctx2.on("skills", ["turn.start"], |inp, _| async move {
        Ok(Output::default().with_plugin_state(&inp.name, &json!({
                "loaded_count": 1,
                "invocable": ["beta"],
                "injected_skills": ["beta"],
                "available": [{"name": "beta", "source": "/s/beta/SKILL.md", "path": "/s/beta/SKILL.md"}]
            })))
    });
    send_exts(ctx2, &["beta"], true).run().await.unwrap();
    let lrows = db2.skill_usage(Some("legacy-observer"), None, None, 20).unwrap();
    assert_eq!(lrows.len(), 1);
    assert_eq!((lrows[0].skill_name.as_str(), lrows[0].trigger.as_str()), ("beta", "turn_match"));
}

#[tokio::test] // allow_core_test
async fn tape_trajectory_preserves_step_done_telemetry_across_large_payload_truncation() {
    let db = TraceDb::open_in_memory().unwrap();
    let big_call = tc("call-big", "big_echo", json!({"blob": "B".repeat(10_000)}));
    let s1 = ModelReply {
        thought: "T".repeat(12_000),
        text: "A".repeat(12_000),
        signature: Some("S".repeat(3_000)),
        calls: vec![big_call],
        ms: 1_450,
        ttft_ms: Some(210),
        meta: [
            ("tokens_in".into(), json!(123_456)),
            ("tokens_out".into(), json!(1_234)),
            ("tokens_thought".into(), json!(567)),
            ("tokens_cached".into(), json!(89_000)),
            ("cost_usd".into(), json!(0.042)),
        ]
        .into_iter()
        .collect(),
    };
    let s2 = ModelReply {
        thought: "U".repeat(5_000),
        text: "Z".repeat(5_000),
        calls: vec![],
        ms: 330,
        ttft_ms: Some(85),
        meta: [
            ("tokens_in".into(), json!(20_000)),
            ("tokens_out".into(), json!(400)),
            ("tokens_thought".into(), json!(100)),
            ("tokens_cached".into(), json!(15_000)),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let big_echo = simple_tool(
        "big_echo",
        json!({"blob": {"type": "string"}}),
        |_| async move { Ok(Output::text("ok")) },
    );
    let mut ctx = Context::with_model(Arc::new(MockModel::scripted(vec![Ok(s1), Ok(s2)])));
    TapeTrajectory::new(db.clone(), "w-big").attach(&mut ctx);
    ctx.tool(big_echo);
    send_exts(ctx, &["run big"], false).run().await.unwrap();

    let tr = db.since("w-big", 0, 100).unwrap();
    let step_dones: Vec<_> = tr.iter().filter(|e| e.kind == "step.done").collect();
    assert_eq!(step_dones.len(), 2, "expected 2 step.done entries: {tr:?}");

    let p1 = &step_dones[0].payload;
    assert_eq!(p1["truncated"], json!(true));
    assert_eq!(p1["tokens_in"], json!(123_456));
    assert_eq!(p1["tokens_cached"], json!(89_000));
    assert_eq!(p1["tokens_out"], json!(1_234));
    assert_eq!(p1["tokens_thought"], json!(567));
    assert_eq!(p1["ms"], json!(1_450));
    assert_eq!(p1["ttft_ms"], json!(210));
    assert_eq!(p1["cost_usd"], json!(0.042));
    assert!(p1["text"].as_str().unwrap().len() <= 256);
    assert!(p1["thought"].as_str().unwrap().len() <= 256);
    assert!(p1.to_string().len() <= MAX_TRACE_PREVIEW_BYTES);

    let p2 = &step_dones[1].payload;
    assert_eq!(p2["truncated"], json!(true));
    assert_eq!(p2["tokens_in"], json!(20_000));
    assert_eq!(p2["tokens_cached"], json!(15_000));
    assert_eq!(p2["tokens_out"], json!(400));
    assert_eq!(p2["tokens_thought"], json!(100));
    assert_eq!(p2["ms"], json!(330));
    assert_eq!(p2["ttft_ms"], json!(85));

    // Also verify external/custom step.done payloads carrying `usage`, `model`, `stop_reason`,
    // `reply`, and large extra fields preserve all telemetry fields through TapeTrajectory.
    let db2 = TraceDb::open_in_memory().unwrap();
    let mut ctx2 = Context::default();
    TapeTrajectory::new(db2.clone(), "w-ext").attach(&mut ctx2);
    ctx2.set_trusted("principal", json!("w-ext"));
    ctx2.on("emit", ["step.done"], |_inp, _| async { Ok(Output::default()) });
    ctx2.source(|sink, _| async move {
        sink.push(Event::new(
            "step.done",
            json!({
                "turn": 1,
                "step": 1,
                "model": "model-alpha-high",
                "stop_reason": "STOP",
                "ms": 880,
                "ttft_ms": 115,
                "usage": {
                    "tokens_in": 9_900,
                    "tokens_cached": 4_400,
                    "tokens_out": 321,
                    "tokens_thought": 77
                },
                "text": "R".repeat(12_000),
                "thought": "Q".repeat(6_000),
                "extra_blob": "X".repeat(8_000),
                "reply": {
                    "text": "R".repeat(12_000),
                    "finish_reason": "STOP"
                }
            }),
        ));
        sink.push(Event::new("shutdown", Value::Null));
    });
    ctx2.run().await.unwrap();
    let ext = db2.since("w-ext", 0, 20).unwrap();
    let sd = ext.iter().find(|e| e.kind == "step.done").expect("step.done trace");
    assert_eq!(sd.payload["truncated"], json!(true));
    assert_eq!(sd.payload["model"], json!("model-alpha-high"));
    assert_eq!(sd.payload["stop_reason"], json!("STOP"));
    assert_eq!(sd.payload["ms"], json!(880));
    assert_eq!(sd.payload["ttft_ms"], json!(115));
    assert_eq!(sd.payload["usage"]["tokens_in"], json!(9_900));
    assert_eq!(sd.payload["usage"]["tokens_cached"], json!(4_400));
    assert_eq!(sd.payload["usage"]["tokens_out"], json!(321));
    assert_eq!(sd.payload["usage"]["tokens_thought"], json!(77));
    assert_eq!(sd.payload["reply"]["finish_reason"], json!("STOP"));
    assert!(sd.payload.to_string().len() <= MAX_TRACE_PREVIEW_BYTES);
}
