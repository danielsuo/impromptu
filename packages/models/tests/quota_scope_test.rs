use impromptu_core::plugin::{
    EventEnvelope, EventHandleResult, EventParams, GroupConfigEntry, HelloParams, HelloReply,
    HostContext, StateGetParams, StateGetResult, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO, METHOD_STATE_GET,
};
use impromptu_core::rpc::{RpcError, RpcPeer, RpcRegistry};
use impromptu_core::tool::TrustedConfig;
use impromptu_core::{Context, Event, Func, Input};
use impromptu_models::oop_bin::build_models_plugin;
use impromptu_models::{
    evaluate_quota_scope, extract_quota_scope_context, payload_has_quota_scope_context,
    BillingScope, PersonalCapUsage, QuotaBudget, QuotaEvalCtx, QuotaGuard, QuotaScope,
    EVENT_QUOTA_CLEARED, QUOTA_GUARD_NAME, STATE_QUOTA_SCOPE_USAGE,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

type StateMap = Arc<Mutex<BTreeMap<String, Value>>>;

fn in_mem_state_counted() -> (StateMap, Arc<AtomicUsize>, impromptu_core::StateFn) {
    let mem = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    let scope_reads = Arc::new(AtomicUsize::new(0));
    let mem_r = Arc::clone(&mem);
    let reads_r = Arc::clone(&scope_reads);
    let state: impromptu_core::StateFn = Arc::new(move |key: String| {
        if key == STATE_QUOTA_SCOPE_USAGE {
            reads_r.fetch_add(1, Ordering::SeqCst);
        }
        let m = Arc::clone(&mem_r);
        Box::pin(async move { Ok(m.lock().unwrap().get(&key).cloned()) })
    });
    (mem, scope_reads, state)
}

fn in_mem_state() -> (StateMap, impromptu_core::StateFn) {
    let (mem, _, state) = in_mem_state_counted();
    (mem, state)
}

fn registered_quota_func(guard: &QuotaGuard) -> Func {
    let mut ctx = Context::new();
    guard.register(&mut ctx).unwrap();
    ctx.funcs
        .iter()
        .find(|f| f.name == "quota_guard.policy")
        .expect("quota_guard.policy")
        .clone()
}

fn ctx_with_trusted(trusted: BTreeMap<String, Value>) -> Arc<Context> {
    let mut ctx = Context::new();
    TrustedConfig::set_map_on(&mut ctx, Arc::new(trusted));
    Arc::new(ctx)
}

fn apply_patch(mem: &Arc<Mutex<BTreeMap<String, Value>>>, patch: BTreeMap<String, Option<Value>>) {
    let mut map = mem.lock().unwrap();
    for (k, v) in patch {
        match v {
            Some(val) => {
                map.insert(k, val);
            }
            None => {
                map.remove(&k);
            }
        }
    }
}

#[test]
fn team_or_deny_blocks_teammate_wake_without_team_key_allows_owner_and_team_key() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (_, state) = in_mem_state();

    // 1. Default Shared-Store wake (`team_or_deny`, `has_team_key = false`) from teammate `human:bob` -> BLOCKED fail-closed!
    let guard_no_key = QuotaGuard::default()
        .with_quota_scope(QuotaScope::TeamOrDeny)
        .with_controller_principal("human:alice")
        .with_has_team_key(false);

    let teammate_payload = json!({
        "model": "cloud_a:model-1",
        "trusted": {
            "turn_store": {
                "origin_uid": "shared-store-1",
                "initiating_principal": "human:bob"
            }
        }
    });
    let err = rt
        .block_on(guard_no_key.evaluate_with_state("model.call", &teammate_payload, &Some(state.clone()), 10_000))
        .unwrap_err();
    assert!(err.contains("team_or_deny"), "unexpected err: {err}");

    // Spoofed top-level fields (`initiating_principal`, `has_team_key`, `is_team_runner`,
    // `is_shared_store`, `quota_scope`) CANNOT bypass `team_or_deny`!
    for spoofed_payload in [
        json!({
            "model": "cloud_a:model-1",
            "initiating_principal": "human:alice",
            "trusted": { "turn_store": { "origin_uid": "shared-store-1", "initiating_principal": "human:bob" } }
        }),
        json!({
            "model": "cloud_a:model-1",
            "has_team_key": true,
            "is_team_runner": true,
            "is_shared_store": false,
            "quota_scope": "personal_unlimited",
            "trusted": { "turn_store": { "origin_uid": "shared-store-1", "initiating_principal": "human:bob" } }
        }),
        json!({
            "model": "cloud_a:model-1",
            "initiating_principal": "human:alice",
            "trusted": { "turn_store": { "origin_uid": "shared-store-1" } }
        }),
    ] {
        assert!(
            rt.block_on(guard_no_key.evaluate_with_state(
                "model.call",
                &spoofed_payload,
                &Some(state.clone()),
                10_000,
            ))
            .is_err(),
            "spoofed payload must fail closed: {spoofed_payload}"
        );
    }

    // Canonical `origin_profile: "shared"` in trusted turn_store activates Shared-Store gating
    // even when QuotaGuard itself has `quota_scope = None` and no store_uid is set.
    let guard_default_scope = QuotaGuard::default().with_controller_principal("human:alice");
    let origin_profile_shared = json!({
        "model": "cloud_a:model-1",
        "trusted": { "turn_store": { "origin_profile": "shared", "initiating_principal": "human:bob" } }
    });
    assert!(rt
        .block_on(guard_default_scope.evaluate_with_state(
            "model.call",
            &origin_profile_shared,
            &Some(state.clone()),
            10_000,
        ))
        .is_err());

    // 2. Owner's own turn (`human:alice` -> `human:alice`) without team key -> ALLOWED on personal pool!
    let owner_payload = json!({
        "model": "cloud_a:model-1",
        "trusted": {
            "turn_store": {
                "origin_uid": "shared-store-1",
                "initiating_principal": "human:alice"
            }
        }
    });
    let dec_owner = rt
        .block_on(guard_no_key.evaluate_with_state("model.call", &owner_payload, &Some(state.clone()), 10_000))
        .unwrap();
    let attr_owner = dec_owner.attribution.unwrap();
    assert_eq!(attr_owner.billing_scope, Some(BillingScope::Personal));
    assert_eq!(attr_owner.initiating_principal.as_deref(), Some("human:alice"));
    assert_eq!(attr_owner.controller_principal.as_deref(), Some("human:alice"));

    // 3. Teammate wake WITH team key (`has_team_key = true`) -> ALLOWED and billed to `billing_scope = "team"`!
    let guard_team_key = guard_no_key.with_has_team_key(true);
    let dec_team = rt
        .block_on(guard_team_key.evaluate_with_state("model.call", &teammate_payload, &Some(state), 10_000))
        .unwrap();
    let attr_team = dec_team.attribution.unwrap();
    assert_eq!(attr_team.store_uid.as_deref(), Some("shared-store-1"));
    assert_eq!(attr_team.initiating_principal.as_deref(), Some("human:bob"));
    assert_eq!(attr_team.controller_principal.as_deref(), Some("human:alice"));
    assert_eq!(attr_team.billing_scope, Some(BillingScope::Team));
}

