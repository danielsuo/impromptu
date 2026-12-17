//! Pure non-LLM tests for `impromptu_core::emit` (`EmitRouter`, `SchemeRouter<Func>`,
//! `Context::{emit, emit_delayed, fork, emit_handler, on_emit}`, fanout, depth cap, cancel-on-drop).

use impromptu_core::emit::EmitStatus;
use impromptu_core::{lock_or_recover, state_get, Context, Event, Func, Output};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[tokio::test]
async fn self_emit_scheme_fanout_state_forwarding_and_missing_scheme() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String, Value, i32, u64, Option<Value>)>::new()));
    let seen_http = Arc::clone(&seen);
    let seen_unix = Arc::clone(&seen);
    let self_seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sc = Arc::clone(&self_seen);

    let mut ctx = Context::new();
    ctx.enable_memory_state();
    ctx.memory_put("route_key", json!("live"));
    ctx.seq = 7;

    ctx.on_emit("HTTP", move |inp, state| {
        let seen_http = Arc::clone(&seen_http);
        async move {
            let sv = state_get(&state, "route_key").await?;
            lock_or_recover(&seen_http).push((
                inp.name,
                inp.event.kind,
                inp.event.payload,
                inp.event.priority,
                inp.seq,
                sv,
            ));
            Ok(Output::default())
        }
    });
    ctx.emit_handler(
        "unix",
        Func::on("emit.unix", std::iter::empty::<&str>(), move |inp, state| {
            let seen_unix = Arc::clone(&seen_unix);
            async move {
                let sv = state_get(&state, "route_key").await?;
                lock_or_recover(&seen_unix).push((
                    inp.name,
                    inp.event.kind,
                    inp.event.payload,
                    inp.event.priority,
                    inp.seq,
                    sv,
                ));
                Ok(Output::default())
            }
        }),
    );
    ctx.on("local", ["notify"], move |inp, _| {
        let sc = Arc::clone(&sc);
        async move {
            lock_or_recover(&sc).push(inp.event.payload);
            Ok(Output::default())
        }
    });

    let q = impromptu_core::EventQueue::default();
    ctx.emit_router().attach(q.clone(), ctx.cancel.child_token());
    ctx.event_queue = Some(q);

    // Missing scheme returns clean error.
    let err = ctx
        .emit(Event::new("notify", json!({})), Some(&["grpc://missing"]))
        .await
        .unwrap_err();
    assert!(err.contains("grpc"), "unexpected: {err}");

    // Fanout across self + http + unix (case-insensitive scheme + priority + state preserved).
    let targets = ["self", "http://example.test/hook", "unix:///tmp/imp.sock"];
    let receipts = ctx
        .emit(Event::new("notify", json!({"n": 1})).with_priority(-2), Some(&targets))
        .await
        .unwrap();
    assert_eq!(receipts.len(), 3);
    assert_eq!(receipts[0].status, EmitStatus::Queued);
    assert_eq!(receipts[1].status, EmitStatus::Sent);
    assert_eq!(receipts[2].status, EmitStatus::Sent);

    let log = lock_or_recover(&seen).clone();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].0, "http://example.test/hook");
    assert_eq!(log[0].1, "notify");
    assert_eq!(log[0].3, -2);
    assert_eq!(log[0].4, 7);
    assert_eq!(log[0].5, Some(json!("live")));
    assert_eq!(log[1].0, "unix:///tmp/imp.sock");

    ctx.source(|q, _| async move {
        q.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.unwrap();
    assert_eq!(*lock_or_recover(&self_seen), vec![json!({"n": 1})]);
}

#[tokio::test]
async fn delayed_emit_cancel_on_drop_fork_isolation_and_recursion_cap() {
    let mut ctx = Context::new();
    let q = impromptu_core::EventQueue::default();
    ctx.emit_router().attach(q.clone(), ctx.cancel.child_token());
    ctx.event_queue = Some(q);
    let r = ctx
        .emit_delayed(Event::new("tick", json!(1)), None, Duration::from_millis(15))
        .await
        .unwrap();
    assert_eq!(r[0].status, EmitStatus::Scheduled);

    let hits = Arc::new(Mutex::new(Vec::<Value>::new()));
    let hc = Arc::clone(&hits);
    ctx.on("h", ["tick"], move |inp, _| {
        let hc = Arc::clone(&hc);
        async move {
            lock_or_recover(&hc).push(inp.event.payload);
            Ok(Output::default().with_emit(Event::new("shutdown", Value::Null)))
        }
    });
    ctx.source(|_, stop| async move {
        stop.cancelled().await;
    });
    ctx.run().await.unwrap();
    assert_eq!(*lock_or_recover(&hits), vec![json!(1)]);

    // Fork gets an independent queue & detached depth while sharing registered scheme handlers.
    let mut parent = Context::new();
    parent.on_emit("mem", |_, _| async { Ok(Output::default()) });
    let child = parent.fork();
    let cr = child.emit(Event::new("x", json!({})), Some(&["mem://ok"])).await.unwrap();
    assert_eq!(cr[0].status, EmitStatus::Sent);

    // Self-emit loop guard fires cleanly above `max_depth`, and `reset_depth` restores quota.
    let sq = impromptu_core::EventQueue::default();
    parent.emit_router().attach(sq, parent.cancel.child_token());
    parent.emit_router().set_max_depth(2);
    parent.emit(Event::new("r", json!(1)), Some(&["self"])).await.unwrap();
    parent.emit(Event::new("r", json!(2)), Some(&["self"])).await.unwrap();
    let err = parent.emit(Event::new("r", json!(3)), Some(&["self"])).await.unwrap_err();
    assert!(err.contains("max_event_depth"), "unexpected: {err}");
    parent.emit_router().reset_depth();
    parent.emit(Event::new("r", json!(4)), Some(&["self"])).await.unwrap();
}
