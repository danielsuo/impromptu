//! Pure non-LLM unit & integration tests for `impromptu_core`:
//! zero-arg `Context::new()`, `Func` (`(Input, Option<StateFn>)`), `StatePutFn`,
//! dynamic `enable_memory_state()`, single `Output.state_patch` (write-before-emit),
//! `C0` atomic single-event state/emit/extension rollback, `ExtMergeFn`, `ForkHook`,
//! `Plugin` + transactional `Context::install` (`meta["plugin"]`), `RunDriver`,
//! priority/wildcard ordering, preemption/deadlines, and non-LLM event-loop execution.

use impromptu_core::{
    lock_or_recover, matches_event, state_get, state_get_typed, Context, Event, EventQueue,
    ForkHook, Func, Input, Output, Plugin, RefFut, RunDriver, StateFn, StatePutFn,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
struct Accum(Vec<String>);

#[derive(Debug, Clone, PartialEq)]
struct SessionTag(String);

struct TagForkHook;
impl ForkHook for TagForkHook {
    fn on_fork(&self, parent: &Context, child: &mut Context) {
        let base = parent
            .extensions
            .get::<SessionTag>()
            .map(|t| t.0.clone())
            .unwrap_or_else(|| "root".into());
        child.extensions.insert(SessionTag(format!("{base}:fork")));
    }
}

struct CounterPlugin {
    name: &'static str,
    fail: bool,
}

impl Plugin for CounterPlugin {
    fn name(&self) -> &str {
        self.name
    }
    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.enable_memory_state();
        ctx.extensions.insert(SessionTag(self.name.into()));
        ctx.on_fork(Arc::new(TagForkHook));
        ctx.func(
            Func::on("inc", ["counter.inc", "counter.add"], |inp, state| async move {
                let cur: i64 = state_get_typed(&state, "count").await?.unwrap_or(0);
                let delta = inp.event.payload.get("n").and_then(Value::as_i64).unwrap_or(1);
                let next = cur + delta;
                Ok(Output { value: json!(next), ..Default::default() }
                    .with_state_put("count", json!(next))
                    .with_emit(Event::new("counter.changed", json!({"count": next}))))
            })
            .with_meta(json!({"emits": ["counter.changed"], "state_keys": ["count"]})),
        );
        ctx.func(
            Func::on("explicit_owner", ["noop"], |_, _| async { Ok(Output::default()) })
                .with_meta(json!({"plugin": "custom-owner"})),
        );
        ctx.source(|_, _| async {});
        if self.fail {
            return Err("simulated plugin failure".into());
        }
        Ok(())
    }
}

#[tokio::test]
async fn zero_arg_context_stateless_by_default_and_dynamic_memory_state() {
    let seen_none = Arc::new(Mutex::new(Vec::<bool>::new()));
    let s1 = Arc::clone(&seen_none);

    let mut ctx = Context::new();
    assert!(!ctx.has_state());
    assert!(ctx.state_fn().is_none());

    ctx.on("probe", ["ping"], move |_, state| {
        let s1 = Arc::clone(&s1);
        async move {
            lock_or_recover(&s1).push(state.is_some());
            let v = state_get(&state, "k").await?;
            Ok(Output { value: v.unwrap_or(Value::Null), ..Default::default() })
        }
    });
    ctx.source(|q, _| async move {
        q.push(Event::new("ping", json!({})));
        q.push(Event::new("shutdown", Value::Null));
    });
    ctx.run().await.expect("stateless run");
    assert_eq!(*lock_or_recover(&seen_none), vec![false]);

    // Enabling memory state dynamically supplies `Some(StateFn)` and supports upsert + delete.
    ctx.enable_memory_state();
    assert!(ctx.has_state());
    ctx.on("writer", ["put", "del"], |inp, _| async move {
        if inp.event.kind == "put" {
            Ok(Output::default().with_state_put("k", inp.event.payload))
        } else {
            Ok(Output::default().with_state_delete("k"))
        }
    });
    let q = EventQueue::default();
    let stop = ctx.cancel.child_token();
    ctx.dispatch_event(Event::new("put", json!("hello")), 1, &q, &stop).await.unwrap();
    let out = ctx.dispatch_event(Event::new("ping", json!({})), 2, &q, &stop).await.unwrap();
    assert_eq!(out.value, json!("hello"));
    assert_eq!(lock_or_recover(&seen_none).last(), Some(&true));

    ctx.dispatch_event(Event::new("del", json!({})), 3, &q, &stop).await.unwrap();
    let out2 = ctx.dispatch_event(Event::new("ping", json!({})), 4, &q, &stop).await.unwrap();
    assert_eq!(out2.value, Value::Null);
}

