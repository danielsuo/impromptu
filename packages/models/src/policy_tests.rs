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
    match park_out.extensions.get::<StepDecision>().as_deref() {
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
    let oop_err: impromptu_core::plugin::EventHandleResult = serde_json::from_value(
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
    assert_eq!(reloaded.active_groups, vec!["models".to_string()]);

    let oop_off: impromptu_core::plugin::EventHandleResult = serde_json::from_value(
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
    assert_eq!(
        out.extensions.get::<StepDecision>().as_deref(),
        Some(&StepDecision::Retry { after_ms: Some(4_000) })
    );
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(250),
        "handler must never block sleeping in-place"
    );
}

#[test]
fn sync_shared_quota_mark_and_clear_tag_quota_state_only_on_quota_keys() {
    let store = impromptu_store::in_memory_store().with_plugin_actor("agent:oop-w1");
    let now_ms = 1_800_000_000_000_u64;
    let mark = QuotaMark {
        model: "acme/sync-m".into(),
        status: Some(429),
        error_kind: Some("rate_limit".into()),
        marked_at_ms: now_ms,
        until_ms: now_ms + 30_000,
        cooldown_ms: 30_000,
        retry_after_ms: None,
        strikes: 1,
    };
    write_shared_quota_mark_sync(&store, &mark).unwrap();
    let mark_id =
        impromptu_store::format_state_node_id("agent:oop-w1", &quota_mark_key("acme/sync-m"))
            .unwrap();
    let mark_node = store.node_get(&mark_id).unwrap().expect("sync mark written");
    assert!(mark_node.has_tag("state") && mark_node.has_tag(TAG_QUOTA_STATE));

    clear_shared_quota_mark_sync(&store, "acme/sync-m", now_ms + 500).unwrap();
    assert!(store.node_get(&mark_id).unwrap().is_none(), "sync clear must delete mark");
    let clr_id =
        impromptu_store::format_state_node_id("agent:oop-w1", &quota_cleared_key("acme/sync-m"))
            .unwrap();
    let clr_node = store.node_get(&clr_id).unwrap().expect("sync clear written");
    assert!(clr_node.has_tag("state") && clr_node.has_tag(TAG_QUOTA_STATE));

    // Non-quota state keys committed through `commit_delegated_state_patch_sync` keep `["state"]`.
    let mut non_quota = BTreeMap::new();
    non_quota.insert("model_hint".into(), Some(json!({ "model": "echo" })));
    commit_delegated_state_patch_sync(&store, "agent:oop-w1", non_quota).unwrap();
    let hint_id =
        impromptu_store::format_state_node_id("agent:oop-w1", "model_hint").unwrap();
    let hint_node = store.node_get(&hint_id).unwrap().expect("model_hint written");
    assert_eq!(hint_node.tags, vec!["state".to_string()]);
}

#[tokio::test]
async fn resolve_ctx_store_target_prefers_attached_backend_and_spawn_id() {
    let parent_store = impromptu_store::in_memory_store().with_plugin_actor("agent:lead");
    let parent_backend = parent_store.as_hooked_backend();
    let child_store = impromptu_store::in_memory_store();
    let child_backend = child_store.as_hooked_backend();

    // 1. `AttachedBackend` wins over `fallback_store` and works with `fallback_store = None`.
    let mut att_ctx = Context::new();
    att_ctx.extensions.insert(
        AttachedBackend::new("child", Arc::clone(&child_backend), true)
            .with_principal(Some("child-att".into())),
    );
    let (resolved_b, resolved_p) =
        resolve_ctx_store_target(Some(&att_ctx), Some(&parent_backend), Some("agent:lead"))
            .expect("attached backend");
    assert!(std::ptr::addr_eq(Arc::as_ptr(&resolved_b), Arc::as_ptr(&child_backend)));
    assert_eq!(resolved_p, "agent:child-att");
    let (_, resolved_no_fb) =
        resolve_ctx_store_target(Some(&att_ctx), None, None).expect("attached without fallback");
    assert_eq!(resolved_no_fb, "agent:child-att");

    // 2. Explicit caller on `AttachedBackend.backend` beats `att.principal`.
    let bound_child = impromptu_store::in_memory_store()
        .with_plugin_actor("agent:child-hmac")
        .as_hooked_backend();
    let mut bound_ctx = Context::new();
    bound_ctx.extensions.insert(
        AttachedBackend::new("child", bound_child, true)
            .with_principal(Some("agent:other".into())),
    );
    let (_, bound_p) = resolve_ctx_store_target(Some(&bound_ctx), None, None).unwrap();
    assert_eq!(bound_p, "agent:child-hmac");

    // 3. Without `AttachedBackend`, `trusted["spawn_id"]` overrides even a bound parent store so
    //    forked child writes never overwrite the parent's `model_hint`.
    commit_delegated_state_patch_sync(
        &parent_store,
        "agent:lead",
        [("model_hint".into(), Some(json!({ "model": "parent-m" })))].into(),
    )
    .unwrap();
    let mut spawn_ctx = Context::new();
    TrustedConfig::set_on(&mut spawn_ctx, "spawn_id", json!("child-1"));
    let (spawn_b, spawn_p) =
        resolve_ctx_store_target(Some(&spawn_ctx), Some(&parent_backend), Some("agent:lead"))
            .expect("spawn_id target");
    assert_eq!(spawn_p, "agent:child-1");
    delegated_state_put_fn(&spawn_b, &spawn_p)(
        [("model_hint".into(), Some(json!({ "model": "child-m" })))].into(),
    )
    .await
    .unwrap();
    let parent_sf = scoped_backend_state_fn(&parent_backend, "agent:lead");
    let child_sf = scoped_backend_state_fn(&parent_backend, "agent:child-1");
    assert_eq!(parent_sf("model_hint".into()).await.unwrap(), Some(json!({ "model": "parent-m" })));
    assert_eq!(child_sf("model_hint".into()).await.unwrap(), Some(json!({ "model": "child-m" })));

    // 4. `scoped_backend_state_fn` serves `nodes?tag=quota_state` without returning plain `state`.
    write_shared_quota_mark_sync(
        &parent_store,
        &QuotaMark {
            model: "acme/q".into(),
            status: Some(429),
            error_kind: Some("rate_limit".into()),
            marked_at_ms: 1_000,
            until_ms: 2_000,
            cooldown_ms: 1_000,
            retry_after_ms: None,
            strikes: 1,
        },
    )
    .unwrap();
    let raw_nodes = child_sf(NODES_QUOTA_STATE_QUERY.into()).await.unwrap().expect("nodes json");
    let nodes: Vec<Node> = serde_json::from_value(raw_nodes).unwrap();
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].has_tag(TAG_QUOTA_STATE));

    // 5. `trusted["principal"]` applies on unbound fallback, but loses to `explicit_caller()`.
    let mut prin_ctx = Context::new();
    TrustedConfig::set_on(&mut prin_ctx, "principal", json!("worker-p"));
    let (_, unbound_p) =
        resolve_ctx_store_target(Some(&prin_ctx), Some(&child_backend), Some("agent:lead"))
            .unwrap();
    assert_eq!(unbound_p, "agent:worker-p");
    let (_, kept_bound_p) =
        resolve_ctx_store_target(Some(&prin_ctx), Some(&parent_backend), Some("agent:other"))
            .unwrap();
    assert_eq!(kept_bound_p, "agent:lead");
}
