use super::*;
use crate::models::list_active_models;
use crate::quota_io::query_quota_profiles_and_snapshots;
use crate::wire::{
    QuotaConstraint, QuotaPoolKind, QuotaProfile, RateAxisLimit, RateLimitSource,
};
use impromptu_core::agent::model::StepDecision;
use impromptu_core::agent::{Message, METHOD_MODEL_COMPLETE};
use impromptu_core::plugin::{
    HelloParams, HostContext, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::state::{
    CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
    StoreReadResult, StoreSubscription, TableSchema, TableSpec, STORE_PRINCIPAL,
};
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_store::{open_store_path, Store};
use tokio::io::BufReader;

fn decode_decision(res: &EventHandleResult) -> Option<StepDecision> {
    res.decision
        .as_ref()
        .map(|v| serde_json::from_value(v.clone()).expect("valid StepDecision JSON"))
}

async fn spawn_duplex_models_peer() -> (RpcPeer, tokio::task::JoinHandle<Result<(), String>>) {
    let (agent_read, plugin_write) = tokio::io::duplex(64 * 1024);
    let (plugin_read, agent_write) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move {
        build_models_plugin_with_host(Arc::new(DefaultPluginStoreHost))
            .serve_io(plugin_read, plugin_write)
            .await
    });
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, RpcRegistry::new());
    (peer, srv)
}

async fn send_hello(peer: &RpcPeer, host: HostContext, config: Value) {
    let params = HelloParams {
        rpc_version: 1,
        agent_id: "test".into(),
        config,
        host,
        ..Default::default()
    };
    peer.call(METHOD_PLUGIN_HELLO, serde_json::to_value(params).unwrap(), None, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn oop_models_handles_empty_models_alias_echo_and_exec_model() {
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("model.sh");
    std::fs::write(&script, "#!/bin/sh\nprintf '{\"text\":\"exec-ok\"}'\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
    }

    // 1) Configured [models].cmd: empty & "models" route to ExecModel.
    let cfg_path = tmp.path().join("exec.toml");
    std::fs::write(&cfg_path, format!("[models]\ncmd = \"/bin/sh {}\"\n", script.display()))
        .unwrap();
    let (peer, _srv) = spawn_duplex_models_peer().await;
    send_hello(
        &peer,
        HostContext { config_path: Some(cfg_path.clone()), ..Default::default() },
        Value::Null,
    )
    .await;
    for req_model in ["", "models"] {
        let res: ModelCompleteResult = peer
            .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: req_model.into(),
                    messages: vec![Message::user("ping")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                },
                None,
                None,
                |_| Ok(()),
            )
            .await
            .unwrap();
        assert_eq!(res.reply.text, "exec-ok", "model={req_model:?}");
    }

    // 2) Empty config (no [models]): "", "models", and "echo" all fall back to EchoModel.
    send_hello(&peer, HostContext::default(), Value::Null).await;
    for req_model in ["", "models", "echo"] {
        let res: ModelCompleteResult = peer
            .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
                METHOD_MODEL_COMPLETE,
                &ModelCompleteParams {
                    model: req_model.into(),
                    messages: vec![Message::user("hello-oop")],
                    tool_specs: Vec::new(),
                    stream: false,
                    effort: None,
                },
                None,
                None,
                |_| Ok(()),
            )
            .await
            .unwrap();
        assert_eq!(res.reply.text, "echo: hello-oop", "model={req_model:?}");
    }

    // 3) Configured non-echo [models].default without cmd returns clear invalid_config error
    //    for "" / "models", while explicit model = "echo" still succeeds.
    let http_cfg = tmp.path().join("unsupported.toml");
    std::fs::write(&http_cfg, "[models]\ndefault = \"dummy/m1\"\n").unwrap();
    send_hello(
        &peer,
        HostContext { config_path: Some(http_cfg), ..Default::default() },
        Value::Null,
    )
    .await;
    let echo_res: ModelCompleteResult = peer
        .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "echo".into(),
                messages: vec![Message::user("hi")],
                tool_specs: Vec::new(),
                stream: false,
                effort: None,
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .unwrap();
    assert_eq!(echo_res.reply.text, "echo: hi");
    let err = peer
        .stream_typed::<ModelCompleteParams, Value, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "".into(),
                messages: vec![Message::user("hi")],
                tool_specs: Vec::new(),
                stream: false,
                effort: None,
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("invalid model spec"));
}

#[tokio::test]
async fn oop_models_catalog_delta_refresh_and_rehello_store_target_switch() {
    use crate::wire::{CatalogDelta, CatalogHealthEvent, CatalogModelEntry};
    let tmp = tempfile::tempdir().unwrap();
    let db_a = tmp.path().join("a.db");
    let db_b = tmp.path().join("b.db");
    let (peer, _srv) = spawn_duplex_models_peer().await;

    send_hello(
        &peer,
        HostContext { store_target: Some(db_a.display().to_string()), ..Default::default() },
        Value::Null,
    )
    .await;

    // catalog.delta completion payload -> writes models, quota_profiles, quota_snapshots into db_a.
    let profile = QuotaProfile {
        bucket_key: "gemini:127.0.0.1:rpm-bucket".into(),
        provider: "gemini".into(),
        surface: "127.0.0.1".into(),
        bucket_id: "rpm-bucket".into(),
        display_name: "RPM Bucket".into(),
        pool_kind: QuotaPoolKind::default(),
        constraints: vec![QuotaConstraint::RateLimit {
            id: "rpm".into(),
            window_ms: 60_000,
            axes: vec![RateAxisLimit {
                unit: "rpm".into(),
                remaining: Some(75.0),
                limit: 100.0,
                reset_at_ms: None,
                burndown_multiplier: None,
            }],
            retry_after_ms: None,
            source: RateLimitSource::ResponseHeaders,
        }],
        errors_429_tracked: true,
        ..Default::default()
    };
    let delta = CatalogDelta {
        provider: "gemini".into(),
        discovered_at_ms: 1_700_000_000_000,
        models: vec![CatalogModelEntry {
            id: "gemini/gemini-2.5-flash".into(),
            bare_id: "gemini-2.5-flash".into(),
            display_name: "Gemini 2.5 Flash".into(),
            provider: "gemini".into(),
            tier: "paid".into(),
            surface: "127.0.0.1".into(),
            bucket_id: "rpm-bucket".into(),
            bucket_key: "gemini:127.0.0.1:rpm-bucket".into(),
            available: true,
            status: "live".into(),
            quota_pct: Some(75.0),
            ..Default::default()
        }],
        quota_profiles: vec![profile],
        health_events: vec![CatalogHealthEvent {
            model_id: "gemini/gemini-2.5-flash".into(),
            bare_model: "gemini-2.5-flash".into(),
            provider: "gemini".into(),
            surface: "127.0.0.1".into(),
            tier: "paid".into(),
            ts_ms: 1_700_000_000_000,
            http_status: 200,
            ..Default::default()
        }],
        ..Default::default()
    };
    let ev_delta = EventParams {
        kind: EVENT_CATALOG_DELTA.into(),
        payload: json!({
            "provider": "gemini",
            "target": "gemini/gemini-2.5-flash",
            "meta": { "_plugin_usage": delta }
        }),
        ..Default::default()
    };
    peer.call(METHOD_EVENT_HANDLE, serde_json::to_value(ev_delta).unwrap(), None, None)
        .await
        .unwrap();
    let store_a = open_store_path(&db_a).unwrap();
    let models_a = list_active_models(&store_a, 0).unwrap();
    assert!(models_a.iter().any(|m| m.record.id == "gemini/gemini-2.5-flash"));
    let profiles_a = query_quota_profiles_and_snapshots(&store_a, None, None, false, 0).unwrap().0;
    assert_eq!(profiles_a.len(), 1);
    let snaps_a = query_quota_profiles_and_snapshots(
        &store_a,
        None,
        Some(&profiles_a[0].bucket_key),
        true,
        10,
    )
    .unwrap()
    .1;
    assert_eq!(snaps_a.len(), 1);

    // Re-hello with new store_target db_b -> clears stale Store cache and writes into db_b!
    send_hello(
        &peer,
        HostContext { store_target: Some(db_b.display().to_string()), ..Default::default() },
        Value::Null,
    )
    .await;
    let ev_refresh = EventParams {
        kind: EVENT_MODELS_REFRESH.into(),
        payload: json!({
            "provider": "gemini",
            "payload": {
                "models": [
                    { "id": "gemini/gemini-2.5-pro", "display_name": "Gemini 2.5 Pro" }
                ]
            }
        }),
        ..Default::default()
    };
    peer.call(METHOD_EVENT_HANDLE, serde_json::to_value(ev_refresh).unwrap(), None, None)
        .await
        .unwrap();
    let store_b = open_store_path(&db_b).unwrap();
    let models_b = list_active_models(&store_b, 0).unwrap();
    assert!(models_b.iter().any(|m| m.record.id == "gemini/gemini-2.5-pro"));
    assert!(
        !list_active_models(&store_a, 0)
            .unwrap()
            .iter()
            .any(|m| m.record.id == "gemini/gemini-2.5-pro"),
        "re-hello must reset cached Store so db_a does not receive db_b writes"
    );
}