#[tokio::test]
async fn c0_atomic_overlay_read_your_writes_tombstone_and_full_rollback_on_deny() {
    let commits = Arc::new(Mutex::new(BTreeMap::<String, Value>::from([
        ("existing".into(), json!("v0")),
        ("doomed".into(), json!("bye")),
    ])));
    let put_calls = Arc::new(AtomicUsize::new(0));

    let c_get = Arc::clone(&commits);
    let get: StateFn = Arc::new(move |key: String| {
        let v = lock_or_recover(&c_get).get(&key).cloned();
        Box::pin(async move { Ok(v) })
    });
    let c_put = Arc::clone(&commits);
    let pc = Arc::clone(&put_calls);
    let put: StatePutFn = Arc::new(move |patch: BTreeMap<String, Option<Value>>| {
        pc.fetch_add(1, Ordering::SeqCst);
        let mut g = lock_or_recover(&c_put);
        for (k, v) in patch {
            match v {
                Some(val) => drop(g.insert(k, val)),
                None => drop(g.remove(&k)),
            }
        }
        Box::pin(async { Ok(()) })
    });

    let mut ctx = Context::new();
    ctx.set_state_io(get, put);
    ctx.register_ext_merger::<Accum>(|a, b| {
        let mut v = a.0.clone();
        v.extend(b.0.iter().cloned());
        Accum(v)
    });

    // Handler 1 (priority -10): upserts `fresh`, updates `existing`, deletes `doomed`, emits, sets ext.
    ctx.func(
        Func::on("step1", ["tx"], |_, _| async move {
            let mut out = Output::default()
                .with_state_put("fresh", json!(42))
                .with_state_put("existing", json!("v1"))
                .with_state_delete("doomed")
                .with_emit(Event::new("tx.side_effect", json!({"from": "step1"})));
            out.extensions.insert(Accum(vec!["step1".into()]));
            Ok(out)
        })
        .with_priority(-10),
    );

    // Handler 2 (priority 0): verifies in-flight overlay visibility (upsert + update + None tombstone)
    // while underlying store is still untouched, then conditionally denies.
    let c_mid = Arc::clone(&commits);
    ctx.func(
        Func::on("step2", ["tx"], move |inp, state| {
            let c_mid = Arc::clone(&c_mid);
            async move {
                assert_eq!(state_get(&state, "fresh").await?, Some(json!(42)));
                assert_eq!(state_get(&state, "existing").await?, Some(json!("v1")));
                assert_eq!(state_get(&state, "doomed").await?, None);
                // Backing store must NOT have been mutated yet!
                assert_eq!(lock_or_recover(&c_mid).get("existing"), Some(&json!("v0")));
                assert!(lock_or_recover(&c_mid).contains_key("doomed"));
                assert!(!lock_or_recover(&c_mid).contains_key("fresh"));
                // In-flight extension accumulator is visible on `inp.ctx()`.
                let seen_ext = inp.ctx().and_then(|c| c.extensions.get::<Accum>());
                assert_eq!(seen_ext.as_deref(), Some(&Accum(vec!["step1".into()])));

                if inp.event.payload["deny"] == true {
                    return Err("denied by guard".into());
                }
                let mut out = Output { value: json!("committed"), ..Default::default() }
                    .with_state_put("step2_key", json!(true))
                    .with_emit(Event::new("tx.side_effect", json!({"from": "step2"})));
                out.extensions.insert(Accum(vec!["step2".into()]));
                Ok(out)
            }
        })
        .with_priority(0),
    );

    let q = EventQueue::default();
    let stop = ctx.cancel.child_token();

    // 1. Denied dispatch: ZERO writes, ZERO emits, ZERO extension mutations.
    let err = ctx.dispatch_event(Event::new("tx", json!({"deny": true})), 1, &q, &stop).await;
    assert_eq!(err.unwrap_err(), ("step2".into(), "denied by guard".into()));
    assert_eq!(put_calls.load(Ordering::SeqCst), 0);
    assert!(!q.has_pending(|_| true));
    assert!(ctx.extensions.get::<Accum>().is_none());
    assert_eq!(lock_or_recover(&commits).get("existing"), Some(&json!("v0")));
    assert_eq!(lock_or_recover(&commits).get("doomed"), Some(&json!("bye")));
    assert!(!lock_or_recover(&commits).contains_key("fresh"));

    // 2. Allowed dispatch: single atomic `StatePutFn` commit, merged `Accum`, AND buffered emits flushed.
    let ok = ctx.dispatch_event(Event::new("tx", json!({"deny": false})), 2, &q, &stop).await.unwrap();
    assert_eq!(ok.value, json!("committed"));
    assert_eq!(put_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        ctx.extensions.get::<Accum>().as_deref(),
        Some(&Accum(vec!["step1".into(), "step2".into()]))
    );
    {
        let g = lock_or_recover(&commits);
        assert_eq!(g.get("fresh"), Some(&json!(42)));
        assert_eq!(g.get("existing"), Some(&json!("v1")));
        assert_eq!(g.get("step2_key"), Some(&json!(true)));
        assert!(!g.contains_key("doomed"));
    }
    let e1 = q.try_pop().expect("first emit");
    let e2 = q.try_pop().expect("second emit");
    assert_eq!(e1.payload["from"], "step1");
    assert_eq!(e2.payload["from"], "step2");
    assert!(!q.has_pending(|_| true));
}