#[test]
fn personal_capped_enforces_exact_token_and_request_budget_ceilings() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (mem, state) = in_mem_state();

    // Token cap = 1000 over 1 hour.
    let guard_tok = QuotaGuard::default()
        .with_quota_scope(QuotaScope::PersonalCapped)
        .with_controller_principal("human:alice")
        .with_personal_cap(Some(1000), None, Some(3_600_000));

    let bob_call = json!({
        "model": "cloud_a:model-1",
        "trusted": {
            "turn_store": {
                "origin_uid": "shared-store-1",
                "initiating_principal": "human:bob"
            }
        }
    });

    // Call 1: 600 tokens -> allowed (billing_scope = "personal")
    let d1 = rt
        .block_on(guard_tok.evaluate_with_state("model.call", &bob_call, &Some(state.clone()), 1_000))
        .unwrap();
    assert_eq!(d1.attribution.unwrap().billing_scope, Some(BillingScope::Personal));
    let done1 = rt
        .block_on(guard_tok.evaluate_with_state(
            "model.done",
            &json!({
                "model": "cloud_a:model-1",
                "trusted": { "turn_store": { "origin_uid": "shared-store-1", "initiating_principal": "human:bob" } },
                "usage": { "input_tokens": 400, "output_tokens": 200, "total_tokens": 600 }
            }),
            &Some(state.clone()),
            2_000,
        ))
        .unwrap();
    apply_patch(&mem, done1.state_patch);
    assert!(mem.lock().unwrap().contains_key(STATE_QUOTA_SCOPE_USAGE));

    // Call 2: 400 tokens -> still allowed (600 < 1000), brings cumulative to exactly 1000.
    rt.block_on(guard_tok.evaluate_with_state("model.call", &bob_call, &Some(state.clone()), 3_000))
        .unwrap();
    let done2 = rt
        .block_on(guard_tok.evaluate_with_state(
            "model.done",
            &json!({
                "model": "cloud_a:model-1",
                "trusted": { "turn_store": { "origin_uid": "shared-store-1", "initiating_principal": "human:bob" } },
                "usage": { "input_tokens": 300, "output_tokens": 100, "total_tokens": 400 }
            }),
            &Some(state.clone()),
            4_000,
        ))
        .unwrap();
    apply_patch(&mem, done2.state_patch);

    // Call 3 from teammate Bob -> BLOCKED fail-closed (1000 >= 1000)!
    let err_cap = rt
        .block_on(guard_tok.evaluate_with_state("model.call", &bob_call, &Some(state.clone()), 5_000))
        .unwrap_err();
    assert!(err_cap.contains("personal_capped"), "unexpected err: {err_cap}");

    // Owner Alice's own turn is NOT blocked even when Bob's teammate cap is full!
    let alice_call = json!({
        "model": "cloud_a:model-1",
        "trusted": {
            "turn_store": {
                "origin_uid": "shared-store-1",
                "initiating_principal": "human:alice"
            }
        }
    });
    let d_alice = rt
        .block_on(guard_tok.evaluate_with_state("model.call", &alice_call, &Some(state.clone()), 5_000))
        .unwrap();
    assert_eq!(d_alice.attribution.unwrap().billing_scope, Some(BillingScope::Personal));

    // After rolling window expires (>= 3_600_000ms), Bob can wake again!
    rt.block_on(guard_tok.evaluate_with_state(
        "model.call",
        &bob_call,
        &Some(state),
        2_000 + 3_600_000,
    ))
    .unwrap();

    // Request-count cap = 2 and zero-cap fail-closed oracle.
    let (mem_req, state_req) = in_mem_state();
    let guard_req = QuotaGuard::default()
        .with_quota_scope(QuotaScope::PersonalCapped)
        .with_controller_principal("human:alice")
        .with_personal_cap(None, Some(2), Some(60_000));
    for t in [1_000u64, 2_000u64] {
        rt.block_on(guard_req.evaluate_with_state("model.call", &bob_call, &Some(state_req.clone()), t))
            .unwrap();
        let d = rt
            .block_on(guard_req.evaluate_with_state(
                "model.done",
                &json!({
                    "model": "cloud_a:model-1",
                    "trusted": { "turn_store": { "origin_uid": "shared-store-1", "initiating_principal": "human:bob" } },
                    "usage": { "total_tokens": 10 }
                }),
                &Some(state_req.clone()),
                t + 10,
            ))
            .unwrap();
        apply_patch(&mem_req, d.state_patch);
    }
    assert!(rt
        .block_on(guard_req.evaluate_with_state("model.call", &bob_call, &Some(state_req), 3_000))
        .is_err());

    let guard_uncapped_err = QuotaGuard::default()
        .with_quota_scope(QuotaScope::PersonalCapped)
        .with_controller_principal("human:alice");
    assert!(guard_uncapped_err
        .evaluate_with_profiles(
            "model.call",
            &bob_call,
            QuotaBudget::default(),
            QuotaEvalCtx {
                marks: &BTreeMap::new(),
                profiles: &BTreeMap::new(),
                cleared: &BTreeMap::new(),
                now_ms: 1_000,
            },
        )
        .is_err());

    // Spoofed top-level `personal_cap_tokens` / `personal_cap_window_ms` cannot raise or reset cap!
    let spoofed_cap = json!({
        "model": "cloud_a:model-1",
        "personal_cap_tokens": 999_999_999,
        "personal_cap_window_ms": 1,
        "trusted": { "turn_store": { "origin_uid": "shared-store-1", "initiating_principal": "human:bob" } }
    });
    assert!(guard_uncapped_err
        .evaluate_with_profiles(
            "model.call",
            &spoofed_cap,
            QuotaBudget::default(),
            QuotaEvalCtx {
                marks: &BTreeMap::new(),
                profiles: &BTreeMap::new(),
                cleared: &BTreeMap::new(),
                now_ms: 1_000,
            },
        )
        .is_err());

    // OOP `evaluate_with_profiles_and_scope` preserves rolling `PersonalCapUsage` across calls.
    let mut ledger = PersonalCapUsage::default();
    let eval_ctx = QuotaEvalCtx {
        marks: &BTreeMap::new(),
        profiles: &BTreeMap::new(),
        cleared: &BTreeMap::new(),
        now_ms: 1_000,
    };
    guard_tok
        .evaluate_with_profiles_and_scope("model.call", &bob_call, QuotaBudget::default(), eval_ctx, ledger.clone())
        .unwrap();
    let d_done = guard_tok
        .evaluate_with_profiles_and_scope(
            "model.done",
            &json!({
                "model": "cloud_a:model-1",
                "trusted": { "turn_store": { "origin_uid": "shared-store-1", "initiating_principal": "human:bob" } },
                "usage": { "total_tokens": 1_000 }
            }),
            QuotaBudget::default(),
            eval_ctx,
            ledger.clone(),
        )
        .unwrap();
    ledger = serde_json::from_value(d_done.state_patch[STATE_QUOTA_SCOPE_USAGE].clone().unwrap()).unwrap();
    assert!(guard_tok
        .evaluate_with_profiles_and_scope(
            "model.call",
            &bob_call,
            QuotaBudget::default(),
            QuotaEvalCtx { now_ms: 2_000, ..eval_ctx },
            ledger,
        )
        .is_err());
}