#[tokio::test]
async fn quota_guard_cooldown_failover_budget_and_oop_group_toggle() {
    use crate::policy::{
        quota_mark_key, QuotaBudget, QuotaGuard, EVENT_TRACE_QUOTA_COOLDOWN,
        EVENT_TRACE_QUOTA_WARNING, MODELS_NAME, QUOTA_GUARD_NAME, STATE_QUOTA_BUDGET,
    };
    use impromptu_core::plugin::{
        ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, METHOD_CONFIG_RELOAD,
    };
    use serde_json::json;
    use std::collections::BTreeMap;

    // 1. Direct `QuotaGuard`: 429 marks primary cooldown + emits `trace.quota_cooldown` +
    //    fails over to secondary; `model.done` tracks tokens, emits `trace.quota_warning`
    //    at 80%, and blocks subsequent `model.call` once budget is exhausted.
    let guard = QuotaGuard::default()
        .with_candidates(["gemini/pro", "gemini/flash"])
        .with_cooldown_ms(30_000, 60_000)
        .with_max_total_tokens(100);
    let err_dec = guard
        .evaluate(
            "model.error",
            &json!({"model": "gemini/pro", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 20_000}),
            QuotaBudget::default(),
            &BTreeMap::new(),
            1_000,
        )
        .unwrap();
    assert!(err_dec.is_retry());
    assert_eq!(err_dec.switch_model.as_deref(), Some("gemini/flash"));
    assert!(err_dec.state_patch.contains_key(&quota_mark_key("gemini/pro")));
    assert_eq!(err_dec.emit[0].kind, EVENT_TRACE_QUOTA_COOLDOWN);

    let budget_after_switch: QuotaBudget =
        serde_json::from_value(err_dec.state_patch[STATE_QUOTA_BUDGET].clone().unwrap())
            .unwrap();
    let done1 = guard
        .evaluate(
            "model.done",
            &json!({"model": "gemini/flash", "usage": {"input_tokens": 50, "output_tokens": 35}}),
            budget_after_switch,
            &BTreeMap::new(),
            1_100,
        )
        .unwrap();
    assert_eq!(done1.emit.len(), 1);
    assert_eq!(done1.emit[0].kind, EVENT_TRACE_QUOTA_WARNING);

    let budget_85: QuotaBudget =
        serde_json::from_value(done1.state_patch[STATE_QUOTA_BUDGET].clone().unwrap()).unwrap();
    let done2 = guard
        .evaluate(
            "model.done",
            &json!({"model": "gemini/flash", "usage": {"total_tokens": 20}}),
            budget_85,
            &BTreeMap::new(),
            1_200,
        )
        .unwrap();
    let budget_105: QuotaBudget =
        serde_json::from_value(done2.state_patch[STATE_QUOTA_BUDGET].clone().unwrap()).unwrap();
    let exhausted = guard
        .evaluate("model.call", &json!({}), budget_105, &BTreeMap::new(), 1_300)
        .expect_err("token budget cap must block model.call");
    assert!(exhausted.contains("token budget exhausted"), "{exhausted}");

    // 2. OOP `impromptu-models`: default-on `quota_guard` enforces cooldown on 429; live
    //    `config/reload` with `quota_guard.enabled = false` disables cooldown while keeping
    //    `echo` completion 100% functional.
    let (peer, _srv) = spawn_duplex_models_peer().await;
    send_hello(&peer, HostContext::default(), json!({})).await;
    let res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.error".into(),
                payload: json!({"model": "echo", "status": 429, "error_kind": "rate_limit"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(res.state_patch.contains_key(&quota_mark_key("echo")));
    assert_eq!(res.emit[0].kind, EVENT_TRACE_QUOTA_COOLDOWN);

    assert!(
        matches!(decode_decision(&res), Some(StepDecision::Park(_))),
        "exhausted OOP 429 must return StepDecision::Park, got {:?}",
        res.decision
    );

    let parked: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "echo"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(decode_decision(&parked), Some(StepDecision::Park(_))),
        "default-on OOP quota_guard must proactively park cooled model, got {:?}",
        parked.decision
    );

    let mut groups = BTreeMap::new();
    groups.insert(MODELS_NAME.into(), GroupConfigEntry { enabled: true, config: json!({}) });
    groups.insert(
        QUOTA_GUARD_NAME.into(),
        GroupConfigEntry { enabled: false, config: json!({}) },
    );
    let reloaded: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams { config: Value::Null, group_configs: groups },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reloaded.active_groups, vec!["models"]);

    peer.call(
        METHOD_EVENT_HANDLE,
        serde_json::to_value(EventParams {
            kind: "model.call".into(),
            payload: json!({"model": "echo"}),
            ..Default::default()
        })
        .unwrap(),
        None,
        None,
    )
    .await
    .expect("quota_guard disabled allows model.call immediately");

    let echo_val = peer
        .stream(
            METHOD_MODEL_COMPLETE,
            serde_json::to_value(ModelCompleteParams {
                model: "echo".into(),
                messages: vec![Message::user("still-works")],
                tool_specs: Vec::new(),
                stream: false,
                effort: None,
            })
            .unwrap(),
            None,
            None,
            |_| Ok(()),
        )
        .await
        .unwrap();
    let echo: ModelCompleteResult = serde_json::from_value(echo_val).unwrap();
    assert!(echo.reply.text.contains("still-works"));
}