#[tokio::test]
async fn write_before_emit_failure_in_state_put_suppresses_emits() {
    let get: StateFn = Arc::new(|_| Box::pin(async { Ok(None) }));
    let put: StatePutFn = Arc::new(|_| Box::pin(async { Err("disk full".into()) }));

    let mut ctx = Context::new();
    ctx.set_state_io(get, put);
    ctx.on("writer", ["save"], |_, _| async {
        Ok(Output::default()
            .with_state_put("k", json!(1))
            .with_emit(Event::new("saved", json!({}))))
    });

    let q = EventQueue::default();
    let stop = ctx.cancel.child_token();
    let err = ctx.dispatch_event(Event::new("save", json!({})), 1, &q, &stop).await.unwrap_err();
    assert_eq!(err.1, "disk full");
    assert!(!q.has_pending(|_| true), "emitted events must never escape when state_patch commit fails");
}

#[tokio::test]
async fn plugin_install_stamps_meta_transactional_rollback_and_fork_hooks() {
    let mut ctx = Context::new();
    ctx.func(Func::on("preexisting", ["pre"], |_, _| async { Ok(Output::default()) }));

    // Failed install rolls back funcs, sources, fork hooks, extensions, and memory_state.
    let err = ctx.install(&CounterPlugin { name: "broken", fail: true }).err().unwrap();
    assert_eq!(err, "simulated plugin failure");
    assert_eq!(ctx.funcs.len(), 1);
    assert!(ctx.funcs[0].meta.get("plugin").is_none());
    assert!(!ctx.has_state());
    assert!(ctx.extensions.get::<SessionTag>().is_none());
    assert!(ctx.installed_plugins().is_empty());

    // Successful install stamps `meta["plugin"]` on newly added funcs without clobbering preexisting
    // or explicitly stamped funcs, and drives multi-event OR + chained emits end-to-end.
    ctx.install(&CounterPlugin { name: "counter", fail: false }).unwrap();
    assert_eq!(ctx.installed_plugins(), &["counter".to_string()]);
    assert!(ctx.funcs.iter().find(|f| f.name == "preexisting").unwrap().meta.get("plugin").is_none());
    let inc = ctx.funcs.iter().find(|f| f.name == "inc").unwrap();
    assert_eq!(inc.meta["plugin"], json!("counter"));
    assert_eq!(inc.meta["emits"], json!(["counter.changed"]));
    assert_eq!(inc.meta["state_keys"], json!(["count"]));
    let explicit = ctx.funcs.iter().find(|f| f.name == "explicit_owner").unwrap();
    assert_eq!(explicit.meta["plugin"], json!("custom-owner"));

    // `ForkHook` runs on `fork()` without requiring any LLM/turn dependency.
    let child = ctx.fork();
    assert_eq!(ctx.extensions.get::<SessionTag>().as_deref(), Some(&SessionTag("counter".into())));
    assert_eq!(
        child.extensions.get::<SessionTag>().as_deref(),
        Some(&SessionTag("counter:fork".into()))
    );

    // Multi-event OR dispatch + chained `counter.changed` observation via default non-LLM `run()`.
    let observed = Arc::new(Mutex::new(Vec::<i64>::new()));
    let obs = Arc::clone(&observed);
    ctx.on("watch", ["counter.changed"], move |inp, state| {
        let obs = Arc::clone(&obs);
        async move {
            let from_ev = inp.event.payload["count"].as_i64().unwrap();
            let from_st: i64 = state_get_typed(&state, "count").await?.unwrap();
            assert!(from_st >= from_ev);
            lock_or_recover(&obs).push(from_ev);
            Ok(Output::default())
        }
    });
    ctx.source(|q, _| async move {
        q.push(Event::new("counter.inc", json!({})));
        q.push(Event::new("counter.add", json!({"n": 4})));
    });
    ctx.run().await.expect("counter loop");
    assert_eq!(*lock_or_recover(&observed), vec![1, 5]);
}

