use super::*;
use impromptu_core::{Event, Input, StateFn};
use impromptu_core::plugin::{
    ConfigReloadParams,
    ConfigReloadResult,
    EventParams,
    GroupConfigEntry,
    HelloParams,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn quota_guard_inproc_and_oop_multi_group_matrix() {
    // 1. In-proc default-on `QuotaGuard`: records 429 cooldown in `state["quota.mark.<m>"]`,
    //    emits `trace.quota_cooldown`, vetoes cooled model on `model.call` (or fails over to
    //    healthy candidate), and tracks token budget in `state["quota.budget"]` emitting
    //    `trace.quota_warning`.
    let mem: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let mem_r = Arc::clone(&mem);
    let sf: StateFn = Arc::new(move |k: String| {
        let v = mem_r.lock().unwrap().get(&k).cloned();
        Box::pin(async move { Ok(v) })
    });
    let apply = |out: &Output| {
        let mut g = mem.lock().unwrap();
        for (k, v) in &out.state_patch {
            match v {
                Some(val) => {
                    g.insert(k.clone(), val.clone());
                }
                None => {
                    g.remove(k);
                }
            }
        }
    };

    let mut ctx = Context::new();
    let guard =
        QuotaGuard::default().with_max_total_tokens(100).with_cooldown_ms(30_000, 120_000);
    ctx.install(&guard).unwrap();
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.name == "quota_guard.policy")
        .expect("quota_guard registered");

    let err_out = func
        .invoke(
            Input::new(
                QUOTA_GUARD_NAME,
                Event::new(
                    "model.error",
                    json!({
                        "model": "gemini-test",
                        "status": 429,
                        "retry_after_ms": 15_000,
                        "error_kind": "rate_limit",
                        "error": "HTTP 429 quota exhausted",
                    }),
                ),
                1,
            ),
            Some(sf.clone()),
        )
        .await
        .expect("model.error handled");
    assert!(err_out.emit.iter().any(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN));
    assert!(err_out.state_patch.contains_key(&quota_mark_key("gemini-test")));
    apply(&err_out);

    // Next `model.call` for cooled `gemini-test` (single candidate) proactively returns
    // `StepDecision::Park` (non-fatal park awaiting `quota.cleared` / `model.swap`).
    let park_out = func
        .invoke(
            Input::new(
                QUOTA_GUARD_NAME,
                Event::new("model.call", json!({"model": "gemini-test"})),
                2,
            ),
            Some(sf.clone()),
        )
        .await
        .expect("proactive cooldown parks instead of fatal error");
    match park_out.decision() {
        Some(StepDecision::Park(p)) => {
            assert!(p.reason.contains("gemini-test"), "unexpected reason: {}", p.reason);
            assert!(p.wake_on.iter().any(|w| w == EVENT_QUOTA_CLEARED));
            assert!(p.wake_on.iter().any(|w| w == EVENT_MODEL_SWAP));
        }
        other => panic!("expected StepDecision::Park, got {other:?}"),
    }

    // Healthy model records usage in `quota.budget` and emits `trace.quota_warning` past threshold,
    // then vetoes once `max_total_tokens` is exhausted.
    let done_out = func
        .invoke(
            Input::new(
                QUOTA_GUARD_NAME,
                Event::new(
                    "model.done",
                    json!({"model": "gemini-alt", "usage": {"input_tokens": 80, "output_tokens": 30}}),
                ),
                3,
            ),
            Some(sf.clone()),
        )
        .await
        .unwrap();
    assert!(done_out.emit.iter().any(|e| e.kind == EVENT_TRACE_QUOTA_WARNING));
    assert!(done_out.state_patch.contains_key(STATE_QUOTA_BUDGET));
    apply(&done_out);
    assert!(
        func.invoke(
            Input::new(
                QUOTA_GUARD_NAME,
                Event::new("model.call", json!({"model": "gemini-alt"})),
                4,
            ),
            Some(sf.clone()),
        )
        .await
        .is_err(),
        "exhausted quota.budget must veto model.call"
    );

    // 2. Operator `[plugins.quota_guard] enabled = false` yields `Ok(None)` and leaves
    //    `Models` capability 100% functional without cooldown/budget enforcement.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_off = tmp.path().join("off.toml");
    std::fs::write(&cfg_off, "[plugins.quota_guard]\nenabled = false\n").unwrap();
    assert!(QuotaGuard::from_config_path(Some(&cfg_off)).unwrap().is_none());

    // 3. OOP `impromptu-models` builder (`oop_bin::build_plugin`): default-on activates
    //    `quota_guard`; live `config/reload` with `quota_guard.enabled = false` turns off
    //    policy enforcement while keeping `models` alive in the same process.
    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_io);
    let srv = tokio::spawn(async move {
        let _ = crate::oop_bin::build_models_plugin().serve_io(pr, pw).await;
    });
    let (hr, hw) = tokio::io::split(host_io);
    let peer = impromptu_core::rpc::RpcPeer::spawn(
        tokio::io::BufReader::new(hr),
        hw,
        impromptu_core::rpc::RpcRegistry::new(),
    );
    let to = Some(std::time::Duration::from_secs(5));
    peer.call(
        METHOD_PLUGIN_HELLO,
        serde_json::to_value(HelloParams {
            rpc_version: impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
            granted: vec![
                "models".into(),
                "events.blocking".into(),
                "events.observe".into(),
                "events.emit".into(),
            ],
            ..Default::default()
        })
        .unwrap(),
        to,
        None,
    )
    .await
    .expect("hello default-on");

    // Trigger 429 on `model.error` -> returns `trace.quota_cooldown` + `quota.mark.*` patch.
    let oop_err: impromptu_turn::plugin::EventHandleResult = serde_json::from_value(
        peer.call(
            METHOD_EVENT_HANDLE,
            serde_json::to_value(EventParams {
                kind: "model.error".into(),
                payload: json!({"model": "m1", "status": 429, "retry_after_ms": 20_000}),
                turn: 1,
                ..Default::default()
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .expect("oop model.error"),
    )
    .unwrap();
    assert!(oop_err.emit.iter().any(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN));

    // Live `config/reload` disabling `quota_guard` keeps `models` active and stops emitting
    // cooldown marks or vetoing `model.call`.
    let mut off_groups = BTreeMap::new();
    off_groups.insert(QUOTA_GUARD_NAME.into(), GroupConfigEntry::disabled());
    let reloaded: ConfigReloadResult = serde_json::from_value(
        peer.call(
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: off_groups,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .expect("live config/reload"),
    )
    .unwrap();
    assert!(reloaded.ok);
    assert_eq!(reloaded.active_groups, vec!["models".to_string(), "gemini".to_string()]);

    let oop_off: impromptu_turn::plugin::EventHandleResult = serde_json::from_value(
        peer.call(
            METHOD_EVENT_HANDLE,
            serde_json::to_value(EventParams {
                kind: "model.error".into(),
                payload: json!({"model": "m1", "status": 429, "retry_after_ms": 20_000}),
                turn: 2,
                ..Default::default()
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .expect("oop model.error with quota_guard disabled"),
    )
    .unwrap();
    assert!(oop_off.emit.is_empty());
    assert!(oop_off.state_patch.is_empty());

    drop(peer);
    srv.abort();
}

#[tokio::test]
async fn r1_p1_quota_guard_turn_retry_cooperation_zero_retry_cap_and_cancel() {
    let guard = QuotaGuard::default();

    // 1. Single-model transient 503 without `Retry-After`: records mark for `gemini/pro`
    //    (NOT `"default"`), allows bounded in-step `TurnRetry` attempt (`attempt = 1`),
    //    allows switching to an unrelated model `gemini/flash` even at `attempt = 0`,
    //    and clears the mark on `model.done` once retry succeeds.
    let mut marks = BTreeMap::new();
    let d_err = guard
        .evaluate(
            "model.error",
            &json!({"model": "gemini/pro", "status": 503, "attempt": 0}),
            QuotaBudget::default(),
            &marks,
            10_000,
        )
        .unwrap();
    let mk: QuotaMark = serde_json::from_value(
        d_err.state_patch[&quota_mark_key("gemini/pro")].clone().unwrap(),
    )
    .unwrap();
    marks.insert("gemini/pro".into(), mk);

    // In-step `TurnRetry` attempt (`attempt = 1`) proceeds without park/veto!
    let d_retry = guard
        .evaluate(
            "model.call",
            &json!({"model": "gemini/pro", "attempt": 1}),
            QuotaBudget::default(),
            &marks,
            10_100,
        )
        .expect("bounded in-step TurnRetry attempt 1 must not be vetoed by 60s default mark");
    assert!(d_retry.decision.is_none());

    // Different model `gemini/flash` at `attempt = 0` is never blocked by `gemini/pro`'s mark.
    let d_other = guard
        .evaluate(
            "model.call",
            &json!({"model": "gemini/flash", "attempt": 0}),
            QuotaBudget::default(),
            &marks,
            10_100,
        )
        .expect("switching models must not collide with gemini/pro cooldown mark");
    assert!(d_other.decision.is_none());

    // Next turn (`attempt = 0`) on still-cooled `gemini/pro` proactively parks until cooldown
    // expires or `quota.cleared` / `model.done` clears the mark.
    let d_park = guard
        .evaluate(
            "model.call",
            &json!({"model": "gemini/pro", "attempt": 0}),
            QuotaBudget::default(),
            &marks,
            10_200,
        )
        .unwrap();
    assert!(d_park.is_park());

    // Successful `attempt = 1` emits `model.done` with `"model": "gemini/pro"` and clears mark.
    let d_done = guard
        .evaluate(
            "model.done",
            &json!({"model": "gemini/pro", "attempt": 1}),
            QuotaBudget::default(),
            &marks,
            10_150,
        )
        .unwrap();
    assert_eq!(d_done.state_patch.get(&quota_mark_key("gemini/pro")), Some(&None));
    assert!(d_done.emit.iter().any(|e| e.kind == EVENT_QUOTA_CLEARED));

    // 2. Unattributed transient error (no `model`, no `candidates`, no `retry_after_ms`) does
    //    NOT synthesize a global 60s `"default"` lockout.
    let unattrib = guard
        .evaluate(
            "model.error",
            &json!({"status": 503, "attempt": 0}),
            QuotaBudget::default(),
            &BTreeMap::new(),
            20_000,
        )
        .unwrap();
    assert!(unattrib.state_patch.is_empty());

    // 3. `retry_after_ms == 0` is capped after a single retry (strike 1 -> Park instead of spin).
    let r0_first = guard
        .evaluate(
            "model.error",
            &json!({"model": "gemini/pro", "status": 429, "retry_after_ms": 0, "attempt": 0}),
            QuotaBudget::default(),
            &BTreeMap::new(),
            30_000,
        )
        .unwrap();
    assert_eq!(r0_first.decision, Some(StepDecision::Retry { after_ms: Some(0) }));
    let mut r0_marks = BTreeMap::new();
    r0_marks.insert(
        "gemini/pro".into(),
        serde_json::from_value(
            r0_first.state_patch[&quota_mark_key("gemini/pro")].clone().unwrap(),
        )
        .unwrap(),
    );
    let r0_second = guard
        .evaluate(
            "model.error",
            &json!({"model": "gemini/pro", "status": 429, "retry_after_ms": 0, "attempt": 1}),
            QuotaBudget::default(),
            &r0_marks,
            30_001,
        )
        .unwrap();
    assert!(
        r0_second.is_park(),
        "retry_after_ms == 0 must transition to StepDecision::Park past cap, got {:?}",
        r0_second.decision
    );

    // 4. Short `retry_after_ms` returns declarative `StepDecision::Retry { after_ms }` without
    //    blocking inside the handler (so Turn owns interruptible wake/cancel timing).
    let mut ctx = Context::new();
    ctx.install(&QuotaGuard::default()).unwrap();
    let func = ctx.funcs.iter().find(|f| f.name == "quota_guard.policy").unwrap().clone();
    let inp = Input::new(
        QUOTA_GUARD_NAME,
        Event::new(
            "model.error",
            json!({"model": "gemini/pro", "status": 429, "retry_after_ms": 4_000, "attempt": 0}),
        ),
        1,
    );
    let t0 = std::time::Instant::now();
    let out = func.invoke(inp, None).await.unwrap();
    assert_eq!(out.decision(), Some(StepDecision::Retry { after_ms: Some(4_000) }));
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(250),
        "handler must never block sleeping in-place"
    );
}