#[tokio::test]
async fn oop_quota_guard_syncs_shared_store_marks_clears_watermarks_and_swap_caller() {
    use crate::policy::{quota_cleared_key, quota_mark_key, EVENT_QUOTA_CLEARED};
    use impromptu_core::plugin::{StateGetParams, METHOD_STATE_GET};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    async fn spawn_peer_with_state() -> (
        RpcPeer,
        Arc<Mutex<BTreeMap<String, Value>>>,
        tokio::task::JoinHandle<Result<(), String>>,
    ) {
        let session_state: Arc<Mutex<BTreeMap<String, Value>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let st_c = Arc::clone(&session_state);
        let mut host_reg = RpcRegistry::new();
        host_reg
            .register_rpc(METHOD_STATE_GET, move |raw: Value| {
                let st_c = Arc::clone(&st_c);
                async move {
                    let p: StateGetParams = serde_json::from_value(raw).unwrap();
                    let val = st_c.lock().unwrap().get(&p.key).cloned();
                    Ok(impromptu_core::plugin::StateGetResult { value: val })
                }
            })
            .unwrap();
        let (agent_read, plugin_write) = tokio::io::duplex(64 * 1024);
        let (plugin_read, agent_write) = tokio::io::duplex(64 * 1024);
        let srv = tokio::spawn(async move {
            build_models_plugin_with_host(Arc::new(DefaultPluginStoreHost))
                .serve_io(plugin_read, plugin_write)
                .await
        });
        let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);
        (peer, session_state, srv)
    }
    fn apply_patch(
        st: &Mutex<BTreeMap<String, Value>>,
        patch: &BTreeMap<String, Option<Value>>,
    ) {
        let mut g = st.lock().unwrap();
        for (k, v) in patch {
            match v {
                Some(val) => {
                    g.insert(k.clone(), val.clone());
                }
                None => {
                    g.remove(k);
                }
            }
        }
    }

    // Shared SQLite `Store` opened via `HostContext.store_target` (`resolve_store`).
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("shared.db");
    let shared = open_store_path(&db_path).unwrap();

    let (peer_a, st_a, _srv_a) = spawn_peer_with_state().await;
    send_hello(
        &peer_a,
        HostContext { store_target: Some(db_path.display().to_string()), ..Default::default() },
        json!({}),
    )
    .await;

    let (peer_b, st_b, _srv_b) = spawn_peer_with_state().await;
    send_hello(
        &peer_b,
        HostContext { store_target: Some(db_path.display().to_string()), ..Default::default() },
        json!({}),
    )
    .await;

    // 1. Agent A OOP `model.error` 429 persists shared quota mark to `Store`.
    let r_err: EventHandleResult = peer_a
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.error".into(),
                payload: json!({"model": "gemini/oop-m", "status": 429, "error": "HTTP 429"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    apply_patch(&st_a, &r_err.state_patch);
    assert!(matches!(decode_decision(&r_err), Some(StepDecision::Park(_))));
    let actor = shared.default_caller().principal.clone();
    let mark_id = format!("state:{actor}:{}", quota_mark_key("gemini/oop-m"));
    assert!(
        shared.node_get(&mark_id).unwrap().is_some(),
        "OOP quota_guard must persist shared quota mark ({mark_id}) to Store"
    );

    // 2. Agent B OOP `model.call` sees Agent A's shared `Store` mark and parks proactively.
    let r_b_park: EventHandleResult = peer_b
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "gemini/oop-m"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(decode_decision(&r_b_park), Some(StepDecision::Park(_))),
        "sibling OOP quota_guard must observe shared Store quota mark: {r_b_park:?}"
    );

    // 3. Direct `quota.cleared` on Agent B writes local `quota.cleared.<m>` watermark into
    //    `st_b`, and the next `model.call` merges host `state/get` + `Store` so the older
    //    sibling Store mark does NOT re-park Agent B.
    let r_b_clear: EventHandleResult = peer_b
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_QUOTA_CLEARED.into(),
                payload: json!({"turn": false, "model": "gemini/oop-m"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    apply_patch(&st_b, &r_b_clear.state_patch);
    assert!(st_b.lock().unwrap().contains_key(&quota_cleared_key("gemini/oop-m")));

    let r_b_resumed: EventHandleResult = peer_b
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "gemini/oop-m"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        r_b_resumed.decision.is_none(),
        "local quota.cleared watermark must suppress older shared Store mark: {r_b_resumed:?}"
    );

    // 4. Agent B OOP `model.done` deletes shared `Store` mark AND appends `quota.cleared` event.
    let r_b_done: EventHandleResult = peer_b
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.done".into(),
                payload: json!({"model": "gemini/oop-m"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    apply_patch(&st_b, &r_b_done.state_patch);
    assert!(
        shared.node_get(&mark_id).unwrap().is_none(),
        "OOP model.done must clear shared Store quota mark ({mark_id})"
    );
    let cleared_evs = shared.events_since(0, None).unwrap();
    assert!(
        cleared_evs
            .iter()
            .any(|e| e.kind == EVENT_QUOTA_CLEARED && e.payload["model"] == "gemini/oop-m"),
        "OOP model.done must emit quota.cleared StoreEvent: {cleared_evs:?}"
    );

    // 5. `model.swap` ignores untrusted `payload["actor"]` and writes strictly to own caller.
    let r_swap: EventHandleResult = peer_a
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.swap".into(),
                payload: json!({
                    "turn": false,
                    "model": "echo",
                    "actor": "agent:victim",
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    apply_patch(&st_a, &r_swap.state_patch);
    assert!(
        shared.node_get("state:agent:victim:model_hint").unwrap().is_none(),
        "model.swap must ignore untrusted payload.actor"
    );
    assert_eq!(
        shared
            .node_get(&format!("state:{actor}:model_hint"))
            .unwrap()
            .expect("model.swap must persist model_hint under store default_caller")
            .body["model"],
        "echo"
    );

    // 6. Untrusted `payload.untrusted = true` is rejected on both `model.swap` and `model.fork`.
    let err_swap = peer_a
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.swap".into(),
                payload: json!({"model": "echo", "untrusted": true}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect_err("untrusted payload on model.swap must be refused");
    assert!(err_swap.message.contains("untrusted"), "{err_swap:?}");

    let err_fork = peer_a
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_MODEL_FORK.into(),
                payload: json!({"branch": "b2", "untrusted": true}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect_err("untrusted payload on model.fork must be refused");
    assert!(err_fork.message.contains("untrusted"), "{err_fork:?}");

    // 7. `delegated_state_put_fn` on an ambient-caller Store binds to `principal` instead of
    //    elevating to `"store"`.
    struct CallerRecorder(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
    impl impromptu_core::Plugin for CallerRecorder {
        fn name(&self) -> &str {
            "caller_recorder"
        }
        fn register(
            &self,
            ctx: &mut impromptu_core::Context,
        ) -> std::result::Result<(), String> {
            let log = std::sync::Arc::clone(&self.0);
            ctx.func(impromptu_core::Func::on(
                "caller_recorder.before",
                ["store.commit.before"],
                move |inp, _| {
                    let log = std::sync::Arc::clone(&log);
                    async move {
                        let caller = inp.payload()["caller"].as_str().unwrap_or("").to_string();
                        log.lock().unwrap().push(caller.clone());
                        if caller == STORE_PRINCIPAL {
                            return Err("must not write as store".into());
                        }
                        Ok(impromptu_core::Output::default())
                    }
                },
            ));
            Ok(())
        }
    }
    let seen_callers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ambient_store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()))
        .ensure_hooks("mem")
        .unwrap();
    ambient_store
        .install_hook_plugin(&CallerRecorder(std::sync::Arc::clone(&seen_callers)))
        .unwrap();
    let mut patch = BTreeMap::new();
    patch.insert("model_hint".into(), Some(json!({"model": "echo"})));
    let put_fn =
        crate::policy::delegated_state_put_fn(&ambient_store.as_hooked_backend(), "agent:worker-x");
    put_fn(patch).await.expect("delegated_state_put_fn should succeed as bound agent");
    assert_eq!(seen_callers.lock().unwrap().as_slice(), ["agent:worker-x"]);
    assert_eq!(
        ambient_store.node_get("state:agent:worker-x:model_hint").unwrap().unwrap().body
            ["model"],
        "echo"
    );
}

#[derive(Clone)]
struct GatedTestBackend {
    inner: Arc<impromptu_store::MemoryBackend>,
    node_query_calls: Arc<std::sync::atomic::AtomicUsize>,
    table_get_calls: Arc<std::sync::atomic::AtomicUsize>,
    ensure_calls: Arc<std::sync::atomic::AtomicUsize>,
    commit_calls: Arc<std::sync::atomic::AtomicUsize>,
    open_sibling_calls: Arc<std::sync::atomic::AtomicUsize>,
    block_reads: Arc<std::sync::atomic::AtomicBool>,
    block_commits: Arc<std::sync::atomic::AtomicBool>,
    gate: Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
}

impl GatedTestBackend {
    fn new() -> Self {
        Self {
            inner: Arc::new(impromptu_store::MemoryBackend::new()),
            node_query_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            table_get_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            ensure_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            commit_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            open_sibling_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            block_reads: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            block_commits: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            gate: Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new())),
        }
    }

    fn wait_while(&self, flag: &std::sync::atomic::AtomicBool) {
        let (lock, cvar) = &*self.gate;
        let mut g = lock.lock().unwrap();
        while flag.load(std::sync::atomic::Ordering::SeqCst) {
            g = cvar.wait(g).unwrap();
        }
    }

    fn unblock_all(&self) {
        self.block_reads.store(false, std::sync::atomic::Ordering::SeqCst);
        self.block_commits.store(false, std::sync::atomic::Ordering::SeqCst);
        let (lock, cvar) = &*self.gate;
        let mut g = lock.lock().unwrap();
        *g = g.wrapping_add(1);
        cvar.notify_all();
    }
}

impl StoreBackend for GatedTestBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensure_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.ensure_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.ensure_table_spec(spec)
    }
    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        self.commit_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.wait_while(&self.block_commits);
        self.inner.commit(pre, ops)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if matches!(req, StoreRead::Nodes { .. }) {
            self.node_query_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.wait_while(&self.block_reads);
        }
        self.inner.read(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if matches!(req, StoreRead::TableGet { .. }) {
            self.table_get_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.wait_while(&self.block_reads);
        }
        self.inner.try_read_table_spec(spec, req)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
    fn path(&self) -> Option<&Path> {
        None
    }
    fn open_sibling(&self, _filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        self.open_sibling_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(None)
    }
}

#[tokio::test]
async fn oop_models_bounds_stalled_state_get_and_store_with_lkg_fallback_and_recovery() {
    use crate::policy::{
        quota_cleared_key, quota_mark_key, QuotaBudget, QUOTA_GUARD_NAME, STATE_QUOTA_BUDGET,
    };
    use impromptu_core::plugin::{
        GroupConfigEntry, StateGetParams, StateGetResult, METHOD_STATE_GET,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let backend = GatedTestBackend::new();
    let store = Store::from_backend(Arc::new(backend.clone()));
    let open_calls = Arc::new(AtomicUsize::new(0));
    let fail_open = Arc::new(AtomicBool::new(true));
    let block_open = Arc::new(AtomicBool::new(false));
    let open_gate = Arc::new((std::sync::Mutex::new(0u64), std::sync::Condvar::new()));

    let open_calls_c = Arc::clone(&open_calls);
    let fail_open_c = Arc::clone(&fail_open);
    let block_open_c = Arc::clone(&block_open);
    let open_gate_c = Arc::clone(&open_gate);
    let store_c = store.as_hooked_backend();

    let host_state: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let (stall_tx, stall_rx) = tokio::sync::watch::channel(false);
    let state_get_keys: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let hs_c = Arc::clone(&host_state);
    let keys_c = Arc::clone(&state_get_keys);
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
            let hs = Arc::clone(&hs_c);
            let mut rx = stall_rx.clone();
            let keys = Arc::clone(&keys_c);
            async move {
                keys.lock().unwrap().push(params.key.clone());
                if *rx.borrow() {
                    let _ = rx.wait_for(|v| !*v).await;
                }
                let value = hs.lock().unwrap().get(&params.key).cloned();
                Ok(StateGetResult { value })
            }
        })
        .unwrap();

    let (agent_read, plugin_write) = tokio::io::duplex(64 * 1024);
    let (plugin_read, agent_write) = tokio::io::duplex(64 * 1024);
    let inner_deadline = Duration::from_millis(80);
    let srv = tokio::spawn(async move {
        build_models_plugin_for_test(inner_deadline, move |_target, _cfg| {
            open_calls_c.fetch_add(1, Ordering::SeqCst);
            if block_open_c.load(Ordering::SeqCst) {
                let (lock, cvar) = &*open_gate_c;
                let mut g = lock.lock().unwrap();
                while block_open_c.load(Ordering::SeqCst) {
                    g = cvar.wait(g).unwrap();
                }
            }
            if fail_open_c.load(Ordering::SeqCst) {
                return Err("transient store open failure".into());
            }
            Ok(store_c.clone())
        })
        .serve_io(plugin_read, plugin_write)
        .await
    });
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);

    let mut gc = BTreeMap::new();
    gc.insert(
        QUOTA_GUARD_NAME.into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({
                "candidates": ["acme/a", "acme/b"],
                "max_total_tokens": 100,
                "park_on_exhausted": true,
            }),
        },
    );
    peer.call_typed::<_, impromptu_core::plugin::HelloReply>(
        METHOD_PLUGIN_HELLO,
        &HelloParams {
            rpc_version: 1,
            agent_id: "stall-test".into(),
            host: HostContext { store_target: Some("mem-a".into()), ..Default::default() },
            group_configs: gc.clone(),
            ..Default::default()
        },
        None,
        None,
    )
    .await
    .unwrap();

    // 1. Failed `resolve_store` is NOT cached: first call fails open cleanly (allows model.call
    //    on cold budget = 0 < 100), and once `budget.active_model` is initialized, a subsequent
    //    healthy `model.call` with `payload.model` set makes 0 `state_get("model_hint")` calls.
    let r0: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "acme/a"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(r0.decision.is_none());
    assert_eq!(open_calls.load(Ordering::SeqCst), 1);
    for (k, v) in &r0.state_patch {
        if let Some(val) = v {
            host_state.lock().unwrap().insert(k.clone(), val.clone());
        }
    }

    state_get_keys.lock().unwrap().clear();
    let r0b: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "acme/a"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(r0b.decision.is_none());
    assert!(
        !state_get_keys.lock().unwrap().iter().any(|k| k == "model_hint"),
        "payload.model set must not query state_get('model_hint') when no switch occurs"
    );

    // Cold `state/get` stall with `max_total_tokens = 100`: returns Ok within inner deadline
    // preserving cold default budget (0 < 100) rather than timing out at outer 5s.
    let _ = stall_tx.send(true);
    let t_cold = Instant::now();
    let r_cold: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "acme/a"}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(t_cold.elapsed() < Duration::from_secs(1), "elapsed={:?}", t_cold.elapsed());
    assert!(r_cold.decision.is_none());
    let _ = stall_tx.send(false);

    // Now allow `store_opener` to succeed and load LKG marks + budget (80 tokens, acme/a cooled).
    fail_open.store(false, Ordering::SeqCst);
    let err_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.error".into(),
                payload: json!({
                    "model": "acme/a",
                    "status": 429,
                    "error_kind": "rate_limit",
                    "retry_after_ms": 60_000,
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(err_res.state_patch.contains_key(&quota_mark_key("acme/a")));
    for (k, v) in &err_res.state_patch {
        if let Some(val) = v {
            host_state.lock().unwrap().insert(k.clone(), val.clone());
        }
    }
    assert!(
        open_calls.load(Ordering::SeqCst) >= 2,
        "subsequent event must retry after earlier resolve_store failure"
    );

    let done_80: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.done".into(),
                payload: json!({
                    "model": "acme/b",
                    "usage": {"input_tokens": 50, "output_tokens": 30},
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    for (k, v) in &done_80.state_patch {
        if let Some(val) = v {
            host_state.lock().unwrap().insert(k.clone(), val.clone());
        }
    }

    // 2. Stalled `state/get` AND wedged synchronous `StoreBackend::read(NodeQuery)`:
    //    - returns within inner deadline (< 1s, strictly < 5s)
    //    - keeps LKG `marks` (fails over acme/a -> acme/b)
    //    - keeps LKG `budget` (80 tokens, does NOT reset to default)
    //    - repeated consecutive calls do NOT spawn unbounded blocking tasks (node_query_calls == 1)
    backend.node_query_calls.store(0, Ordering::SeqCst);
    backend.block_reads.store(true, Ordering::SeqCst);
    let _ = stall_tx.send(true);

    let t_first = Instant::now();
    let r_stalled1: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "acme/a"}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(t_first.elapsed() < Duration::from_secs(1), "first stall={:?}", t_first.elapsed());
    assert_eq!(
        r_stalled1.state_patch.get("model_hint").and_then(Option::as_ref).map(|v| &v["model"]),
        Some(&json!("acme/b")),
        "LKG mark must still trigger failover during stall: {r_stalled1:?}"
    );
    let budget_after_stall: QuotaBudget = serde_json::from_value(
        r_stalled1.state_patch[STATE_QUOTA_BUDGET].clone().unwrap(),
    )
    .unwrap();
    assert_eq!(
        budget_after_stall.total_tokens, 80,
        "LKG budget must stay intact (not reset to 0) on state/get timeout"
    );

    // Unblock state/get while keeping Store wedged; fire 4 consecutive model.calls.
    let _ = stall_tx.send(false);
    backend.node_query_calls.store(0, Ordering::SeqCst);
    for idx in 0..4 {
        let t_loop = Instant::now();
        let r_loop: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({"model": "acme/a"}),
                    ..Default::default()
                },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .unwrap();
        assert!(t_loop.elapsed() < Duration::from_secs(1), "loop {idx}={:?}", t_loop.elapsed());
        assert_eq!(
            r_loop.state_patch.get("model_hint").and_then(Option::as_ref).map(|v| &v["model"]),
            Some(&json!("acme/b")),
            "LKG mark must keep failing over while Store is wedged"
        );
    }
    assert_eq!(
        backend.node_query_calls.load(Ordering::SeqCst),
        1,
        "wedged Store single-flight gate must prevent spawning extra blocking reads"
    );

    // Push LKG budget past max_total_tokens (100) while Store is still wedged, then stall
    // state/get too: `model.call` must still enforce `max_total_tokens` against LKG budget!
    let _done_30: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.done".into(),
                payload: json!({"model": "acme/b", "usage": {"total_tokens": 30}}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let _ = stall_tx.send(true);
    let err_cap = peer
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "acme/b"}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .expect_err("LKG budget >= max_total_tokens must still block model.call during stall");
    assert!(err_cap.message.contains("token budget exhausted"), "{err_cap:?}");

    // 3. Recovery: unblock Store and state/get, clear host STATE_QUOTA_BUDGET (`Ok(None)`) and
    //    write a fresh `quota.cleared.acme/a` watermark. Next `model.call` reads fresh state!
    backend.unblock_all();
    let _ = stall_tx.send(false);
    tokio::time::sleep(Duration::from_millis(20)).await;

    {
        let mut hs = host_state.lock().unwrap();
        hs.remove(STATE_QUOTA_BUDGET);
        hs.insert(
            quota_cleared_key("acme/a"),
            json!({ "model": "acme/a", "cleared_at_ms": crate::policy::now_epoch_ms() + 10_000 }),
        );
    }

    let r_recovered: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "acme/a"}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(
        r_recovered.decision.is_none(),
        "recovered model.call after Ok(None) budget + watermark clear must proceed: {r_recovered:?}"
    );
    assert_eq!(
        r_recovered.state_patch.get("model_hint").and_then(Option::as_ref).map(|v| &v["model"]),
        Some(&json!("acme/a")),
        "recovered model.call must honor fresh quota.cleared watermark (not stale LKG mark)"
    );

    // 4. Re-hello with changed `store_target` invalidates cached Store + LKG state (and a stalled
    //    `open_store_target` on the new target still finishes within inner deadline).
    let _park_a: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.error".into(),
                payload: json!({"model": "acme/a", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 60_000}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    host_state.lock().unwrap().clear();
    block_open.store(true, Ordering::SeqCst);
    peer.call_typed::<_, impromptu_core::plugin::HelloReply>(
        METHOD_PLUGIN_HELLO,
        &HelloParams {
            rpc_version: 1,
            agent_id: "stall-test".into(),
            host: HostContext { store_target: Some("mem-b".into()), ..Default::default() },
            group_configs: gc,
            ..Default::default()
        },
        None,
        None,
    )
    .await
    .unwrap();
    let t_open_stall = Instant::now();
    let r_after_switch: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "acme/a"}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(t_open_stall.elapsed() < Duration::from_secs(1));
    assert!(
        !matches!(decode_decision(&r_after_switch), Some(StepDecision::Park(_))),
        "re-hello with new store_target must clear prior LKG marks: {r_after_switch:?}"
    );
    assert_eq!(
        r_after_switch
            .state_patch
            .get("model_hint")
            .and_then(Option::as_ref)
            .map(|v| &v["model"]),
        Some(&json!("acme/a")),
        "new store_target must not reuse old store's LKG marks"
    );

    block_open.store(false, Ordering::SeqCst);
    {
        let (lock, cvar) = &*open_gate;
        let mut g = lock.lock().unwrap();
        *g = g.wrapping_add(1);
        cvar.notify_all();
    }
    peer.close();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[tokio::test]
async fn oop_models_virtual_model_single_pass_counts_stall_fallback_and_done_clear() {
    use crate::policy::{quota_cleared_key, quota_mark_key, EVENT_QUOTA_CLEARED, QUOTA_GUARD_NAME};
    use impromptu_core::plugin::{
        GroupConfigEntry, StateGetParams, StateGetResult, METHOD_STATE_GET,
    };
    use std::sync::atomic::Ordering;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("virtual.toml");
    std::fs::write(
        &cfg_path,
        r#"
[[models.virtual]]
id = "pool-worker"
candidates = ["phys/a", "phys/b"]
sticky = "turn_sticky"
"#,
    )
    .unwrap();

    let backend = GatedTestBackend::new();
    let store = Store::from_backend(Arc::new(backend.clone()));
    let store_c = store.as_hooked_backend();

    // Direct DDL-free check on `get_quota_profile` against fresh Store before any tables exist.
    assert!(crate::quota_io::get_quota_profile(&store, "acme:b1").unwrap().is_none());
    assert_eq!(backend.ensure_calls.load(Ordering::SeqCst), 0);

    let host_state: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::from([
        ("tape".into(), json!({"session_id": "vm-sess", "branch_id": "main"})),
        ("model_hint".into(), json!({"model": "pool-worker"})),
    ])));
    let (stall_tx, stall_rx) = tokio::sync::watch::channel(false);
    let hs_c = Arc::clone(&host_state);
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
            let hs = Arc::clone(&hs_c);
            let mut rx = stall_rx.clone();
            async move {
                if *rx.borrow() {
                    let _ = rx.wait_for(|v| !*v).await;
                }
                let value = hs.lock().unwrap().get(&params.key).cloned();
                Ok(StateGetResult { value })
            }
        })
        .unwrap();

    let (agent_read, plugin_write) = tokio::io::duplex(64 * 1024);
    let (plugin_read, agent_write) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move {
        build_models_plugin_for_test(Duration::from_millis(80), move |_t, _c| Ok(store_c.clone()))
            .serve_io(plugin_read, plugin_write)
            .await
    });
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);

    let mut gc = BTreeMap::new();
    gc.insert(
        QUOTA_GUARD_NAME.into(),
        GroupConfigEntry { enabled: true, config: json!({"park_on_exhausted": true}) },
    );
    peer.call_typed::<_, impromptu_core::plugin::HelloReply>(
        METHOD_PLUGIN_HELLO,
        &HelloParams {
            rpc_version: 1,
            agent_id: "vm-stall".into(),
            host: HostContext {
                config_path: Some(cfg_path),
                store_target: Some("mem-vm".into()),
                ..Default::default()
            },
            group_configs: gc,
            ..Default::default()
        },
        None,
        None,
    )
    .await
    .unwrap();

    // 1. Healthy virtual-model `model.call` runs ONLY 1 `node_query` and 1 profile lookup pass
    //    (not 2) and runs 0 DDL on absent tables.
    backend.node_query_calls.store(0, Ordering::SeqCst);
    backend.table_get_calls.store(0, Ordering::SeqCst);
    backend.ensure_calls.store(0, Ordering::SeqCst);
    let r_healthy: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "pool-worker", "step": 1, "attempt": 0}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(r_healthy.decision.is_none());
    assert_eq!(r_healthy.state_patch["model_hint"], Some(json!({"model": "phys/a"})));
    assert_eq!(
        backend.node_query_calls.load(Ordering::SeqCst),
        1,
        "virtual-model model.call must issue exactly 1 node_query(tags=['quota_state'])"
    );
    // 2 candidates (`phys/a`, `phys/b`) x 2 lookups each (`full`, `bare`) = 4 `try_table_get`
    // calls in 1 pass (vs 8 if run twice).
    assert_eq!(
        backend.table_get_calls.load(Ordering::SeqCst),
        4,
        "virtual-model model.call must run only 1 profile lookup pass"
    );
    assert_eq!(backend.ensure_calls.load(Ordering::SeqCst), 0);

    // 2. Cool `phys/a` via `model.error` (populates LKG mark and Store mark, restores logical
    //    `pool-worker`).
    let r_err_a: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.error".into(),
                payload: json!({
                    "model": "phys/a",
                    "status": 429,
                    "error_kind": "rate_limit",
                    "retry_after_ms": 60_000,
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(r_err_a.state_patch["model_hint"], Some(json!({"model": "pool-worker"})));

    // 3. Stall BOTH `state/get` and Store reads: virtual `model.call` still resolves to healthy
    //    physical `phys/b` (never leaking unresolved `pool-worker`), and `model.done` during a
    //    Store write stall still restores logical `pool-worker` and clears `virtual_in_flight`.
    backend.block_reads.store(true, Ordering::SeqCst);
    backend.block_commits.store(true, Ordering::SeqCst);
    let _ = stall_tx.send(true);

    let t_vm_call = Instant::now();
    let r_vm_stalled: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "pool-worker", "step": 2, "attempt": 0}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(t_vm_call.elapsed() < Duration::from_secs(1));
    assert!(r_vm_stalled.decision.is_none());
    assert_eq!(
        r_vm_stalled.state_patch["model_hint"],
        Some(json!({"model": "phys/b"})),
        "stalled virtual model.call must resolve to healthy physical candidate using LKG marks"
    );

    let t_vm_done = Instant::now();
    let r_vm_done: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.done".into(),
                payload: json!({"model": "phys/b", "usage": {"total_tokens": 5}}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(t_vm_done.elapsed() < Duration::from_secs(1));
    assert_eq!(
        r_vm_done.state_patch["model_hint"],
        Some(json!({"model": "pool-worker"})),
        "stalled model.done must still restore logical virtual model_hint"
    );

    // Unblock Store & state/get; cool `phys/b` too so ALL candidates are cooled in LKG marks,
    // then stall again: `model.call` must Park AND keep logical `model_hint = "pool-worker"`.
    backend.unblock_all();
    let _ = stall_tx.send(false);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let _call_b: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "pool-worker", "step": 3, "attempt": 0}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let _err_b: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.error".into(),
                payload: json!({
                    "model": "phys/b",
                    "status": 429,
                    "error_kind": "rate_limit",
                    "retry_after_ms": 60_000,
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    backend.block_reads.store(true, Ordering::SeqCst);
    let _ = stall_tx.send(true);
    let r_all_cooled: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.call".into(),
                payload: json!({"model": "pool-worker", "step": 4, "attempt": 0}),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(decode_decision(&r_all_cooled), Some(StepDecision::Park(_))),
        "all candidates cooled in LKG must Park during stall: {r_all_cooled:?}"
    );
    assert_eq!(
        r_all_cooled.state_patch["model_hint"],
        Some(json!({"model": "pool-worker"})),
        "parked virtual model.call must preserve logical model_hint"
    );

    // 4. Unblock and verify `model.done` still clears live sibling Store mark for `phys/a` even
    //    when local host state already has a `quota.cleared.phys/a` watermark.
    backend.unblock_all();
    let _ = stall_tx.send(false);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let actor = store.default_caller().principal.clone();
    let mark_id = format!("state:{actor}:{}", quota_mark_key("phys/a"));
    assert!(store.node_get(&mark_id).unwrap().is_some(), "phys/a Store mark should be live");
    host_state.lock().unwrap().insert(
        quota_cleared_key("phys/a"),
        json!({ "model": "phys/a", "cleared_at_ms": crate::policy::now_epoch_ms() + 10_000 }),
    );
    let r_done_clear: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "model.done".into(),
                payload: json!({"model": "phys/a"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(r_done_clear.state_patch.get(&quota_mark_key("phys/a")) == Some(&None));
    assert!(
        store.node_get(&mark_id).unwrap().is_none(),
        "model.done must clear live sibling Store mark without local quota.cleared suppression"
    );
    let evs = store.events_since(0, None).unwrap();
    assert!(evs.iter().any(|e| e.kind == EVENT_QUOTA_CLEARED && e.payload["model"] == "phys/a"));

    peer.close();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[tokio::test]
async fn bridged_oop_models_noop_withheld_tables_unavailable_lkg_and_sibling_state_get() {
    use crate::policy::{
        now_epoch_ms, quota_mark_key, write_shared_quota_mark_sync, QuotaMark,
        EVENT_QUOTA_CLEARED, NODES_QUOTA_STATE_QUERY, QUOTA_GUARD_NAME, TAG_QUOTA_STATE,
    };
    use crate::wire::{CatalogDelta, CatalogModelEntry, QUOTA_UPDATED_EVENT};
    use impromptu_core::plugin::{
        GroupConfigEntry, HelloReply, StateGetParams, StateGetResult, METHOD_STATE_GET,
    };
    use impromptu_core::state::{
        BridgeReadParams, BRIDGE_METHOD_STORE_READ, BRIDGE_STORE_METHODS,
    };
    use impromptu_store::{exec_store_bridge_rpc, in_memory_store};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let store_a = in_memory_store();
    let store_b = in_memory_store();
    let active_store = Arc::new(Mutex::new(store_a.clone()));
    let fail_bridge = Arc::new(AtomicBool::new(false));
    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let node_read_calls = Arc::new(AtomicUsize::new(0));
    let state_nodes_calls = Arc::new(AtomicUsize::new(0));
    let host_state: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));

    let mut host_reg = RpcRegistry::new();
    {
        let hs = Arc::clone(&host_state);
        let active = Arc::clone(&active_store);
        let snc = Arc::clone(&state_nodes_calls);
        host_reg
            .register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
                let hs = Arc::clone(&hs);
                let active = Arc::clone(&active);
                let snc = Arc::clone(&snc);
                async move {
                    if params.key == NODES_QUOTA_STATE_QUERY {
                        snc.fetch_add(1, Ordering::SeqCst);
                        let st = active.lock().unwrap().clone();
                        let nodes = st
                            .node_query(NodeQuery {
                                tags: vec![TAG_QUOTA_STATE.into()],
                                limit: Some(500),
                                ..Default::default()
                            })
                            .unwrap();
                        return Ok(StateGetResult {
                            value: Some(serde_json::to_value(nodes).unwrap()),
                        });
                    }
                    let value = hs.lock().unwrap().get(&params.key).cloned();
                    Ok(StateGetResult { value })
                }
            })
            .unwrap();
    }
    for method in BRIDGE_STORE_METHODS {
        let active = Arc::clone(&active_store);
        let fail = Arc::clone(&fail_bridge);
        let calls = Arc::clone(&bridge_calls);
        let node_reads = Arc::clone(&node_read_calls);
        host_reg
            .register_rpc(method, move |params: Value| {
                let active = Arc::clone(&active);
                let fail = Arc::clone(&fail);
                let calls = Arc::clone(&calls);
                let node_reads = Arc::clone(&node_reads);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if method == BRIDGE_METHOD_STORE_READ {
                        if let Ok(p) = serde_json::from_value::<BridgeReadParams>(params.clone()) {
                            if matches!(p.req, StoreRead::Nodes { .. } | StoreRead::Node { .. }) {
                                node_reads.fetch_add(1, Ordering::SeqCst);
                                return Err(RpcError::new(
                                    RpcErrorCode::Forbidden,
                                    "graph.read not granted",
                                ));
                            }
                        }
                    }
                    if fail.load(Ordering::SeqCst) {
                        return Err(RpcError::new(
                            RpcErrorCode::InternalError,
                            "bridge down for postgres://alice:s3cr3t-pw@db.example/imp",
                        ));
                    }
                    let st = active.lock().unwrap().clone();
                    tokio::task::spawn_blocking(move || {
                        exec_store_bridge_rpc(&st, "models", None, method, params)
                    })
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                }
            })
            .unwrap();
    }

    let (agent_read, plugin_write) = tokio::io::duplex(64 * 1024);
    let (plugin_read, agent_write) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move {
        build_models_plugin().serve_io(plugin_read, plugin_write).await
    });
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);

    let hello_with = |target: &str, granted: Vec<&str>| {
        let peer = peer.clone();
        let target = target.to_string();
        let granted: Vec<String> = granted.into_iter().map(String::from).collect();
        async move {
            let mut gc = BTreeMap::new();
            gc.insert(
                QUOTA_GUARD_NAME.into(),
                GroupConfigEntry { enabled: true, config: json!({ "park_on_exhausted": true }) },
            );
            peer.call_typed::<_, HelloReply>(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: 1,
                    agent_id: "bridged-test".into(),
                    granted,
                    host: HostContext { store_target: Some(target), ..Default::default() },
                    group_configs: gc,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        }
    };
    let send_ev = |kind: &'static str, payload: Value| {
        let peer = peer.clone();
        async move {
            peer.call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams { kind: kind.into(), payload, ..Default::default() },
                None,
                None,
            )
            .await
        }
    };

    let now_u64 = now_epoch_ms();
    let now_i64 = i64::try_from(now_u64).unwrap();
    let blocking_delta = CatalogDelta {
        provider: "acme".into(),
        discovered_at_ms: now_i64,
        models: vec![CatalogModelEntry {
            id: "acme/blocked".into(),
            bare_id: "blocked".into(),
            display_name: "Acme Blocked".into(),
            provider: "acme".into(),
            surface: "api".into(),
            available: true,
            status: "live".into(),
            bucket_id: "pool-1".into(),
            ..Default::default()
        }],
        quota_profiles: vec![QuotaProfile {
            bucket_key: "acme:api:pool-1".into(),
            provider: "acme".into(),
            surface: "api".into(),
            bucket_id: "pool-1".into(),
            display_name: "Pool 1".into(),
            pool_kind: QuotaPoolKind::default(),
            updated_ms: now_i64,
            circuit_open_until_ms: Some(now_i64 + 300_000),
            constraints: vec![QuotaConstraint::RateLimit {
                id: "rpm".into(),
                window_ms: 60_000,
                axes: vec![RateAxisLimit {
                    unit: "rpm".into(),
                    remaining: Some(0.0),
                    limit: 100.0,
                    reset_at_ms: Some(now_i64 + 300_000),
                    burndown_multiplier: None,
                }],
                retry_after_ms: Some(300_000),
                source: RateLimitSource::ResponseHeaders,
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let refresh_payload = json!({
        "provider": "acme",
        "payload": { "catalog_delta": blocking_delta },
    });

    // 1. `noop` target stays storeless with zero bridge RPCs.
    hello_with("noop", vec!["tables", "events.emit"]).await;
    send_ev(EVENT_MODELS_REFRESH, refresh_payload.clone()).await.unwrap();
    send_ev("model.call", json!({ "model": "acme/blocked" })).await.unwrap();
    assert_eq!(bridge_calls.load(Ordering::SeqCst), 0, "noop must issue 0 bridge RPCs");

    // 2. Invalid `store_target` fails closed with zero bridge RPCs.
    hello_with("sqlite://", vec!["tables", "events.emit"]).await;
    let bad_err = send_ev(EVENT_MODELS_REFRESH, refresh_payload.clone()).await.unwrap_err();
    assert_eq!(bad_err.code, RpcErrorCode::InternalError.code(), "{bad_err:?}");
    assert_eq!(bridge_calls.load(Ordering::SeqCst), 0);

    // 3. Withheld `tables` capability fails closed (Forbidden) with zero bridge RPCs.
    hello_with("store-a.db", vec!["models", "events.emit"]).await;
    let denied = send_ev(EVENT_MODELS_REFRESH, refresh_payload.clone()).await.unwrap_err();
    assert_eq!(denied.code, RpcErrorCode::Forbidden.code(), "{denied:?}");
    assert_eq!(bridge_calls.load(Ordering::SeqCst), 0);

    // 4. Grant `tables` + `events.emit`: refresh persists blocking profile + `quota.updated` as
    //    `agent:plugin.models`, and `model.call` parks via the bridged profile.
    hello_with("store-a.db", vec!["tables", "events.emit"]).await;
    send_ev(EVENT_MODELS_REFRESH, refresh_payload.clone()).await.unwrap();
    assert!(store_a
        .events_since(0, Some(50))
        .unwrap()
        .iter()
        .any(|e| e.kind == QUOTA_UPDATED_EVENT && e.actor == "agent:plugin.models"));

    let r_park = send_ev("model.call", json!({ "model": "acme/blocked" })).await.unwrap();
    assert!(
        matches!(decode_decision(&r_park), Some(StepDecision::Park(_))),
        "bridged blocking QuotaProfile must park: {r_park:?}"
    );
    assert_eq!(node_read_calls.load(Ordering::SeqCst), 0, "must never issue bridge Nodes read");
    assert!(state_nodes_calls.load(Ordering::SeqCst) > 0, "must read sibling marks via state/get");

    // 5. Sibling mark tagged `quota_state` is observed via `state/get("nodes?tag=quota_state")`.
    let sibling = store_a.clone().with_plugin_actor("agent:sibling-w1");
    write_shared_quota_mark_sync(
        &sibling,
        &QuotaMark {
            model: "acme/sib".into(),
            status: Some(429),
            error_kind: Some("rate_limit".into()),
            marked_at_ms: now_u64,
            until_ms: now_u64 + 300_000,
            cooldown_ms: 300_000,
            retry_after_ms: None,
            strikes: 1,
        },
    )
    .unwrap();
    let r_sib = send_ev("model.call", json!({ "model": "acme/sib" })).await.unwrap();
    assert!(
        matches!(decode_decision(&r_sib), Some(StepDecision::Park(_))),
        "bridged model.call must observe sibling quota_state mark via state/get: {r_sib:?}"
    );

    // 6. Bridge unavailable: `models.refresh` fails closed with URI password redacted, and
    //    `model.call` retains LKG blocking profile instead of wiping it.
    fail_bridge.store(true, Ordering::SeqCst);
    let down_err = send_ev(EVENT_MODELS_REFRESH, refresh_payload.clone()).await.unwrap_err();
    assert!(
        !down_err.message.contains("s3cr3t-pw"),
        "URI password must be redacted: {}",
        down_err.message
    );
    let r_lkg = send_ev("model.call", json!({ "model": "acme/blocked" })).await.unwrap();
    assert!(
        matches!(decode_decision(&r_lkg), Some(StepDecision::Park(_))),
        "unavailable bridge must retain LKG blocking profile: {r_lkg:?}"
    );

    // 7. Re-hello revoking `tables` on same target fails closed with 0 new bridge RPCs and keeps
    //    LKG blocking profile.
    fail_bridge.store(false, Ordering::SeqCst);
    let calls_before_revoke = bridge_calls.load(Ordering::SeqCst);
    hello_with("store-a.db", vec!["models"]).await;
    let rev_err = send_ev(EVENT_MODELS_REFRESH, refresh_payload.clone()).await.unwrap_err();
    assert_eq!(rev_err.code, RpcErrorCode::Forbidden.code());
    let r_rev_lkg = send_ev("model.call", json!({ "model": "acme/blocked" })).await.unwrap();
    assert!(
        matches!(decode_decision(&r_rev_lkg), Some(StepDecision::Park(_))),
        "revoking tables must retain LKG blocking profile: {r_rev_lkg:?}"
    );
    assert_eq!(bridge_calls.load(Ordering::SeqCst), calls_before_revoke);

    // 8. Re-hello switching `store_target` clears LKG; with `tables` only (no `events.emit`),
    //    catalog writes succeed without emitting `quota.updated` or `quota.cleared`.
    *active_store.lock().unwrap() = store_b.clone();
    hello_with("store-b.db", vec!["tables"]).await;
    let r_fresh = send_ev("model.call", json!({ "model": "acme/blocked" })).await.unwrap();
    assert!(
        decode_decision(&r_fresh).is_none(),
        "re-hello with new store_target must clear prior LKG profile: {r_fresh:?}"
    );
    send_ev(EVENT_MODELS_REFRESH, refresh_payload).await.unwrap();
    assert!(list_active_models(&store_b, now_i64)
        .unwrap()
        .iter()
        .any(|m| m.record.id == "acme/blocked"));
    let _ = send_ev(
        "model.error",
        json!({ "model": "acme/no-emit", "status": 429, "error": "HTTP 429" }),
    )
    .await
    .unwrap();
    let done_no_emit = send_ev("model.done", json!({ "model": "acme/no-emit" })).await.unwrap();
    assert_eq!(done_no_emit.state_patch.get(&quota_mark_key("acme/no-emit")), Some(&None));
    let evs_b = store_b.events_since(0, Some(50)).unwrap();
    assert!(
        evs_b
            .iter()
            .all(|e| e.kind != QUOTA_UPDATED_EVENT && e.kind != EVENT_QUOTA_CLEARED),
        "withheld events.emit must suppress bridged quota events: {evs_b:?}"
    );
    assert_eq!(node_read_calls.load(Ordering::SeqCst), 0);

    peer.close();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}