#[tokio::test]
async fn priority_ordering_wildcards_trace_isolation_run_driver_and_deadline() {
    assert!(matches_event(&["*".into()], "foo.bar"));
    assert!(!matches_event(&["*".into()], "trace.callback"));
    assert!(matches_event(&["trace.*".into()], "trace.callback"));
    assert!(matches_event(&["store.*".into()], "store.commit.before"));
    assert!(!matches_event(&["store.*".into()], "store_other"));

    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut ctx = Context::new();
    for (name, prio, pat) in [("late", 10, "*"), ("first", -5, "job.*"), ("mid_a", 0, "job.run"), ("mid_b", 0, "job.*")] {
        let o = Arc::clone(&order);
        ctx.func(
            Func::on(name, [pat], move |inp, _| {
                let o = Arc::clone(&o);
                async move {
                    lock_or_recover(&o).push(inp.name);
                    Ok(Output::default())
                }
            })
            .with_priority(prio),
        );
    }
    let traces = Arc::new(AtomicUsize::new(0));
    let tc = Arc::clone(&traces);
    ctx.on("tap", ["trace.callback"], move |_, _| {
        let tc = Arc::clone(&tc);
        async move {
            tc.fetch_add(1, Ordering::SeqCst);
            Err("trace errors are isolated".into())
        }
    });
    let q = EventQueue::default();
    let stop = ctx.cancel.child_token();
    ctx.dispatch_event(Event::new("job.run", json!({})), 1, &q, &stop).await.unwrap();
    assert_eq!(*lock_or_recover(&order), vec!["first", "mid_a", "mid_b", "late"]);
    assert_eq!(traces.load(Ordering::SeqCst), 4);

    // Custom non-LLM `RunDriver` plugs straight into `ctx.run()`.
    struct CustomDriver;
    impl RunDriver for CustomDriver {
        fn run<'a>(&'a self, _ctx: &'a mut Context, _q: &'a EventQueue) -> RefFut<'a, Result<Output, String>> {
            Box::pin(async { Ok(Output::text("custom-driver-ok")) })
        }
    }
    let mut driven = Context::new();
    driven.set_run_driver(Arc::new(CustomDriver));
    assert_eq!(driven.run().await.unwrap().as_text(), Some("custom-driver-ok"));

    // Deadline preemption halts a long-running source cleanly.
    let mut timed = Context::new();
    timed.deadline = Some(std::time::Instant::now() + Duration::from_millis(25));
    timed.source(|_, stop| async move {
        stop.cancelled().await;
    });
    let err = timed.run().await.unwrap_err();
    assert!(err.contains("deadline"), "unexpected error: {err}");
}

#[tokio::test]
async fn event_queue_priority_and_max_event_depth() {
    let q = EventQueue::default();
    // `EventQueue` orders higher `Event::priority` first, with FIFO tie-breaking.
    q.push(Event::new("low", json!(1)).with_priority(-5));
    q.push(Event::new("high", json!(2)).with_priority(5));
    q.push(Event::new("high2", json!(3)).with_priority(5));
    assert_eq!(q.try_pop().unwrap().kind, "high");
    assert_eq!(q.try_pop().unwrap().kind, "high2");
    assert_eq!(q.try_pop().unwrap().kind, "low");

    let mut ctx = Context::new();
    ctx.max_event_depth = 3;
    ctx.on("ping_pong", ["loop"], |_, _| async {
        Ok(Output::default().with_emit(Event::new("loop", json!({}))))
    });
    ctx.source(|q, _| async move {
        q.push(Event::new("loop", json!({})));
    });
    let err = ctx.run().await.unwrap_err();
    assert!(err.contains("max_event_depth"), "unexpected error: {err}");
    let _ = Input::default();
}