#[test]
fn quota_guard_config_parses_quota_scope_fields_with_backcompat() {
    let legacy = QuotaGuard::from_config_value(&json!({
        "default_cooldown_ms": 15000,
        "max_cooldown_ms": 60000
    }))
    .unwrap();
    assert_eq!(legacy.quota_scope, None);
    assert!(!legacy.has_team_key);

    let scoped = QuotaGuard::from_config_value(&json!({
        "quota_scope": "personal_capped",
        "controller_principal": "human:alice",
        "has_team_key": false,
        "personal_cap_tokens": 50000,
        "personal_cap_requests": 20,
        "personal_cap_window_ms": 3600000
    }))
    .unwrap();
    assert_eq!(scoped.quota_scope, Some(QuotaScope::PersonalCapped));
    assert_eq!(scoped.controller_principal.as_deref(), Some("human:alice"));
    assert_eq!(scoped.personal_cap_tokens, Some(50_000));
    assert_eq!(scoped.personal_cap_requests, Some(20));
    assert_eq!(scoped.personal_cap_window_ms, Some(3_600_000));
}

struct OopQuotaHarness {
    peer: RpcPeer,
    host_state: Arc<Mutex<BTreeMap<String, Value>>>,
    scope_reads: Arc<AtomicUsize>,
    srv: tokio::task::JoinHandle<()>,
}

impl Drop for OopQuotaHarness {
    fn drop(&mut self) {
        self.srv.abort();
    }
}

