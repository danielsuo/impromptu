//! Integration tests for `impromptu_core::emit` (`EmitRouter`, `SchemeRouter<Func>`,
//! `Context::{emit, emit_delayed, fork, emit_handler, on_emit}`, `Model::fork`, and `EmitMsg.targets`).

use impromptu_turn::{ContextTurnExt, EventPartsExt, InputTurnExt, OutputTurnExt};
mod common;

use async_trait::async_trait;
use common::{reply_text, with_test_turn_driver, MockModel};
use impromptu_core::emit::{EmitReceipt, EmitStatus};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{ChunkSink, Message, Model, ModelReply, Part, StatePatch};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct ForkableModel {
    id: usize,
    fork_count: Arc<AtomicUsize>,
}

#[async_trait]
impl Model for ForkableModel {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[Value],
        _on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        Ok(ModelReply {
            text: format!("model-{}", self.id),
            ..Default::default()
        })
    }

    fn fork(&self) -> Option<Arc<dyn Model>> {
        let next = self.fork_count.fetch_add(1, Ordering::SeqCst) + 1;
        Some(Arc::new(ForkableModel {
            id: self.id + next,
            fork_count: self.fork_count.clone(),
        }))
    }
}

#[tokio::test]
async fn self_emit_fanout_missing_scheme_and_input_fields() {
    let seen = Arc::new(Mutex::new(Vec::<(
        String,
        String,
        Value,
        usize,
        i32,
        u64,
        bool,
    )>::new()));
    let seen_http = seen.clone();
    let seen_unix = seen.clone();
    let handled_self = Arc::new(Mutex::new(Vec::<Value>::new()));
    let handled_c = handled_self.clone();

    let mut ctx = Context::default();
    ctx.update_turn_state(|s| s.turns = 4);
    ctx.on_emit("http", move |inp, _| {
        let seen_http = seen_http.clone();
        async move {
            seen_http.lock().unwrap().push((
                inp.name.clone(),
                inp.event.kind.clone(),
                inp.event.payload.clone(),
                inp.parts().len(),
                inp.event.priority,
                inp.turn(),
                inp.ctx.is_some(),
            ));
            Ok(Output::default())
        }
    });
    ctx.emit_handler(
        "unix",
        Func::on("emit.unix", std::iter::empty::<&str>(), move |inp, _| {
            let seen_unix = seen_unix.clone();
            async move {
                seen_unix.lock().unwrap().push((
                    inp.name.clone(),
                    inp.event.kind.clone(),
                    inp.event.payload.clone(),
                    inp.parts().len(),
                    inp.event.priority,
                    inp.turn(),
                    inp.ctx.is_some(),
                ));
                Ok(Output::default())
            }
        }),
    );

    // Detached "self" emit fails closed.
    let detached_err = ctx
        .emit(Event::new("ping", json!({"x": 1})), None)
        .await
        .unwrap_err();
    assert!(detached_err.contains("live event emitter unavailable"));

    // Empty kind fails closed.
    let empty_kind = ctx
        .emit(Event::new("  ", Value::Null), Some(&["http://a"]))
        .await
        .unwrap_err();
    assert!(empty_kind.contains("kind"));

    // Missing scheme fails closed BEFORE any target in the fan-out runs.
    let missing_err = ctx
        .emit(
            Event::new("ping", json!({"n": 1})),
            Some(&["http://a.invalid/ev", "bogus://nope"]),
        )
        .await
        .unwrap_err();
    assert!(missing_err.contains("no emit handler registered for target 'bogus://nope'"));
    assert!(
        seen.lock().unwrap().is_empty(),
        "pre-flight missing target must prevent partial fan-out"
    );

    // Live Context::run attaches EmitRouter and detaches on exit.
    ctx.on("recv", ["demo.fanout"], move |inp, _| {
        let handled_c = handled_c.clone();
        async move {
            handled_c.lock().unwrap().push(inp.event.payload);
            Ok(Output::default())
        }
    });
    ctx.source_with_ctx(|ac, q, _| {
        let ac = ac.clone();
        async move {
            let ev = Event::new("demo.fanout", json!({"ok": true})).with_priority(7).with_parts(vec![Part::Text { text: "p0".into() }]);
            let receipts = ac
                .emit(
                    ev,
                    Some(&["http://127.0.0.1:8080/events", "unix:///tmp/w.sock", "self"]),
                )
                .await
                .unwrap();
            assert_eq!(
                receipts,
                vec![
                    EmitReceipt {
                        status: EmitStatus::Sent,
                        target: "http://127.0.0.1:8080/events".into()
                    },
                    EmitReceipt {
                        status: EmitStatus::Sent,
                        target: "unix:///tmp/w.sock".into()
                    },
                    EmitReceipt {
                        status: EmitStatus::Queued,
                        target: "self".into()
                    },
                ]
            );
            // Default None -> ["self"]
            let self_r = ac
                .emit(Event::new("demo.fanout", json!({"n": 2})), None)
                .await
                .unwrap();
            assert_eq!(
                self_r,
                vec![EmitReceipt {
                    status: EmitStatus::Queued,
                    target: "self".into()
                }]
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
            q.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();

    assert!(
        !ctx.emit_router().has_live(),
        "EmitRouter must detach after Context::run exits"
    );
    let got_routes = seen.lock().unwrap().clone();
    assert_eq!(got_routes.len(), 2);
    assert_eq!(
        got_routes[0],
        (
            "http://127.0.0.1:8080/events".into(),
            "demo.fanout".into(),
            json!({"ok": true}),
            1,
            7,
            4,
            true
        )
    );
    assert_eq!(
        got_routes[1],
        (
            "unix:///tmp/w.sock".into(),
            "demo.fanout".into(),
            json!({"ok": true}),
            1,
            7,
            4,
            true
        )
    );
    assert_eq!(
        *handled_self.lock().unwrap(),
        vec![json!({"ok": true}), json!({"n": 2})]
    );
}

#[tokio::test]
async fn max_event_depth_and_output_contract() {
    let mut ctx = Context::default();
    ctx.emit_router().set_max_depth(2);

    ctx.on_emit("mutate_next", |_, _| async {
        Ok(Output::default().with_next(Default::default()))
    });
    ctx.on_emit("mutate_patch", |_, _| async {
        Ok(Output::default().with_patch(StatePatch::default()))
    });
    ctx.on_emit("mutate_state", |_, _| async {
        Ok(Output::default().with_state_put("h", json!({"x": 1})))
    });
    ctx.on_emit("ack", |inp, _| async move {
        Ok(Output { emit: vec![Event::new("ack.local", inp.event.payload)], ..Default::default() })
    });

    for tgt in ["mutate_next://x", "mutate_patch://x", "mutate_state://x"] {
        let err = ctx
            .emit(Event::new("test.ev", Value::Null), Some(&[tgt]))
            .await
            .unwrap_err();
        assert!(err.contains("cannot mutate Context state"), "{tgt}: {err}");
    }

    // Output.emit fails closed when detached.
    let err = ctx
        .emit(Event::new("test.ev", json!({"a": 1})), Some(&["ack://ok"]))
        .await
        .unwrap_err();
    assert!(err.contains("live event emitter unavailable"), "{err}");

    let ack_seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let ack_c = ack_seen.clone();
    let depth_err = Arc::new(Mutex::new(None::<String>));
    let depth_err_c = depth_err.clone();
    ctx.on("ack.recv", ["ack.local"], move |inp, _| {
        let ack_c = ack_c.clone();
        async move {
            ack_c.lock().unwrap().push(inp.event.payload);
            Ok(Output::default())
        }
    });
    ctx.source_with_ctx(move |ac, q, _| {
        let ac = ac.clone();
        let depth_err_c = depth_err_c.clone();
        async move {
            // 1st self enqueue (via Output.emit) -> depth 1 <= 2 (ok)
            ac.emit(Event::new("x", json!({"step": 1})), Some(&["ack://1"]))
                .await
                .unwrap();
            // 2nd self enqueue -> depth 2 <= 2 (ok)
            ac.emit(Event::new("ack.local", json!({"step": 2})), Some(&["self"]))
                .await
                .unwrap();
            // 3rd self enqueue -> depth 3 > 2 (fail closed)
            let err = ac
                .emit(Event::new("ack.local", json!({"step": 3})), Some(&["self"]))
                .await
                .unwrap_err();
            *depth_err_c.lock().unwrap() = Some(err);
            tokio::time::sleep(Duration::from_millis(30)).await;
            q.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();

    assert!(depth_err
        .lock()
        .unwrap()
        .as_deref()
        .unwrap()
        .contains("max_event_depth (2)"));
    assert_eq!(
        *ack_seen.lock().unwrap(),
        vec![json!({"step": 1}), json!({"step": 2})]
    );
}

#[tokio::test]
async fn context_fork_isolation_vs_clone_sharing() {
    let fork_count = Arc::new(AtomicUsize::new(0));
    let mut parent = with_test_turn_driver(Context::with_model(Arc::new(ForkableModel {
        id: 10,
        fork_count: fork_count.clone(),
    })));
    parent.emit_router().set_max_depth(3);
    parent
        .emit_router()
        .set_default_targets(vec!["self".into()]);
    parent.on_emit("parent", |_, _| async { Ok(Output::default()) });

    // Within a run, Context::clone shares the live EmitRouter; Context::fork isolates live/depth/routes.
    let forked_inside = Arc::new(Mutex::new(
        None::<(
            bool,
            Result<Vec<EmitReceipt>, String>,
            Result<Vec<EmitReceipt>, String>,
        )>,
    ));
    let fi_c = forked_inside.clone();
    let cloned_ok = Arc::new(Mutex::new(false));
    let co_c = cloned_ok.clone();

    parent.source_with_ctx(move |ac, q, _| {
        let clone_snap = ac.clone();
        let mut child = ac.fork();
        let fi_c = fi_c.clone();
        let co_c = co_c.clone();
        async move {
            // Bump parent depth via clone_snap (shared Arc<EmitRouter>).
            let c_res = clone_snap
                .emit(Event::new("noop", Value::Null), Some(&["self"]))
                .await;
            *co_c.lock().unwrap() = c_res.is_ok();

            child.on_emit("childonly", |_, _| async { Ok(Output::default()) });
            let child_live = child.emit_router().has_live();
            let child_self_err = child
                .emit(Event::new("noop", Value::Null), Some(&["self"]))
                .await;
            let child_route_ok = child
                .emit(Event::new("noop", Value::Null), Some(&["parent://x"]))
                .await;
            *fi_c.lock().unwrap() = Some((child_live, child_self_err, child_route_ok));
            q.push(Event::new("shutdown", Value::Null));
        }
    });
    parent.run().await.unwrap();

    assert!(
        *cloned_ok.lock().unwrap(),
        "Context::clone must share live EmitRouter inside run"
    );
    let (child_live, child_self_err, child_route_ok) =
        forked_inside.lock().unwrap().take().unwrap();
    assert!(!child_live, "forked Context must have live = None");
    assert!(child_self_err
        .unwrap_err()
        .contains("live event emitter unavailable"));
    assert!(
        child_route_ok.is_ok(),
        "forked Context must inherit parent route handlers"
    );
    assert_eq!(
        fork_count.load(Ordering::SeqCst),
        1,
        "Context::fork must invoke Model::fork"
    );
    assert_eq!(parent.emit_router().max_depth(), 3);

    // Child route registration must NOT leak into parent.
    let err = parent
        .emit(Event::new("noop", Value::Null), Some(&["childonly://1"]))
        .await
        .unwrap_err();
    assert!(err.contains("no emit handler registered for target 'childonly://1'"));
}

#[tokio::test]
async fn delayed_emit_delivery_and_cancellation() {
    let mut ctx = Context::default();
    let route_hits = Arc::new(AtomicUsize::new(0));
    let route_hits_c = route_hits.clone();
    ctx.on_emit("http", move |_, _| {
        route_hits_c.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });

    let delivered = Arc::new(Mutex::new(Vec::<String>::new()));
    let deliv_c = delivered.clone();
    ctx.on("delayed.recv", ["delayed.ok"], move |inp, _| {
        let deliv_c = deliv_c.clone();
        async move {
            deliv_c
                .lock()
                .unwrap()
                .push(inp.event.payload["tag"].as_str().unwrap().into());
            Ok(Output::default())
        }
    });

    ctx.source_with_ctx(|ac, q, _| {
        let ac = ac.clone();
        async move {
            let r1 = ac
                .emit_delayed(
                    Event::new("delayed.ok", json!({"tag": "fired"})),
                    Some(&["self"]),
                    Duration::from_millis(15),
                )
                .await
                .unwrap();
            assert_eq!(
                r1,
                vec![EmitReceipt {
                    status: EmitStatus::Scheduled,
                    target: "self".into()
                }]
            );

            // Long delay cancelled by Context shutdown.
            let r2 = ac
                .emit_delayed(
                    Event::new("delayed.ok", json!({"tag": "cancelled"})),
                    Some(&["self", "http://127.0.0.1:9999/ev"]),
                    Duration::from_secs(5),
                )
                .await
                .unwrap();
            assert_eq!(r2.len(), 2);
            assert!(r2.iter().all(|r| r.status == EmitStatus::Scheduled));

            tokio::time::sleep(Duration::from_millis(50)).await;
            q.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    assert_eq!(*delivered.lock().unwrap(), vec!["fired".to_string()]);
    assert_eq!(
        route_hits.load(Ordering::SeqCst),
        0,
        "cancelled delayed route must not fire"
    );
}

#[tokio::test]
async fn delayed_emit_cancelled_on_turn_driver_detach() {
    let route_hits = Arc::new(AtomicUsize::new(0));
    let route_hits_c = route_hits.clone();
    let scheduled_hits = Arc::new(AtomicUsize::new(0));
    let sched_c = scheduled_hits.clone();
    let mut ctx = with_test_turn_driver(Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_text("done"),
    ]))));
    ctx.on_emit("http", move |_, _| {
        route_hits_c.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    ctx.on("schedule_on_turn", ["turn.start"], move |inp, _| {
        let sched_c = sched_c.clone();
        async move {
            let ac = inp.ctx.as_ref().unwrap();
            ac.emit_delayed(
                Event::new("delayed.leak", Value::Null),
                Some(&["http://leak.invalid/ev"]),
                Duration::from_millis(60),
            )
            .await
            .unwrap();
            sched_c.fetch_add(1, Ordering::SeqCst);
            Ok(Output::default())
        }
    });
    ctx.source(|q, _| async move {
        q.push(Event::new("external", json!({"text": "go"})));
        tokio::time::sleep(Duration::from_millis(20)).await;
        q.push(Event::new("shutdown", Value::Null));
    });

    // Run ends normally when TurnDriver finishes (no manual ctx.cancel.cancel()).
    ctx.run().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(scheduled_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        route_hits.load(Ordering::SeqCst),
        0,
        "EmitRouter::detach must cancel TurnDriver delayed emits"
    );
}

#[tokio::test]
async fn depth_resets_on_turn_start_and_failed_check_does_not_leak() {
    let mut ctx = with_test_turn_driver(Context::with_model(Arc::new(MockModel::scripted(vec![
        reply_text("turn1"),
        reply_text("turn2"),
    ]))));
    ctx.emit_router().set_max_depth(2);

    let turn_depths = Arc::new(Mutex::new(Vec::<(u64, usize, usize, u32)>::new()));
    let td_c = turn_depths.clone();
    let self_seen = Arc::new(AtomicUsize::new(0));
    let self_seen_c = self_seen.clone();

    ctx.on("count.self", ["turn.tick"], move |_, _| {
        self_seen_c.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    ctx.on("turn_emitter", ["turn.start"], move |inp, _| {
        let td_c = td_c.clone();
        async move {
            let ac = inp.ctx.as_ref().unwrap();
            let mut ok_count = 0usize;
            let mut err_count = 0usize;
            for _ in 0..3 {
                match ac
                    .emit(Event::new("turn.tick", Value::Null), Some(&["self"]))
                    .await
                {
                    Ok(_) => ok_count += 1,
                    Err(_) => err_count += 1,
                }
            }
            // Partial multi-target delayed emit exceeding remaining budget must NOT mutate depth.
            let batch_err = ac
                .emit_delayed(
                    Event::new("turn.tick", Value::Null),
                    Some(&["self", "self"]),
                    Duration::from_millis(20),
                )
                .await
                .unwrap_err();
            assert!(batch_err.contains("max_event_depth (2)"));
            td_c.lock()
                .unwrap()
                .push((inp.turn(), ok_count, err_count, ac.emit_router().depth()));
            Ok(Output::default())
        }
    });
    ctx.source(|q, _| async move {
        q.push(Event::new("external", json!({"text": "1"})));
        tokio::time::sleep(Duration::from_millis(40)).await;
        q.push(Event::new("external", json!({"text": "2"})));
        tokio::time::sleep(Duration::from_millis(40)).await;
        q.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.unwrap();

    let snaps = turn_depths.lock().unwrap().clone();
    assert!(snaps.len() >= 2, "expected >=2 turns, got {snaps:?}");
    for (_, ok_count, err_count, depth_after) in &snaps {
        assert_eq!(*ok_count, 2);
        assert_eq!(*err_count, 1);
        assert_eq!(
            *depth_after, 2,
            "rejected depth checks must not leak increments"
        );
    }
    assert_eq!(self_seen.load(Ordering::SeqCst), snaps.len() * 2);
}

#[tokio::test]
async fn delayed_route_output_emit_enforces_max_depth_when_ctx_is_none() {
    let mut ctx = Context::default();
    ctx.emit_router().set_max_depth(1);
    ctx.on_emit("burst", |_, _| async {
        Ok(Output { emit: vec![
                Event::new("burst.ev", json!({"n": 1})),
                Event::new("burst.ev", json!({"n": 2})),
            ], ..Default::default() })
    });

    let delivered = Arc::new(Mutex::new(Vec::<Value>::new()));
    let deliv_c = delivered.clone();
    ctx.on("burst.recv", ["burst.ev"], move |inp, _| {
        let deliv_c = deliv_c.clone();
        async move {
            deliv_c.lock().unwrap().push(inp.event.payload);
            Ok(Output::default())
        }
    });

    let router = ctx.emit_router().clone();
    let depth_after = Arc::new(Mutex::new(0u32));
    let da_c = depth_after.clone();
    ctx.source(move |q, _| {
        let router = router.clone();
        let da_c = da_c.clone();
        async move {
            router
                .emit_delayed(
                    Event::new("burst.trigger", Value::Null),
                    Some(&["burst://1"]),
                    Duration::from_millis(15),
                    0,
                    None,
                    None,
                )
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(60)).await;
            *da_c.lock().unwrap() = router.depth();
            q.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();

    assert_eq!(*delivered.lock().unwrap(), vec![json!({"n": 1})]);
    assert_eq!(*depth_after.lock().unwrap(), 1);
}

#[tokio::test]
async fn scheme_router_default_targets_zero_delay_and_fork_cancel_isolation() {
    use impromptu_core::emit::SchemeRouter;
    use std::time::Instant;

    let sr: SchemeRouter<str> = SchemeRouter::default();
    sr.register("UNIX://", Arc::from("u-handler"));
    let (scheme, resolved) = sr.resolve("unix:///tmp/demo.sock");
    assert_eq!(scheme, "unix");
    assert_eq!(resolved.as_deref(), Some("u-handler"));

    let forked_sr = sr.fork_snapshot();
    forked_sr.register("custom", Arc::from("c-handler"));
    assert!(sr.resolve("custom://1").1.is_none());
    assert_eq!(forked_sr.resolve("custom://1").1.as_deref(), Some("c-handler"));

    let mut ctx = Context::default();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_c = seen.clone();
    ctx.on_emit("unix", move |inp, _| {
        let seen_c = seen_c.clone();
        async move {
            seen_c.lock().unwrap().push(inp.name);
            Ok(Output::default())
        }
    });
    ctx.emit_router()
        .set_default_targets(vec!["  ".into(), " unix:///tmp/a.sock ".into(), "self".into()]);
    assert_eq!(
        ctx.emit_router().default_targets(),
        vec!["unix:///tmp/a.sock".to_string(), "self".to_string()]
    );

    // Empty target entry fails closed.
    let empty_err = ctx
        .emit(Event::new("ping", Value::Null), Some(&["  "]))
        .await
        .unwrap_err();
    assert!(empty_err.contains("must not be empty"), "{empty_err}");

    let zero_receipts = Arc::new(Mutex::new(Vec::<EmitReceipt>::new()));
    let zr_c = zero_receipts.clone();
    ctx.source_with_ctx(move |ac, q, _| {
        let ac = ac.clone();
        let zr_c = zr_c.clone();
        async move {
            // Duration::ZERO executes immediately via emit() using configured default_targets.
            let r = ac
                .emit_delayed(Event::new("ping", Value::Null), None, Duration::ZERO)
                .await
                .unwrap();
            *zr_c.lock().unwrap() = r;
            q.push(Event::new("shutdown", Value::Null));
        }
    });
    ctx.run().await.unwrap();

    assert_eq!(
        *zero_receipts.lock().unwrap(),
        vec![
            EmitReceipt {
                status: EmitStatus::Sent,
                target: "unix:///tmp/a.sock".into()
            },
            EmitReceipt {
                status: EmitStatus::Queued,
                target: "self".into()
            },
        ]
    );
    assert_eq!(*seen.lock().unwrap(), vec!["unix:///tmp/a.sock".to_string()]);

    // Context::fork preserves deadline and isolates child cancellation from parent while parent
    // cancellation cascades to child.
    let mut parent = Context::default();
    parent.deadline = Some(Instant::now() + Duration::from_secs(10));
    let child_a = parent.fork();
    let child_b = parent.fork();
    assert_eq!(child_a.deadline, parent.deadline);

    child_a.cancel.cancel();
    assert!(!parent.cancel.is_cancelled());
    assert!(!child_b.cancel.is_cancelled());

    parent.cancel.cancel();
    assert!(child_b.cancel.is_cancelled());
}