#[tokio::test]
async fn event_queue_handles_i32_min_and_max_priorities_in_fifo_order() {
    let q = EventQueue::default();
    for (kind, prio) in [
        ("min_a", i32::MIN),
        ("neg", -1),
        ("zero_a", 0),
        ("pos", 1),
        ("max_a", i32::MAX),
        ("min_b", i32::MIN),
        ("zero_b", 0),
        ("max_b", i32::MAX),
    ] {
        q.push(Event::new(kind, json!({})).with_priority(prio));
    }
    let popped: Vec<String> = std::iter::from_fn(|| q.try_pop().map(|e| e.kind)).collect();
    assert_eq!(
        popped,
        vec!["max_a", "max_b", "pos", "zero_a", "zero_b", "neg", "min_a", "min_b"]
    );
}

#[tokio::test]
async fn external_state_io_c0_overlay_visible_via_ctx_state_fn_and_rolls_back() {
    let backing = Arc::new(Mutex::new(BTreeMap::from([
        ("k".to_string(), json!("base")),
        ("gone".to_string(), json!("present")),
    ])));
    let r = Arc::clone(&backing);
    let get: StateFn = Arc::new(move |k| {
        let v = r.lock().unwrap().get(&k).cloned();
        Box::pin(async move { Ok(v) })
    });
    let w = Arc::clone(&backing);
    let put: StatePutFn = Arc::new(move |patch| {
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

    let mut ctx = Context::new();
    ctx.set_state_io(get, put);
    let emit_seen = Arc::new(Mutex::new(Value::Null));
    let es = Arc::clone(&emit_seen);
    ctx.on_emit("inspect", move |inp, st| {
        let es = Arc::clone(&es);
        async move {
            let st = st.expect("emit handler receives state_fn");
            let c_st = inp.ctx().unwrap().state_fn().unwrap();
            *es.lock().unwrap() = json!({
                "k": st("k".into()).await.unwrap(),
                "gone": st("gone".into()).await.unwrap(),
                "ctx_k": c_st("k".into()).await.unwrap(),
                "ctx_gone": c_st("gone".into()).await.unwrap(),
            });
            Ok(Output::default())
        }
    });
    ctx.on("writer", ["tx"], |_, _| async {
        Ok(Output::default()
            .with_state_put("k", json!("staged"))
            .with_state_delete("gone"))
    });
    let observed = Arc::new(Mutex::new(Value::Null));
    let obs = Arc::clone(&observed);
    ctx.on("reader_then_abort", ["tx"], move |inp, st| {
        let obs = Arc::clone(&obs);
        async move {
            let direct = st.as_ref().unwrap();
            let c = inp.ctx().expect("ctx attached");
            let via_ctx = c.state_fn().expect("ctx.state_fn present");
            c.emit(Event::new("inspect", json!({})), Some(&["inspect"]))
                .await?;
            *obs.lock().unwrap() = json!({
                "direct_k": direct("k".into()).await.unwrap(),
                "direct_gone": direct("gone".into()).await.unwrap(),
                "ctx_k": via_ctx("k".into()).await.unwrap(),
                "ctx_gone": via_ctx("gone".into()).await.unwrap(),
            });
            if inp.payload()["abort"].as_bool() == Some(true) {
                return Err("abort C0".into());
            }
            Ok(Output::default())
        }
    });

    let (q, stop) = (EventQueue::default(), ctx.cancel.clone());
    let err = ctx
        .dispatch_event(Event::new("tx", json!({ "abort": true })), 1, &q, &stop)
        .await
        .unwrap_err();
    assert!(err.1.contains("abort C0"), "{err:?}");
    assert_eq!(
        *observed.lock().unwrap(),
        json!({
            "direct_k": "staged",
            "direct_gone": null,
            "ctx_k": "staged",
            "ctx_gone": null,
        })
    );
    assert_eq!(
        *emit_seen.lock().unwrap(),
        json!({
            "k": "staged",
            "gone": null,
            "ctx_k": "staged",
            "ctx_gone": null,
        })
    );
    // Backing store untouched after rollback, and ctx.state_fn() outside C0 sees base values.
    assert_eq!(backing.lock().unwrap().get("k"), Some(&json!("base")));
    assert_eq!(backing.lock().unwrap().get("gone"), Some(&json!("present")));
    assert_eq!(ctx.state_fn().unwrap()("k".into()).await, Ok(Some(json!("base"))));
    assert_eq!(
        ctx.state_fn().unwrap()("gone".into()).await,
        Ok(Some(json!("present")))
    );

    // Successful dispatch flushes staged upsert + delete to backing store.
    ctx.dispatch_event(Event::new("tx", json!({ "abort": false })), 2, &q, &stop)
        .await
        .unwrap();
    assert_eq!(backing.lock().unwrap().get("k"), Some(&json!("staged")));
    assert_eq!(backing.lock().unwrap().get("gone"), None);
}

#[tokio::test]
async fn max_event_depth_zero_is_unlimited_and_resyncs_across_runs_for_ctx_emit() {
    let mut base = Context::new();
    base.max_event_depth = 0; // unlimited: must exceed default EmitRouter limit (16).
    let reached = Arc::new(Mutex::new(0u64));
    let reached_h = Arc::clone(&reached);
    let last_err = Arc::new(Mutex::new(None::<String>));
    let last_err_h = Arc::clone(&last_err);
    base.on("recurse_h", ["recurse"], move |inp, _| {
        let reached_h = Arc::clone(&reached_h);
        async move {
            let n = inp.payload().as_u64().unwrap_or(0);
            if n == 0 {
                *reached_h.lock().unwrap() += 1;
            } else {
                inp.ctx()
                    .unwrap()
                    .emit(Event::new("recurse", json!(n - 1)), None)
                    .await?;
            }
            Ok(Output::default())
        }
    });
    base.on("capture_err", ["trace.func_error"], move |inp, _| {
        let last_err_h = Arc::clone(&last_err_h);
        async move {
            *last_err_h.lock().unwrap() = inp.payload()["error"].as_str().map(str::to_string);
            Ok(Output::default())
        }
    });

    // Run 1: unlimited (`max_event_depth = 0`) handles 24 chained `ctx.emit` hops (> default 16).
    let mut r1 = base.clone();
    r1.source(|q, _| async move {
        q.push(Event::new("recurse", json!(24)));
    });
    r1.run().await.unwrap();
    assert_eq!(*last_err.lock().unwrap(), None);
    assert_eq!(*reached.lock().unwrap(), 1);

    // Run 2: tightening `max_event_depth = 2` on the same shared EmitRouter rejects depth > 2.
    let mut r2 = base.clone();
    r2.max_event_depth = 2;
    r2.source(|q, _| async move {
        q.push(Event::new("recurse", json!(5)));
    });
    r2.run().await.unwrap();
    let err2 = last_err.lock().unwrap().take().expect("expected depth error");
    assert!(err2.contains("depth"), "unexpected error: {err2}");
    assert_eq!(*reached.lock().unwrap(), 1);

    // Run 3: restoring `max_event_depth = 0` lifts the bound back to unlimited.
    let mut r3 = base.clone();
    r3.max_event_depth = 0;
    r3.source(|q, _| async move {
        q.push(Event::new("recurse", json!(20)));
    });
    r3.run().await.unwrap();
    assert_eq!(*last_err.lock().unwrap(), None);
    assert_eq!(*reached.lock().unwrap(), 2);

    // Run 4: explicit `emit_router().set_max_depth(3)` overrides `max_event_depth = 0`.
    base.emit_router().set_max_depth(3);
    let mut r4 = base.clone();
    r4.max_event_depth = 0;
    r4.source(|q, _| async move {
        q.push(Event::new("recurse", json!(5)));
    });
    r4.run().await.unwrap();
    let err4 = last_err.lock().unwrap().take().expect("expected explicit router depth error");
    assert!(err4.contains("depth"), "unexpected error: {err4}");
    assert_eq!(*reached.lock().unwrap(), 2);
}