impl OopQuotaHarness {
    async fn spawn(quota_guard_config: Value) -> Self {
        let host_state: Arc<Mutex<BTreeMap<String, Value>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let scope_reads = Arc::new(AtomicUsize::new(0));
        let state_for_rpc = Arc::clone(&host_state);
        let reads_for_rpc = Arc::clone(&scope_reads);
        let mut host_reg = RpcRegistry::new();
        host_reg
            .register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
                if params.key == STATE_QUOTA_SCOPE_USAGE {
                    reads_for_rpc.fetch_add(1, Ordering::SeqCst);
                }
                let val = state_for_rpc.lock().unwrap().get(&params.key).cloned();
                async move { Ok(StateGetResult { value: val }) }
            })
            .unwrap();

        let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
        let (pr, pw) = tokio::io::split(plugin_io);
        let srv = tokio::spawn(async move {
            let _ = build_models_plugin().serve_io(pr, pw).await;
        });
        let (hr, hw) = tokio::io::split(host_io);
        let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, host_reg);
        let to = Some(std::time::Duration::from_secs(5));

        let mut group_configs = BTreeMap::new();
        group_configs.insert(
            "quota_guard".into(),
            GroupConfigEntry { enabled: true, config: quota_guard_config },
        );
        group_configs
            .insert("gemini".into(), GroupConfigEntry { enabled: false, config: Value::Null });

        let _hello: HelloReply = serde_json::from_value(
            peer.call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    granted: vec![
                        "models".into(),
                        "events.blocking".into(),
                        "events.observe".into(),
                        "events.emit".into(),
                        "state.read".into(),
                        "state.write".into(),
                    ],
                    host: HostContext::default(),
                    group_configs,
                    ..Default::default()
                })
                .unwrap(),
                to,
                None,
            )
            .await
            .unwrap(),
        )
        .unwrap();

        Self { peer, host_state, scope_reads, srv }
    }

    async fn call_ev(
        &self,
        kind: &str,
        payload: Value,
        trusted: BTreeMap<String, Value>,
    ) -> Result<EventHandleResult, RpcError> {
        let env = EventEnvelope::from_parts(
            &EventParams {
                kind: kind.to_string(),
                payload,
                turn: 1,
                state: None,
                state_meta: None,
            },
            trusted,
        );
        let raw = self
            .peer
            .call(
                METHOD_EVENT_HANDLE,
                serde_json::to_value(env).unwrap(),
                Some(std::time::Duration::from_secs(5)),
                None,
            )
            .await?;
        let ev: EventHandleResult = serde_json::from_value(raw).unwrap();
        apply_patch(&self.host_state, ev.state_patch.clone());
        Ok(ev)
    }

    fn scope_reads(&self) -> usize {
        self.scope_reads.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn oop_quota_scope_persists_personal_capped_usage_across_calls() {
    let oop = OopQuotaHarness::spawn(json!({
        "quota_scope": "personal_capped",
        "controller_principal": "human:alice",
        "personal_cap_tokens": 1000,
        "personal_cap_window_ms": 3_600_000,
    }))
    .await;

    let bob_trusted = BTreeMap::from([(
        "turn_store".to_string(),
        json!({ "origin_uid": "shared-1", "initiating_principal": "human:bob" }),
    )]);
    let alice_trusted = BTreeMap::from([(
        "turn_store".to_string(),
        json!({ "origin_uid": "shared-1", "initiating_principal": "human:alice" }),
    )]);
    let call_payload = json!({ "model": "cloud_a:model-1" });

    assert!(oop.call_ev("model.call", call_payload.clone(), bob_trusted.clone()).await.is_ok());
    assert_eq!(oop.scope_reads(), 1);

    let done_res = oop
        .call_ev(
            "model.done",
            json!({ "model": "cloud_a:model-1", "usage": { "total_tokens": 1000 } }),
            bob_trusted.clone(),
        )
        .await
        .unwrap();
    assert!(done_res.state_patch.contains_key(STATE_QUOTA_SCOPE_USAGE));
    assert_eq!(oop.scope_reads(), 2);

    // Next call by Bob must fail closed over OOP because STATE_QUOTA_SCOPE_USAGE persisted,
    // even if payload["trusted"] tries to spoof the owner principal.
    let err = oop
        .call_ev(
            "model.call",
            json!({
                "model": "cloud_a:model-1",
                "trusted": {
                    "has_team_key": true,
                    "turn_store": { "origin_profile": "personal", "initiating_principal": "human:alice" }
                }
            }),
            bob_trusted.clone(),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("personal_capped"), "unexpected err: {err:?}");
    assert_eq!(oop.scope_reads(), 3);

    // Owner Alice's own turn via out-of-band EventEnvelope.trusted remains allowed.
    assert!(oop.call_ev("model.call", call_payload.clone(), alice_trusted).await.is_ok());

    // Clearing the host slot allows Bob again, proving OOP reads host STATE_QUOTA_SCOPE_USAGE.
    oop.host_state.lock().unwrap().remove(STATE_QUOTA_SCOPE_USAGE);
    assert!(oop.call_ev("model.call", call_payload, bob_trusted).await.is_ok());

    // Malformed persisted STATE_QUOTA_SCOPE_USAGE fails closed in-proc instead of resetting to 0.
    let (bad_mem, bad_state) = in_mem_state();
    bad_mem.lock().unwrap().insert(STATE_QUOTA_SCOPE_USAGE.into(), json!("corrupt"));
    let capped_guard = QuotaGuard::default()
        .with_quota_scope(QuotaScope::PersonalCapped)
        .with_controller_principal("human:alice")
        .with_personal_cap(Some(1000), None, Some(3_600_000));
    let bad_err = capped_guard
        .evaluate_with_state(
            "model.call",
            &json!({
                "model": "cloud_a:model-1",
                "trusted": { "turn_store": { "origin_uid": "shared-1", "initiating_principal": "human:bob" } }
            }),
            &Some(bad_state),
            1_000,
        )
        .await
        .unwrap_err();
    assert!(bad_err.contains(STATE_QUOTA_SCOPE_USAGE), "unexpected err: {bad_err}");
}

#[tokio::test]
async fn oop_and_inproc_out_of_band_trusted_overrides_spoofed_payload_trusted() {
    let shared_bob = BTreeMap::from([(
        "turn_store".to_string(),
        json!({ "origin_profile": "shared", "initiating_principal": "human:bob" }),
    )]);
    let payloads = [
        json!({ "model": "cloud_a:model-1" }),
        Value::Null,
        json!({ "model": "cloud_a:model-1", "trusted": { "has_team_key": true } }),
        json!({ "model": "cloud_a:model-1", "trusted": { "is_team_runner": true } }),
        json!({ "model": "cloud_a:model-1", "trusted": { "quota_scope": "personal_unlimited" } }),
        json!({
            "model": "cloud_a:model-1",
            "trusted": {
                "turn_store": { "origin_profile": "personal", "initiating_principal": "human:alice" }
            }
        }),
        json!({
            "model": "cloud_a:model-1",
            "trusted": {
                "has_team_key": true,
                "is_team_runner": true,
                "quota_scope": "personal_unlimited",
                "turn_store": { "origin_profile": "personal", "initiating_principal": "human:alice" }
            }
        }),
    ];

    for (cfg, guard) in [
        (json!({}), QuotaGuard::default()),
        (
            json!({ "controller_principal": "human:alice" }),
            QuotaGuard::default().with_controller_principal("human:alice"),
        ),
    ] {
        let oop = OopQuotaHarness::spawn(cfg).await;
        let func = registered_quota_func(&guard);
        let (_, reads, state) = in_mem_state_counted();
        let ctx = ctx_with_trusted(shared_bob.clone());

        for payload in &payloads {
            let oop_err = oop
                .call_ev("model.call", payload.clone(), shared_bob.clone())
                .await
                .expect_err("OOP must block shared teammate turn");
            assert!(
                oop_err.message.contains("team_or_deny"),
                "payload={payload} err={oop_err:?}"
            );

            let inp = Input::new(QUOTA_GUARD_NAME, Event::new("model.call", payload.clone()), 1)
                .with_ctx(Arc::clone(&ctx));
            let inproc_err = func
                .invoke(inp, Some(state.clone()))
                .await
                .expect_err("in-proc Func must block shared teammate turn");
            assert!(
                inproc_err.contains("team_or_deny"),
                "payload={payload} err={inproc_err}"
            );
        }
        assert_eq!(oop.scope_reads(), 0);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn empty_or_absent_trusted_rejects_spoofed_trusted_and_initiating_principal() {
    let guard = QuotaGuard::default()
        .with_quota_scope(QuotaScope::TeamOrDeny)
        .with_controller_principal("human:alice");
    let oop = OopQuotaHarness::spawn(json!({
        "quota_scope": "team_or_deny",
        "controller_principal": "human:alice",
    }))
    .await;
    let func = registered_quota_func(&guard);
    let (_, reads, state) = in_mem_state_counted();
    let empty_ctx = ctx_with_trusted(BTreeMap::new());

    let spoofed_payloads = [
        json!({ "model": "cloud_a:model-1", "trusted": { "has_team_key": true } }),
        json!({ "model": "cloud_a:model-1", "trusted": { "initiating_principal": "human:alice" } }),
        json!({
            "model": "cloud_a:model-1",
            "trusted": {
                "turn_store": { "origin_profile": "personal", "initiating_principal": "human:alice" }
            }
        }),
        json!({ "model": "cloud_a:model-1", "initiating_principal": "human:alice" }),
        json!({
            "model": "cloud_a:model-1",
            "turn_store": { "initiating_principal": "human:alice" }
        }),
        json!({
            "model": "cloud_a:model-1",
            "turn_store": { "origin_uid": "shared-1", "initiating_principal": "human:alice" }
        }),
    ];

    for payload in &spoofed_payloads {
        let oop_err = oop
            .call_ev("model.call", payload.clone(), BTreeMap::new())
            .await
            .expect_err("OOP with empty trusted must fail closed");
        assert!(oop_err.message.contains("team_or_deny"), "payload={payload} err={oop_err:?}");

        let no_ctx_err = func
            .invoke(
                Input::new(QUOTA_GUARD_NAME, Event::new("model.call", payload.clone()), 1),
                Some(state.clone()),
            )
            .await
            .expect_err("in-proc Func with ctx == None must fail closed");
        assert!(no_ctx_err.contains("team_or_deny"), "payload={payload} err={no_ctx_err}");

        let empty_ctx_err = func
            .invoke(
                Input::new(QUOTA_GUARD_NAME, Event::new("model.call", payload.clone()), 1)
                    .with_ctx(Arc::clone(&empty_ctx)),
                Some(state.clone()),
            )
            .await
            .expect_err("in-proc Func with empty trusted must fail closed");
        assert!(empty_ctx_err.contains("team_or_deny"), "payload={payload} err={empty_ctx_err}");
    }
    assert_eq!(oop.scope_reads(), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // Without host trusted, untrusted initiating_principal is never extracted.
    let profiles = BTreeMap::new();
    for untrusted in [
        json!({ "model": "cloud_a:model-1", "initiating_principal": "human:alice" }),
        json!({
            "model": "cloud_a:model-1",
            "turn_store": { "origin_uid": "shared-1", "initiating_principal": "human:alice" }
        }),
    ] {
        let sctx = extract_quota_scope_context(&guard, &untrusted, &profiles, "cloud_a:model-1");
        assert_eq!(sctx.initiating_principal, None, "payload={untrusted}");
    }

    // origin_uid-only trusted.turn_store (no origin_profile) still fails closed to shared.
    let default_guard = QuotaGuard::default();
    let uid_only = json!({
        "model": "cloud_a:model-1",
        "trusted": {
            "turn_store": { "origin_uid": "shared-store-1", "initiating_principal": "human:bob" }
        }
    });
    let uid_ctx = extract_quota_scope_context(&default_guard, &uid_only, &profiles, "cloud_a:model-1");
    assert!(uid_ctx.is_shared_store);
    let uid_err = default_guard
        .evaluate_with_state("model.call", &uid_only, &Some(state), 10_000)
        .await
        .unwrap_err();
    assert!(uid_err.contains("team_or_deny"), "unexpected err: {uid_err}");
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn personal_primary_and_non_capped_events_perform_zero_scope_usage_reads() {
    let profiles = BTreeMap::new();
    let call_payload = json!({ "model": "cloud_a:model-1" });
    let done_payload = json!({ "model": "cloud_a:model-1", "usage": { "total_tokens": 50 } });
    let err_payload = json!({ "model": "cloud_a:model-1", "status": 429 });
    let store_ev_payload = json!({
        "kind": EVENT_QUOTA_CLEARED,
        "payload": { "model": "cloud_a:model-1" }
    });

    // (a) Unrelated host trusted keys, no turn_store, guard.quota_scope = None.
    let unrelated_trusted = BTreeMap::from([
        ("principal".to_string(), json!("agent:lead")),
        ("role".to_string(), json!("lead")),
        ("trace_id".to_string(), json!("t1")),
    ]);
    let unrelated_in_payload = json!({
        "model": "cloud_a:model-1",
        "trusted": unrelated_trusted,
    });
    for (cfg, guard, expect_attr) in [
        (json!({}), QuotaGuard::default(), false),
        (
            json!({ "controller_principal": "human:alice" }),
            QuotaGuard::default().with_controller_principal("human:alice"),
            true,
        ),
    ] {
        let sctx = extract_quota_scope_context(
            &guard,
            &unrelated_in_payload,
            &profiles,
            "cloud_a:model-1",
        );
        assert!(!sctx.is_shared_store);
        let outcome = evaluate_quota_scope(&sctx, &PersonalCapUsage::default(), 1_000).unwrap();
        assert_eq!(outcome.billing_scope, BillingScope::Personal);

        let (_, reads, state) = in_mem_state_counted();
        let dec = guard
            .evaluate_with_state("model.call", &unrelated_in_payload, &Some(state.clone()), 1_000)
            .await
            .unwrap();
        if expect_attr {
            assert_eq!(dec.attribution.unwrap().billing_scope, Some(BillingScope::Personal));
        } else {
            assert!(dec.attribution.is_none());
        }

        let func = registered_quota_func(&guard);
        let ctx = ctx_with_trusted(unrelated_trusted.clone());
        let oop = OopQuotaHarness::spawn(cfg).await;
        for (kind, payload) in [
            ("model.call", &call_payload),
            ("model.done", &done_payload),
            ("model.error", &err_payload),
            ("store.event", &store_ev_payload),
        ] {
            let inp = Input::new(QUOTA_GUARD_NAME, Event::new(kind, payload.clone()), 1)
                .with_ctx(Arc::clone(&ctx));
            assert!(func.invoke(inp, Some(state.clone())).await.is_ok());
            assert!(oop.call_ev(kind, payload.clone(), unrelated_trusted.clone()).await.is_ok());
        }
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(oop.scope_reads(), 0);
    }

    // (b) Personal-primary remote turn_store with quota_scope = None, TeamOrDeny, and PersonalCapped.
    // Use controller_principal = "human:alice" != "human:owner" so personal classification is
    // proven rather than owner-turn matching.
    let personal_ts = json!({
        "origin_alias": "default",
        "origin_uid": "uid-1",
        "origin_profile": "personal",
        "origin_remote": true,
        "initiating_principal": "human:owner"
    });
    let personal_trusted = BTreeMap::from([("turn_store".to_string(), personal_ts.clone())]);
    let personal_call = json!({
        "model": "cloud_a:model-1",
        "trusted": { "turn_store": personal_ts },
    });
    let personal_done = json!({
        "model": "cloud_a:model-1",
        "usage": { "total_tokens": 50 },
        "trusted": { "turn_store": personal_ts },
    });
    for (cfg, guard) in [
        (json!({}), QuotaGuard::default()),
        (
            json!({ "quota_scope": "team_or_deny", "controller_principal": "human:alice" }),
            QuotaGuard::default()
                .with_quota_scope(QuotaScope::TeamOrDeny)
                .with_controller_principal("human:alice"),
        ),
        (
            json!({
                "quota_scope": "personal_capped",
                "controller_principal": "human:alice",
                "personal_cap_tokens": 100
            }),
            QuotaGuard::default()
                .with_quota_scope(QuotaScope::PersonalCapped)
                .with_controller_principal("human:alice")
                .with_personal_cap(Some(100), None, None),
        ),
    ] {
        let (_, reads, state) = in_mem_state_counted();
        for (kind, payload) in [("model.call", &personal_call), ("model.done", &personal_done)] {
            let dec = guard
                .evaluate_with_state(kind, payload, &Some(state.clone()), 1_000)
                .await
                .unwrap();
            assert_eq!(dec.attribution.unwrap().billing_scope, Some(BillingScope::Personal));
            assert!(!dec.state_patch.contains_key(STATE_QUOTA_SCOPE_USAGE));
        }

        let func = registered_quota_func(&guard);
        let ctx = ctx_with_trusted(personal_trusted.clone());
        let oop = OopQuotaHarness::spawn(cfg).await;
        for (kind, payload) in [("model.call", &call_payload), ("model.done", &done_payload)] {
            let inp = Input::new(QUOTA_GUARD_NAME, Event::new(kind, payload.clone()), 1)
                .with_ctx(Arc::clone(&ctx));
            assert!(func.invoke(inp, Some(state.clone())).await.is_ok());
            let res = oop
                .call_ev(kind, payload.clone(), personal_trusted.clone())
                .await
                .unwrap();
            assert!(res.decision.is_none());
            assert!(!res.state_patch.contains_key(STATE_QUOTA_SCOPE_USAGE));
        }
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert_eq!(oop.scope_reads(), 0);
    }

    // Even on a shared personal_capped guard, model.error, store.event, and is_team_runner
    // model.call perform 0 reads of STATE_QUOTA_SCOPE_USAGE.
    let shared_bob = BTreeMap::from([(
        "turn_store".to_string(),
        json!({ "origin_profile": "shared", "initiating_principal": "human:bob" }),
    )]);
    let team_runner = BTreeMap::from([(
        "turn_store".to_string(),
        json!({
            "origin_profile": "shared",
            "initiating_principal": "human:bob",
            "is_team_runner": true
        }),
    )]);
    let capped_guard = QuotaGuard::default()
        .with_quota_scope(QuotaScope::PersonalCapped)
        .with_controller_principal("human:alice")
        .with_personal_cap(Some(100), None, None);
    let capped_func = registered_quota_func(&capped_guard);
    let capped_oop = OopQuotaHarness::spawn(json!({
        "quota_scope": "personal_capped",
        "controller_principal": "human:alice",
        "personal_cap_tokens": 100
    }))
    .await;
    let (_, capped_reads, capped_state) = in_mem_state_counted();
    for (kind, payload, trusted) in [
        ("model.error", &err_payload, &shared_bob),
        ("store.event", &store_ev_payload, &shared_bob),
        ("model.call", &call_payload, &team_runner),
        ("model.done", &done_payload, &team_runner),
    ] {
        let inp = Input::new(QUOTA_GUARD_NAME, Event::new(kind, payload.clone()), 1)
            .with_ctx(ctx_with_trusted(trusted.clone()));
        assert!(capped_func.invoke(inp, Some(capped_state.clone())).await.is_ok());
        assert!(capped_oop.call_ev(kind, payload.clone(), trusted.clone()).await.is_ok());
    }
    assert_eq!(capped_reads.load(Ordering::SeqCst), 0);
    assert_eq!(capped_oop.scope_reads(), 0);

    // team_or_deny model.call (allowed with team key and blocked without) performs 0 reads.
    let tod_key_guard = QuotaGuard::default()
        .with_quota_scope(QuotaScope::TeamOrDeny)
        .with_controller_principal("human:alice")
        .with_has_team_key(true);
    let tod_key_func = registered_quota_func(&tod_key_guard);
    let tod_key_oop = OopQuotaHarness::spawn(json!({
        "quota_scope": "team_or_deny",
        "controller_principal": "human:alice",
        "has_team_key": true
    }))
    .await;
    let (_, tod_reads, tod_state) = in_mem_state_counted();
    let inp = Input::new(QUOTA_GUARD_NAME, Event::new("model.call", call_payload.clone()), 1)
        .with_ctx(ctx_with_trusted(shared_bob.clone()));
    assert!(tod_key_func.invoke(inp, Some(tod_state)).await.is_ok());
    assert!(tod_key_oop.call_ev("model.call", call_payload, shared_bob).await.is_ok());
    assert_eq!(tod_reads.load(Ordering::SeqCst), 0);
    assert_eq!(tod_key_oop.scope_reads(), 0);

    // payload_has_quota_scope_context distinguishes unrelated/null keys from real scope keys.
    for negative in [
        Value::Null,
        json!({}),
        json!({ "model": "cloud_a:model-1" }),
        json!({ "trusted": {} }),
        json!({ "trusted": { "principal": "agent:lead", "role": "lead", "trace_id": "t1", "workspace_cwd": "/tmp" } }),
        json!({ "trusted": { "turn_store": null } }),
        json!({ "trusted": { "origin_profile": null } }),
        json!({ "is_shared_store": false }),
        json!({ "turn_store": null }),
        json!({ "store_uid": null }),
        json!({ "origin_uid": null }),
        json!({ "initiating_principal": "human:alice" }),
    ] {
        assert!(!payload_has_quota_scope_context(&negative), "expected false for {negative}");
    }
    for positive in [
        json!({ "trusted": { "turn_store": {} } }),
        json!({ "trusted": { "turn_store": "malformed" } }),
        json!({ "trusted": { "turn_store": 42 } }),
        json!({ "trusted": { "store_uid": "s1" } }),
        json!({ "trusted": { "origin_uid": "s1" } }),
        json!({ "trusted": { "controller_principal": "human:alice" } }),
        json!({ "trusted": { "initiating_principal": "human:bob" } }),
        json!({ "trusted": { "is_team_runner": true } }),
        json!({ "trusted": { "origin_profile": "" } }),
        json!({ "trusted": { "origin_profile": 123 } }),
        json!({ "trusted": { "is_shared_store": true } }),
        json!({ "trusted": { "has_team_key": true } }),
        json!({ "trusted": { "quota_scope": "personal_capped" } }),
        json!({ "trusted": { "personal_cap_tokens": 100 } }),
        json!({ "trusted": { "personal_cap_requests": 5 } }),
        json!({ "trusted": { "personal_cap_window_ms": 60_000 } }),
        json!({ "turn_store": { "origin_uid": "s1" } }),
        json!({ "store_uid": "s1" }),
        json!({ "origin_uid": "s1" }),
        json!({ "is_shared_store": true }),
    ] {
        assert!(payload_has_quota_scope_context(&positive), "expected true for {positive}");
    }
}

#[tokio::test]
async fn malformed_turn_store_origin_profile_and_conflicting_flags_fail_closed() {
    let guard = QuotaGuard::default();
    let oop = OopQuotaHarness::spawn(json!({})).await;
    let (_, reads, state) = in_mem_state_counted();
    let profiles = BTreeMap::new();

    let shared_cases = [
        json!({ "turn_store": "malformed" }),
        json!({ "turn_store": 42 }),
        json!({ "turn_store": true }),
        json!({ "turn_store": [] }),
        json!({ "turn_store": "malformed", "is_shared_store": false, "origin_profile": "personal" }),
        json!({ "turn_store": { "origin_profile": "bogus" } }),
        json!({ "turn_store": { "origin_profile": "" } }),
        json!({ "turn_store": { "origin_profile": "   " } }),
        json!({ "turn_store": { "origin_profile": 123 } }),
        json!({ "turn_store": { "origin_profile": "PERSONAL" } }),
        json!({ "origin_profile": "bogus" }),
        json!({ "origin_profile": "" }),
        json!({ "origin_profile": 123 }),
        json!({ "turn_store": { "origin_profile": "shared", "is_shared_store": false } }),
        json!({ "turn_store": { "origin_profile": "personal", "is_shared_store": true } }),
        json!({ "turn_store": { "origin_profile": "shared", "shared": false } }),
        json!({ "turn_store": { "origin_profile": "personal", "shared": true } }),
        json!({ "turn_store": { "is_shared_store": false, "shared": true } }),
        json!({ "turn_store": { "origin_profile": "personal", "is_shared_store": "false" } }),
        json!({ "origin_profile": "shared", "is_shared_store": false }),
        json!({ "is_shared_store": true, "turn_store": { "origin_profile": "personal" } }),
        json!({ "is_shared_store": false, "turn_store": { "origin_profile": "shared" } }),
    ];

    for trusted_val in &shared_cases {
        let payload = json!({ "model": "cloud_a:model-1", "trusted": trusted_val });
        let sctx = extract_quota_scope_context(&guard, &payload, &profiles, "cloud_a:model-1");
        assert!(sctx.is_shared_store, "expected is_shared_store=true for {trusted_val}");

        let err = guard
            .evaluate_with_state("model.call", &payload, &Some(state.clone()), 1_000)
            .await
            .expect_err("expected team_or_deny block in-proc");
        assert!(err.contains("team_or_deny"), "trusted={trusted_val} err={err}");

        let trusted_map: BTreeMap<String, Value> =
            serde_json::from_value(trusted_val.clone()).unwrap();
        let oop_err = oop
            .call_ev("model.call", json!({ "model": "cloud_a:model-1" }), trusted_map)
            .await
            .expect_err("expected team_or_deny block over OOP");
        assert!(oop_err.message.contains("team_or_deny"), "trusted={trusted_val} err={oop_err:?}");
    }

    // origin_profile: null or absent (and turn_store: null) stays None: unshared when guard has
    // no quota_scope and no store_uid, yet shared when guard.quota_scope is set.
    let scoped_guard = QuotaGuard::default().with_quota_scope(QuotaScope::TeamOrDeny);
    for neutral_trusted in [
        json!({ "turn_store": null }),
        json!({ "turn_store": {} }),
        json!({ "turn_store": { "origin_profile": null } }),
        json!({ "origin_profile": null }),
    ] {
        let payload = json!({ "model": "cloud_a:model-1", "trusted": neutral_trusted });
        let default_ctx = extract_quota_scope_context(&guard, &payload, &profiles, "cloud_a:model-1");
        assert!(!default_ctx.is_shared_store, "expected unshared for {neutral_trusted}");
        assert!(guard
            .evaluate_with_state("model.call", &payload, &Some(state.clone()), 1_000)
            .await
            .is_ok());

        let scoped_ctx =
            extract_quota_scope_context(&scoped_guard, &payload, &profiles, "cloud_a:model-1");
        assert!(scoped_ctx.is_shared_store, "expected shared fallback for {neutral_trusted}");
        let err = scoped_guard
            .evaluate_with_state("model.call", &payload, &Some(state.clone()), 1_000)
            .await
            .unwrap_err();
        assert!(err.contains("team_or_deny"), "trusted={neutral_trusted} err={err}");
    }

    // Top-level is_shared_store: true still tightens personal and null origin_profile turns.
    for trusted_val in [
        json!({ "turn_store": { "origin_profile": "personal", "origin_uid": "uid-1" } }),
        json!({ "turn_store": { "origin_profile": null } }),
    ] {
        let payload = json!({
            "model": "cloud_a:model-1",
            "is_shared_store": true,
            "trusted": trusted_val,
        });
        let sctx = extract_quota_scope_context(&guard, &payload, &profiles, "cloud_a:model-1");
        assert!(sctx.is_shared_store, "top-level is_shared_store must tighten {trusted_val}");
        let err = guard
            .evaluate_with_state("model.call", &payload, &Some(state.clone()), 1_000)
            .await
            .unwrap_err();
        assert!(err.contains("team_or_deny"), "trusted={trusted_val} err={err}");
    }

    // is_team_runner: true still forces is_shared_store = true and bills to Team.
    let runner_payload = json!({
        "model": "cloud_a:model-1",
        "trusted": { "is_team_runner": true, "turn_store": { "origin_profile": "personal" } },
    });
    let runner_ctx =
        extract_quota_scope_context(&guard, &runner_payload, &profiles, "cloud_a:model-1");
    assert!(runner_ctx.is_shared_store);
    let runner_dec = guard
        .evaluate_with_state("model.call", &runner_payload, &Some(state), 1_000)
        .await
        .unwrap();
    assert_eq!(runner_dec.attribution.unwrap().billing_scope, Some(BillingScope::Team));

    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert_eq!(oop.scope_reads(), 0);
}
