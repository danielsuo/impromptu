//! Behavioral tests for [`ModelMeta`], [`ModelProbe`], [`QuotaProfile`], [`QuotaSnapshot`], and [`QuotaGuard`].

use impromptu_core::state::Caller;
use impromptu_models::{
    apply_catalog_delta, model_to_ui_json, query_quota_profiles_and_snapshots,
    upsert_models_for_provider, CapabilityValue, CatalogDelta, GuardrailAxis, GuardrailAxisKind,
    GuardrailCompleteness, Model, ModelEndpoint, ModelMeta, ModelProbe, PoolHealthSignals,
    QuotaConstraint, QuotaPoolKind, QuotaProfile, SharingScope, UnavailableReason,
    UnmeteredReason, COARSE_QUOTA_STALE_AFTER_MS, DEFAULT_QUOTA_STALE_AFTER_MS,
};

fn seed_quota_profiles(
    store: &impromptu_store::Store,
    caller: &Caller,
    profiles: Vec<QuotaProfile>,
) {
    for p in profiles {
        let provider = p.provider.clone();
        let discovered_at_ms = p.updated_ms;
        apply_catalog_delta(
            store,
            caller,
            &CatalogDelta {
                provider,
                discovered_at_ms,
                quota_profiles: vec![p],
                ..Default::default()
            },
        )
        .unwrap();
    }
}

fn list_quota_profiles(store: &impromptu_store::Store) -> Vec<QuotaProfile> {
    query_quota_profiles_and_snapshots(store, None, None, false, 0).unwrap().0
}
use serde_json::json;

fn rolling_profile(
    bucket_key: &str,
    provider: &str,
    surface: &str,
    remaining_fraction: Option<f64>,
    limit_units: Option<f64>,
    reset_at_ms: Option<i64>,
    updated_ms: i64,
) -> QuotaProfile {
    let constraints = match (remaining_fraction, limit_units, reset_at_ms) {
        (None, None, None) => vec![],
        _ => vec![QuotaConstraint::RollingBudget {
            id: "default".into(),
            window_ms: 3_600_000,
            unit: "req".into(),
            remaining_fraction,
            remaining_units: match (remaining_fraction, limit_units) {
                (Some(rf), Some(lim)) if rf.is_finite() && lim.is_finite() && lim >= 0.0 => {
                    Some(rf.clamp(0.0, 1.0) * lim)
                }
                _ => None,
            },
            limit_units,
            reset_at_ms,
            burn_pct_per_hr: None,
            eta_to_exhaust_ms: None,
            scopes_sharing_cap: vec![],
        }],
    };
    QuotaProfile {
        bucket_key: bucket_key.into(),
        provider: provider.into(),
        surface: surface.into(),
        bucket_id: bucket_key.rsplit_once(':').map_or(bucket_key, |(_, r)| r).into(),
        rollup_group: None,
        display_name: bucket_key.into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints,
        health_signals: None,
        meta: None,
    }
}

#[test]
fn model_meta_quota_profiles_and_bounded_snapshot_history() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("test");
    let now_ms = 1_796_200_000_000i64;
    let secret = ["sk", "-proj-", "QuotaSecretToken123456789"].join("");

    // 1. ModelMeta + ModelProbe round-trip, unknown-key preservation, and secret redaction.
    let meta = ModelMeta {
        bucket_key: Some("openai:shared".into()),
        surface: Some("prod".into()),
        aliases: vec!["fast-default".into()],
        rewrites: vec!["legacy-m -> m-pro".into()],
        dropped_from: vec!["old-pool".into()],
        in_config: true,
        cost_summary: Some("1x base weight".into()),
        cost_shorthand: Some("1x".into()),
        cost_weights: Some(json!({ "input": 1.0, "debug_auth": format!("Bearer {secret}") })),
        probes: vec![ModelProbe {
            target: "prod".into(),
            status: "429".into(),
            http_status: Some(429),
            latency_ms: Some(84),
            detail: Some(format!("Authorization: Bearer {secret}")),
            probed_at_ms: Some(now_ms),
        }],
        ..Default::default()
    };
    let model = Model {
        id: "openai/m-pro".into(),
        provider: "openai".into(),
        meta: json!({ "custom_note": "keep-me" }),
        ..Default::default()
    }
    .with_typed_meta(&meta);
    upsert_models_for_provider(&store, &caller, "openai", &[model], now_ms).unwrap();

    let saved = store.table_get_versioned::<Model>("openai/m-pro").unwrap().unwrap().record;
    assert_eq!(saved.meta["custom_note"], json!("keep-me"));
    let decoded = saved.typed_meta();
    assert_eq!(decoded.bucket_key.as_deref(), Some("openai:shared"));
    assert_eq!(decoded.surface.as_deref(), Some("prod"));
    assert_eq!(decoded.aliases, vec!["fast-default"]);
    assert_eq!(decoded.rewrites, vec!["legacy-m -> m-pro"]);
    assert_eq!(decoded.dropped_from, vec!["old-pool"]);
    assert!(decoded.in_config);
    assert_eq!(decoded.cost_shorthand.as_deref(), Some("1x"));
    assert_eq!(decoded.probes.len(), 1);
    assert_eq!(decoded.probes[0].http_status, Some(429));
    assert!(!format!("{:?}", decoded).contains(&secret));

    let updated_meta =
        ModelMeta { in_config: false, surface: Some("daily".into()), ..Default::default() };
    let mut updated_model = saved;
    updated_model.set_typed_meta(&updated_meta);
    assert_eq!(updated_model.meta["custom_note"], json!("keep-me"));
    let redecoded = updated_model.typed_meta();
    assert!(!redecoded.in_config);
    assert!(redecoded.aliases.is_empty());
    assert_eq!(redecoded.surface.as_deref(), Some("daily"));
}

#[test]
fn model_endpoint_provenance_redacts_and_promotes_to_ui_json() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("sync");
    let meta = ModelMeta {
        surface: Some("managed".into()),
        in_config: true,
        endpoints: vec![ModelEndpoint {
            surface: Some("prod".into()),
            url: Some("https://api.example.com/v1?key=AIzaSySecretToken1234567890".into()),
            transport: Some("http-sse".into()),
            project: Some("sample-project".into()),
            target_id: Some("M526".into()),
            backing_model: Some("backing-model-a".into()),
            serving_path: Some("/serving/path-a".into()),
            config_path: Some("config/models.toml".into()),
            config_line: Some(42),
            config_url: Some("https://source.example.com/config/models.toml#L42".into()),
            status: Some("resolved".into()),
            detail: Some("bearer sk-secret1234567890abcdef".into()),
        }],
        ..Default::default()
    };
    let mut row = Model {
        id: "example:model-a".into(),
        provider: "example".into(),
        display_name: "Example Model A".into(),
        status: "ready".into(),
        ..Default::default()
    };
    meta.merge_into(&mut row.meta);
    upsert_models_for_provider(&store, &caller, "example", &[row], 1_700_000_000_000).unwrap();

    let saved = store.table_query_versioned::<Model>(impromptu_core::state::TableQuery::new()).unwrap();
    assert_eq!(saved.len(), 1);
    let parsed_meta = ModelMeta::from_value(&saved[0].record.meta);
    assert_eq!(parsed_meta.endpoints.len(), 1);
    let ep = &parsed_meta.endpoints[0];
    assert_eq!(ep.target_id.as_deref(), Some("M526"));
    assert_eq!(ep.config_line, Some(42));
    assert!(!ep.url.as_deref().unwrap().contains("AIzaSySecretToken"));
    assert!(!ep.detail.as_deref().unwrap().contains("sk-secret"));

    let ui = model_to_ui_json(&saved[0], 1_700_000_000_000);
    assert_eq!(ui["endpoints"].as_array().map(Vec::len), Some(1));
    assert_eq!(ui["endpoints"][0]["backing_model"], "backing-model-a");
    assert_eq!(ui["endpoints"][0]["serving_path"], "/serving/path-a");
}

#[test]
fn upsert_models_for_provider_preserves_enrichment_meta_when_omitted() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("sync");
    let now_ms = 1_796_600_000_000i64;
    let enriched = Model {
        id: "slot-1-high".into(),
        provider: "example".into(),
        display_name: "Slot 1 High".into(),
        status: "live".into(),
        available: true,
        meta: json!({
            "surface": "example:prod",
            "slot_family": "slot-1",
            "slot_label": "Slot 1 · Pro",
            "slot_tier": "Pro",
            "serving_path": "/serving/slot-1",
            "guardrail_bounds": { "status": "ok", "endpoint": "/serving/slot-1" },
            "source_links": [{ "label": "Config", "kind": "config", "path": "a/b" }],
            "my_usage": { "w1h": { "requests": 42 } }
        }),
        ..Default::default()
    };
    upsert_models_for_provider(&store, &caller, "example", &[enriched], now_ms).unwrap();

    // Bare provider refresh omits enrichment keys -> must preserve them while updating status/surface.
    let bare_refresh = Model {
        id: "slot-1-high".into(),
        provider: "example".into(),
        display_name: "Slot 1 High".into(),
        status: "live".into(),
        available: true,
        quota_pct: Some(88.5),
        meta: json!({ "surface": "example:daily", "cost_shorthand": "1.0x" }),
        ..Default::default()
    };
    upsert_models_for_provider(&store, &caller, "example", &[bare_refresh], now_ms + 1_000)
        .unwrap();

    let saved = store.table_query_versioned::<Model>(impromptu_core::state::TableQuery::new()).unwrap();
    assert_eq!(saved.len(), 1);
    let m = &saved[0].record;
    assert_eq!(m.quota_pct, Some(88.5));
    assert_eq!(m.meta["surface"], "example:daily");
    assert_eq!(m.meta["cost_shorthand"], "1.0x");
    assert_eq!(m.meta["slot_family"], "slot-1");
    assert_eq!(m.meta["serving_path"], "/serving/slot-1");
    assert_eq!(m.meta["guardrail_bounds"]["status"], "ok");
    assert_eq!(m.meta["my_usage"]["w1h"]["requests"], 42);
    assert_eq!(m.meta["source_links"][0]["label"], "Config");
}


#[tokio::test]
async fn consolidated_models_groups_independent_disable_and_strict_config() {
    use impromptu_core::plugin::{
        EventParams, GroupConfigEntry, HelloParams, HelloReply, PluginManifest,
        CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_models::oop_bin::build_models_plugin;
    use impromptu_models::QuotaGuard;
    use impromptu_core::plugin::EventHandleResult;
    use std::collections::BTreeMap;

    let manifest: PluginManifest =
        toml::from_str(include_str!("../plugin.toml")).expect("packages/models/plugin.toml");
    let group_names: Vec<&str> = manifest.groups.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(group_names, vec!["models", "quota_guard"]);

    // Returns `(HelloReply, 429_event_result)` for a given `group_configs` toggle map.
    async fn hello_and_probe(
        group_configs: BTreeMap<String, GroupConfigEntry>,
    ) -> (HelloReply, EventHandleResult) {
        let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
        let (pr, pw) = tokio::io::split(plugin_io);
        let srv = tokio::spawn(async move {
            let _ = build_models_plugin().serve_io(pr, pw).await;
        });
        let (hr, hw) = tokio::io::split(host_io);
        let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, RpcRegistry::new());
        let to = Some(std::time::Duration::from_secs(5));
        let hello: HelloReply = serde_json::from_value(
            peer.call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    granted: vec![
                        "models".into(),
                        "net.http".into(),
                        "events.blocking".into(),
                        "events.observe".into(),
                        "events.emit".into(),
                        "store".into(),
                    ],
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
        let probe: EventHandleResult = serde_json::from_value(
            peer.call(
                METHOD_EVENT_HANDLE,
                serde_json::to_value(EventParams {
                    kind: "model.error".into(),
                    payload: json!({"model": "acme/m1", "status": 429, "retry_after_ms": 10_000}),
                    turn: 1,
                    state: None,
                    state_meta: None,
                })
                .unwrap(),
                to,
                None,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        drop(peer);
        srv.abort();
        (hello, probe)
    }

    // 1. Default: provider-neutral `models` (`echo` provider) + `quota_guard` active, zero bundled `gemini`.
    let (r1, p1) = hello_and_probe(BTreeMap::new()).await;
    assert_eq!(
        r1.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        vec!["models"],
        "provider-neutral models plugin registers only `models` (gemini lives in peer packages/gemini)"
    );
    assert!(!r1.tools.iter().any(|t| t.name == "gemini_discover"));
    assert!(!p1.emit.is_empty() && !p1.state_patch.is_empty(), "quota_guard must stay active");

    // 2. `[plugins.quota_guard] enabled = false`: disables `quota_guard` interception (zero emit,
    //    zero cooldown state_patch on 429) while keeping `models` active.
    let (r2, p2) =
        hello_and_probe(BTreeMap::from([("quota_guard".into(), GroupConfigEntry::disabled())]))
            .await;
    assert_eq!(r2.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), vec!["models"]);
    assert!(p2.emit.is_empty() && p2.state_patch.is_empty(), "quota_guard must not intercept");

    // 3. `[plugins.models] enabled = false`: disables `models` cleanly without panic or dangling
    //    `models` provider / `advisor` while `quota_guard` stays active.
    let (r3, p3) =
        hello_and_probe(BTreeMap::from([("models".into(), GroupConfigEntry::disabled())])).await;
    assert!(r3.models.is_empty());
    assert!(!r3.tools.iter().any(|t| t.name == "advisor"));
    assert!(!p3.emit.is_empty() && !p3.state_patch.is_empty(), "quota_guard must stay active");

    // 4. Strict fail-closed rejection of malformed `QuotaGuard` config values.
    assert!(QuotaGuard::from_config_value(&json!({"default_cooldown_ms": "fast"})).is_err());
    assert!(QuotaGuard::from_config_value(
        &json!({"default_cooldown_ms": 60_000, "max_cooldown_ms": 1_000})
    )
    .is_err());
}

#[tokio::test] // allow_core_test
async fn oop_quota_guard_cleared_watermark_unblocks_pre_clear_bucket_and_candidate() {
    use impromptu_core::plugin::{
        EventParams, GroupConfigEntry, HelloParams, HelloReply, HostContext, StateGetParams,
        StateGetResult, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
        METHOD_STATE_GET,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_models::oop_bin::build_models_plugin_with_host;
    use impromptu_models::{upsert_models_for_provider, Model};
    use impromptu_core::state::epoch_now_ms;
    use impromptu_store::open_store_path;
    use impromptu_core::plugin::EventHandleResult;
    use impromptu_core::agent::model::StepDecision;
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let store_path = tmp.path().join("store.db");
    let store = open_store_path(&store_path).unwrap();
    let caller = store.default_caller().clone();
    let t0 = epoch_now_ms() - 2_000;
    let t0_u64 = u64::try_from(t0).unwrap();

    // Persist two exhausted pre-clear `QuotaProfile` rows (`updated_ms = t0`, future reset).
    for key in ["acme:primary", "acme:secondary"] {
        let mut qp = rolling_profile(key, "acme", "api", Some(0.0), None, Some(t0 + 300_000), t0);
        qp.bucket_id = key.into();
        seed_quota_profiles(&store, &caller, vec![qp]);
    }
    upsert_models_for_provider(
        &store,
        &caller,
        "acme",
        &["acme:primary", "acme:secondary"]
            .into_iter()
            .map(|key| Model {
                id: key.into(),
                provider: "acme".into(),
                bucket_id: Some(key.into()),
                meta: json!({"bucket_key": key}),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
        t0,
    )
    .unwrap();

    // Back host `state/get` with an in-memory map updated from every `EventHandleResult.state_patch`.
    let host_state: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let state_for_rpc = Arc::clone(&host_state);
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
            let val = state_for_rpc.lock().unwrap().get(&params.key).cloned();
            async move { Ok(StateGetResult { value: val }) }
        })
        .unwrap();

    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_io);
    let srv = tokio::spawn(async move {
        let _ = build_models_plugin_with_host(std::sync::Arc::new(
            impromptu_store::tools::DefaultPluginStoreHost,
        ))
        .serve_io(pr, pw)
        .await;
    });
    let (hr, hw) = tokio::io::split(host_io);
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, host_reg);
    let to = Some(std::time::Duration::from_secs(5));

    let mut group_configs = BTreeMap::new();
    group_configs.insert(
        "quota_guard".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({
                "candidates": ["acme:primary", "acme:secondary"],
                "park_on_exhausted": true,
            }),
        },
    );
    group_configs.insert("gemini".into(), GroupConfigEntry { enabled: false, config: Value::Null });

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
                    "store".into(),
                ],
                host: HostContext {
                    store_target: Some(store_path.to_string_lossy().into_owned()),
                    ..Default::default()
                },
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

    let send_ev = |kind: &str, payload: Value| {
        let peer = peer.clone();
        let hs = Arc::clone(&host_state);
        let kind = kind.to_string();
        async move {
            let res: EventHandleResult = serde_json::from_value(
                peer.call(
                    METHOD_EVENT_HANDLE,
                    serde_json::to_value(EventParams {
                        kind,
                        payload,
                        turn: 1,
                        state: None,
                        state_meta: None,
                    })
                    .unwrap(),
                    to,
                    None,
                )
                .await
                .unwrap(),
            )
            .unwrap();
            let mut st = hs.lock().unwrap();
            for (k, v) in &res.state_patch {
                match v {
                    Some(val) => {
                        st.insert(k.clone(), val.clone());
                    }
                    None => {
                        st.remove(k);
                    }
                }
            }
            res
        }
    };

    // Before `quota.cleared`: both candidates exhausted -> `model.call` parks.
    let pre = send_ev("model.call", json!({"model": "acme:primary"})).await;
    assert!(
        matches!(
            pre.decision.as_ref().map(|v| serde_json::from_value::<StepDecision>(v.clone()).unwrap()),
            Some(StepDecision::Park(_))
        ),
        "expected Park before quota.cleared, got {:?}",
        pre.decision
    );

    // Clear `acme:secondary` at `t0 + 1_000` -> `acme:primary` fails over to `acme:secondary`
    // (proving `pick_healthy_candidate` honors per-candidate cleared watermarks in OOP).
    let _ = send_ev(
        "quota.cleared",
        json!({"model": "acme:secondary", "cleared_at_ms": t0_u64 + 1_000}),
    )
    .await;
    let switched = send_ev("model.call", json!({"model": "acme:primary"})).await;
    assert!(switched.decision.is_none(), "expected failover, got {:?}", switched.decision);
    assert_eq!(
        switched
            .state_patch
            .get("model_hint")
            .and_then(|v| v.as_ref())
            .and_then(|v| v["model"].as_str()),
        Some("acme:secondary")
    );

    // Clear `acme:primary` at `t0 + 1_000` -> direct `model.call` on `acme:primary` proceeds
    // without re-parking on the pre-clear `QuotaBucket` or rewriting `model_hint`.
    let _ =
        send_ev("quota.cleared", json!({"model": "acme:primary", "cleared_at_ms": t0_u64 + 1_000}))
            .await;
    let post = send_ev("model.call", json!({"model": "acme:primary"})).await;
    assert!(post.decision.is_none(), "expected unblocked call, got {:?}", post.decision);
    assert!(
        !post.state_patch.contains_key("model_hint"),
        "acme:primary must not switch once cleared: {:?}",
        post.state_patch
    );

    drop(peer);
    srv.abort();
}

#[tokio::test] // allow_core_test
async fn oop_models_group_config_avoids_reserved_cmd_preserves_exec_and_reloads_atomically() {
    use impromptu_core::plugin::{
        ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, HelloParams, HelloReply,
        HostContext, PluginManifest, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD,
        METHOD_PLUGIN_HELLO, PLUGIN_POLICY_KEYS,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_models::oop_bin::build_models_plugin;
    use impromptu_core::agent::{Message, ModelCompleteParams, ModelCompleteResult, METHOD_MODEL_COMPLETE};
    use serde_json::Value;
    use std::collections::BTreeMap;

    // 1. Schema hygiene: zero host-reserved `PLUGIN_POLICY_KEYS` in any `[[groups]]` schema, and
    //    `gemini` schema bounds match `GeminiGroupConfig::validate`.
    let manifest: PluginManifest =
        toml::from_str(include_str!("../plugin.toml")).expect("packages/models/plugin.toml");
    for grp in &manifest.groups {
        let props = grp
            .config_schema
            .as_ref()
            .and_then(|s| s.get("properties"))
            .and_then(Value::as_object)
            .unwrap();
        for reserved in PLUGIN_POLICY_KEYS {
            assert!(
                !props.contains_key(*reserved),
                "group '{}' schema collides with host-reserved key '{reserved}'",
                grp.name
            );
        }
    }
    let models_props =
        manifest.groups[0].config_schema.as_ref().unwrap()["properties"].as_object().unwrap();
    assert!(models_props.contains_key("exec_cmd"));
    let guard_props =
        manifest.groups[1].config_schema.as_ref().unwrap()["properties"].as_object().unwrap();
    assert!(guard_props.contains_key("default_cooldown_ms"));

    // 2. `[models].cmd` `Exec` runtime MUST NOT be shadowed with `Echo` when `[plugins.models]`
    //    only configures `default`, while `exec_cmd` cleanly overrides it.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[models]\ncmd = \"printf '{\\\"text\\\":\\\"FROM_BASE_EXEC\\\"}'\"\ntimeout_secs = 10\n",
    )
    .unwrap();

    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_io);
    let srv = tokio::spawn(async move {
        let _ = build_models_plugin().serve_io(pr, pw).await;
    });
    let (hr, hw) = tokio::io::split(host_io);
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, RpcRegistry::new());
    let to = Some(std::time::Duration::from_secs(5));

    let mut init_groups = BTreeMap::new();
    init_groups.insert(
        "models".into(),
        GroupConfigEntry { enabled: true, config: json!({"default": "echo"}) },
    );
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
                ],
                host: HostContext { config_path: Some(cfg_path), ..Default::default() },
                group_configs: init_groups,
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

    let complete = |model: &str| {
        let peer = peer.clone();
        let model = model.to_string();
        async move {
            serde_json::from_value::<ModelCompleteResult>(
                peer.stream(
                    METHOD_MODEL_COMPLETE,
                    serde_json::to_value(ModelCompleteParams {
                        model,
                        messages: vec![Message::user("ping")],
                        tool_specs: vec![],
                        stream: false,
                        effort: None,
                    })
                    .unwrap(),
                    to,
                    None,
                    |_| Ok(()),
                )
                .await
                .unwrap(),
            )
            .unwrap()
        }
    };

    let base_res = complete("echo").await;
    assert_eq!(base_res.reply.text, "FROM_BASE_EXEC");

    // 3. Failed `config/reload` (`-32602` in `quota_guard`) is atomic: does NOT commit an earlier
    //    `models.exec_cmd` mutation in the same reload call.
    let mut bad_reload = BTreeMap::new();
    bad_reload.insert(
        "models".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"exec_cmd": "printf '{\"text\":\"HALF_APPLIED\"}'"}),
        },
    );
    bad_reload.insert(
        "quota_guard".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"default_cooldown_ms": 60_000, "max_cooldown_ms": 100}),
        },
    );
    let err = peer
        .call(
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: bad_reload,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .expect_err("invalid quota_guard must fail config/reload");
    assert_eq!(err.code, -32602);
    assert_eq!(
        complete("echo").await.reply.text,
        "FROM_BASE_EXEC",
        "failed config/reload must not leave models group half-applied"
    );

    // 4. Valid `exec_cmd` reload applies cleanly.
    let mut ok_reload = BTreeMap::new();
    ok_reload.insert(
        "models".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"exec_cmd": "printf '{\"text\":\"FROM_GROUP_EXEC\"}'"}),
        },
    );
    let _: ConfigReloadResult = serde_json::from_value(
        peer.call(
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: ok_reload,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(complete("echo").await.reply.text, "FROM_GROUP_EXEC");

    // 5. All-groups-disabled reload leaves zero active event subscriptions.
    let mut none_enabled = BTreeMap::new();
    none_enabled.insert("models".into(), GroupConfigEntry { enabled: false, config: Value::Null });
    none_enabled
        .insert("quota_guard".into(), GroupConfigEntry { enabled: false, config: Value::Null });
    let none_res: ConfigReloadResult = serde_json::from_value(
        peer.call(
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: none_enabled,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(none_res.events.is_empty(), "expected no events when both groups disabled");

    drop(peer);
    srv.abort();
}

#[test]
fn quota_profile_round_trip_catalog_delta_and_strict_validation() {
    use impromptu_models::CatalogHealthEvent;

    let tmp = tempfile::tempdir().unwrap();
    let s = impromptu_store::open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = s.default_caller().clone();
    let now_ms: i64 = 1_800_000_000_000;

    let mut metered = rolling_profile(
        "acme:pro",
        "acme",
        "api",
        Some(0.75),
        Some(1000.0),
        Some(now_ms + 3_600_000),
        now_ms,
    );
    metered.health_signals = Some(PoolHealthSignals {
        errors_429: CapabilityValue::reported(0, now_ms),
        errors_429_tracked: true,
        user_quota_429_count_1h: Some(0),
        user_quota_429_pct_1h: Some(0.0),
        ..Default::default()
    });

    let slot = QuotaProfile {
        bucket_key: "slot:shared-alpha".into(),
        provider: "foundry".into(),
        surface: "prod".into(),
        bucket_id: "shared-alpha".into(),
        rollup_group: None,
        display_name: "Shared Alpha".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        stale_after_ms: 300_000,
        updated_ms: now_ms - 1_000,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![QuotaConstraint::SharedPoolGuardrail {
            id: "shared-alpha".into(),
            window_ms: 300_000,
            sample_ts_ms: Some(now_ms - 1_000),
            require_overload: true,
            endpoint_overloaded: Some(true),
            overload_error_rate: None,
            clamp_hours: Some(1.0),
            upstream_lag_ms: None,
            volume_floor_met: Some(true),
            would_trigger: Some(true),
            completeness: GuardrailCompleteness::UpstreamOnly,
            axes: vec![GuardrailAxis::from_series(
                GuardrailAxisKind::Qps,
                Some("req/s".into()),
                CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                CapabilityValue::reported(3.0, now_ms - 1_000),
                CapabilityValue::reported(10.0, now_ms - 1_000),
                Some(0.25),
                Some(0.5),
            )],
        }],
        health_signals: Some(PoolHealthSignals {
            errors_429: CapabilityValue::reported(3, now_ms - 1_000),
            errors_429_tracked: true,
            user_quota_429_count_1h: Some(3),
            ..Default::default()
        }),
        meta: None,
    };

    let mut untracked =
        rolling_profile("cli:harness", "cli", "cli", None, None, None, now_ms - 960_000);
    untracked.errors_429_tracked = false;
    untracked.stale_after_ms = 3_600_000;

    apply_catalog_delta(
        &s,
        &caller,
        &CatalogDelta {
            provider: "foundry".into(),
            discovered_at_ms: now_ms,
            quota_profiles: vec![metered, slot, untracked],
            health_events: vec![CatalogHealthEvent {
                provider: "foundry".into(),
                model_id: "foundry/alpha".into(),
                ts_ms: now_ms + 600,
                is_429: true,
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();

    let by_key: std::collections::BTreeMap<String, QuotaProfile> = list_quota_profiles(&s)
        .into_iter()
        .map(|p| (p.bucket_key.clone(), p))
        .collect();
    assert!(!by_key["acme:pro"].is_stale_at(now_ms + DEFAULT_QUOTA_STALE_AFTER_MS));
    assert!(by_key["acme:pro"].is_stale_at(now_ms + DEFAULT_QUOTA_STALE_AFTER_MS + 1));
    assert_eq!(by_key["slot:shared-alpha"].pool_kind, QuotaPoolKind::Slot);
    assert_eq!(by_key["slot:shared-alpha"].sharing_scope, SharingScope::SharedPool);
    assert!(by_key["slot:shared-alpha"].is_stale_at(now_ms + 300_000));
    assert!(!by_key["cli:harness"].errors_429_tracked);
    assert!(!by_key["cli:harness"].is_stale_at(now_ms));
    assert!(by_key["cli:harness"].is_stale_at(now_ms + COARSE_QUOTA_STALE_AFTER_MS));

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(
            rolling_profile("bad:frac", "p", "s", Some(bad), None, None, now_ms)
                .normalized()
                .is_err(),
            "expected error for {bad}"
        );
    }
    let clamped =
        rolling_profile("ok:clamp", "p", "s", Some(1.5), None, None, now_ms).normalized().unwrap();
    assert_eq!(clamped.min_remaining_fraction_at(now_ms), Some(1.0));
}

#[tokio::test]
async fn decoupled_quota_guard_normalized_store_predispatch_reset_and_429_tracking() {
    use impromptu_core::{Context, Event, Input, Output};
    use impromptu_models::Model as StoreModel;
    use impromptu_models::{QuotaGuard, EVENT_TRACE_QUOTA_COOLDOWN, QUOTA_GUARD_NAME};
    use impromptu_core::agent::model::StepDecision;

    let tmp = tempfile::tempdir().unwrap();
    let s = impromptu_store::open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = s.default_caller().clone();
    let now_ms = i64::try_from(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(),
    )
    .unwrap();

    let register_pair = |model: &str, provider: &str, profile: QuotaProfile| {
        let bkey = profile.bucket_key.clone();
        seed_quota_profiles(&s, &caller, vec![profile]);
        let meta_val =
            serde_json::to_value(ModelMeta { bucket_key: Some(bkey), ..Default::default() })
                .unwrap();
        let sm = StoreModel {
            id: model.into(),
            provider: provider.into(),
            meta: meta_val,
            ..Default::default()
        };
        s.table_put(&caller, &sm, None, false).unwrap();
    };

    register_pair(
        "acme/alpha",
        "acme",
        rolling_profile("acme:daily", "acme", "api", Some(0.0), None, Some(now_ms + 45_000), now_ms),
    );
    register_pair(
        "acme/recovered",
        "acme",
        rolling_profile(
            "acme:reset-passed",
            "acme",
            "api",
            Some(0.0),
            None,
            Some(now_ms - 1_000),
            now_ms - 2_000,
        ),
    );
    let mut guarded_slot = rolling_profile(
        "slot:foundry-1",
        "foundry",
        "prod",
        Some(0.40),
        None,
        Some(now_ms + 20_000),
        now_ms,
    );
    guarded_slot.pool_kind = QuotaPoolKind::Slot;
    guarded_slot.sharing_scope = SharingScope::SharedPool;
    guarded_slot.constraints.push(QuotaConstraint::SharedPoolGuardrail {
        id: "foundry-1".into(),
        window_ms: 300_000,
        sample_ts_ms: Some(now_ms),
        require_overload: true,
        endpoint_overloaded: Some(true),
        overload_error_rate: None,
        clamp_hours: None,
        upstream_lag_ms: None,
        volume_floor_met: Some(true),
        would_trigger: Some(true),
        completeness: GuardrailCompleteness::UpstreamOnly,
        axes: vec![],
    });
    register_pair("foundry/slot-1", "foundry", guarded_slot);

    let mut untracked =
        rolling_profile("cli:pool", "cli", "cli", Some(0.0), None, Some(now_ms + 30_000), now_ms);
    untracked.errors_429_tracked = false;
    register_pair("cli/beta", "cli", untracked);

    let guard = QuotaGuard::default().with_store(s.clone()).with_cooldown_ms(15_000, 120_000);
    let mut ctx = Context::new();
    guard.register(&mut ctx).unwrap();
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.name == "quota_guard.policy")
        .expect("quota_guard.policy")
        .clone();
    let call_guard = |ev: Event| {
        let f = func.clone();
        async move { f.invoke(Input::new(QUOTA_GUARD_NAME, ev, 1), None).await.unwrap() }
    };

    let out_a: Output = call_guard(Event::new("model.call", json!({"model": "acme/alpha"}))).await;
    assert!(matches!(out_a.extensions.get::<StepDecision>().as_deref(), Some(StepDecision::Park(_))));
    let ev_a = out_a.emit.iter().find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN).expect("trace");
    assert_eq!(ev_a.payload["bucket_key"], "acme:daily");
    assert_eq!(ev_a.payload["error_kind"], "bucket_exhausted");
    assert_eq!(ev_a.payload["errors_429_tracked"], true);
    assert_eq!(ev_a.payload["pre_dispatch"], true);
    assert!(ev_a.payload.get("status").is_none());
    assert!(ev_a.payload.get("errors_429").is_none());

    let out_429: Output =
        call_guard(Event::new("model.error", json!({"model": "acme/alpha", "status": 429}))).await;
    let ev_429 =
        out_429.emit.iter().find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN).expect("429 trace");
    assert_eq!(ev_429.payload["status"], 429);
    assert_eq!(ev_429.payload["errors_429_tracked"], true);
    assert_eq!(ev_429.payload["errors_429"], 1);

    let out_b: Output =
        call_guard(Event::new("model.call", json!({"model": "acme/recovered"}))).await;
    assert!(out_b.extensions.get::<StepDecision>().is_none(), "post-reset stale 0% sample must not block");
    assert!(out_b.emit.is_empty());

    let out_c: Output =
        call_guard(Event::new("model.call", json!({"model": "foundry/slot-1"}))).await;
    assert!(matches!(out_c.extensions.get::<StepDecision>().as_deref(), Some(StepDecision::Park(_))));
    let ev_c = out_c.emit.iter().find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN).expect("trace");
    assert_eq!(ev_c.payload["error_kind"], "shared_guardrail");
    assert_eq!(ev_c.payload["pool_kind"], "slot");
    assert_eq!(ev_c.payload["slot_id"], "foundry-1");
    assert_eq!(ev_c.payload["guardrail_triggered"], true);
    assert!(ev_c.payload.get("errors_429").is_none());

    let out_d: Output = call_guard(Event::new("model.call", json!({"model": "cli/beta"}))).await;
    assert!(matches!(out_d.extensions.get::<StepDecision>().as_deref(), Some(StepDecision::Park(_))));
    assert!(out_d.emit.is_empty());
    let out_d_err: Output =
        call_guard(Event::new("model.error", json!({"model": "cli/beta", "status": 429}))).await;
    let ev_d = out_d_err.emit.iter().find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN).unwrap();
    assert_eq!(ev_d.payload["errors_429_tracked"], false);
    assert!(ev_d.payload.get("errors_429").is_none());
}

#[test]
fn profile_guardrail_freshness_link_scheme_and_gemini_nan_capacity() {
    use impromptu_store::open_store_path;

    let tmp = tempfile::tempdir().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = store.default_caller().clone();
    let t0: i64 = 1_800_000_000_000;
    let mut slot = QuotaProfile {
        bucket_key: "slot:slot-a".into(),
        provider: "acme".into(),
        surface: "api".into(),
        bucket_id: "slot-a".into(),
        rollup_group: None,
        display_name: "Slot A".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: t0,
        errors_429_tracked: true,
        circuit_open_until_ms: Some(t0 + 120_000),
        constraints: vec![QuotaConstraint::SharedPoolGuardrail {
            id: "slot-a".into(),
            window_ms: 300_000,
            sample_ts_ms: Some(t0),
            require_overload: false,
            endpoint_overloaded: None,
            overload_error_rate: None,
            clamp_hours: Some(1.0),
            upstream_lag_ms: None,
            volume_floor_met: Some(true),
            would_trigger: Some(true),
            completeness: GuardrailCompleteness::UpstreamOnly,
            axes: vec![],
        }],
        health_signals: None,
        meta: None,
    };
    apply_catalog_delta(
        &store,
        &caller,
        &CatalogDelta {
            provider: "acme".into(),
            discovered_at_ms: t0,
            quota_profiles: vec![slot.clone()],
            ..Default::default()
        },
    )
    .unwrap();

    // Clear `circuit_open_until_ms` while advancing `updated_ms` by 5m: guardrail clamp anchors
    // to `sample_ts_ms + 1h` (`t0 + 1h`), NOT `t_touch + 1h`.
    let t_touch = t0 + 300_000;
    slot.circuit_open_until_ms = None;
    slot.updated_ms = t_touch;
    apply_catalog_delta(
        &store,
        &caller,
        &CatalogDelta {
            provider: "acme".into(),
            discovered_at_ms: t_touch,
            quota_profiles: vec![slot],
            ..Default::default()
        },
    )
    .unwrap();
    let row = list_quota_profiles(&store).pop().unwrap();
    assert_eq!(row.circuit_open_until_ms, None);
    assert_eq!(row.pool_kind, QuotaPoolKind::Slot);
    assert_eq!(row.routing_block_until_ms(t_touch, 60_000), Some(t0 + 3_600_000));

    // At `t0 + 20m` (> 15m `stale_after_ms`), stale `sample_ts_ms = t0` guardrail no longer blocks.
    let mut touched_late = row;
    touched_late.updated_ms = t0 + 19 * 60_000;
    assert_eq!(touched_late.routing_block_until_ms(t0 + 20 * 60_000, 60_000), None);

}

#[test]
fn effective_headroom_fraction_tightest_profile_selection_and_solo_preset_quota_guard() {
    use impromptu_core::pkg::runtime::parse_toml_str;
    use impromptu_models::policy::{
        read_normalized_store_profiles, QuotaBudget, QuotaEvalCtx, QuotaGuard,
        EVENT_TRACE_QUOTA_COOLDOWN,
    };
    use std::collections::BTreeMap;

    let now_ms = 1_797_900_000_000i64;
    let approx = |got: Option<f64>, want: f64| {
        let v = got.unwrap_or_else(|| panic!("expected Some({want}), got None"));
        assert!((v - want).abs() < 1e-9, "expected {want}, got {v}");
    };
    let fresh_headroom = |p: &QuotaProfile| -> Option<f64> {
        (!p.is_stale_at(now_ms)).then(|| p.min_remaining_fraction_at(now_ms)).flatten()
    };

    let unmetered = QuotaProfile {
        bucket_key: "prov:unmetered".into(),
        provider: "prov".into(),
        surface: String::new(),
        bucket_id: "unmetered".into(),
        rollup_group: None,
        display_name: "Unmetered".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: now_ms,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![QuotaConstraint::Unmetered {
            id: "default".into(),
            reason: UnmeteredReason::DynamicSharedQuota,
        }],
        health_signals: None,
        meta: None,
    };
    assert_eq!(fresh_headroom(&unmetered), None);

    let expired = rolling_profile(
        "prov:expired",
        "prov",
        "api",
        Some(0.0),
        None,
        Some(now_ms - 1_000),
        now_ms - 2_000,
    );
    assert_eq!(fresh_headroom(&expired), None);

    let stale = rolling_profile(
        "prov:stale",
        "prov",
        "api",
        Some(0.05),
        None,
        None,
        now_ms - DEFAULT_QUOTA_STALE_AFTER_MS - 1,
    );
    assert_eq!(fresh_headroom(&stale), None);

    // Multi-constraint profile selects the tightest fresh constraint across RollingBudget (0.80)
    // and SharedPoolGuardrail axes (qps 0.25 headroom vs uncached_input_tps 0.20 headroom).
    let mut multi = rolling_profile(
        "slot:shared-a",
        "prov",
        "prov:prod",
        Some(0.80),
        None,
        Some(now_ms + 300_000),
        now_ms,
    );
    multi.pool_kind = QuotaPoolKind::Slot;
    multi.sharing_scope = SharingScope::SharedPool;
    multi.bucket_id = "shared-a".into();
    multi.constraints.push(QuotaConstraint::SharedPoolGuardrail {
        id: "shared-a".into(),
        window_ms: 300_000,
        sample_ts_ms: Some(now_ms),
        require_overload: true,
        endpoint_overloaded: Some(false),
        overload_error_rate: None,
        clamp_hours: None,
        upstream_lag_ms: None,
        volume_floor_met: Some(true),
        would_trigger: Some(false),
        completeness: GuardrailCompleteness::UpstreamOnly,
        axes: vec![
            GuardrailAxis::from_series(
                GuardrailAxisKind::Qps,
                Some("req/s".into()),
                CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                CapabilityValue::reported(3.0, now_ms),
                CapabilityValue::reported(16.0, now_ms),
                Some(0.25),
                Some(1.0),
            ),
            GuardrailAxis::from_series(
                GuardrailAxisKind::UncachedInputTps,
                Some("tok/s".into()),
                CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                CapabilityValue::reported(80.0, now_ms),
                CapabilityValue::reported(400.0, now_ms),
                Some(0.25),
                Some(10.0),
            ),
        ],
    });
    approx(fresh_headroom(&multi), 0.20);
    assert_eq!(multi.routing_block_until_ms(now_ms, 30_000), None);

    // `read_normalized_store_profiles` prefers the tightest metered profile (`slot:shared-a`)
    // over an unmetered primary profile when neither is blocking.
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("test");
    let model = Model {
        id: "shared-a-high".into(),
        provider: "prov".into(),
        bucket_id: Some("internal".into()),
        ..Default::default()
    }
    .with_typed_meta(&ModelMeta {
        bucket_key: Some("prov:internal".into()),
        slot_id: Some("shared-a".into()),
        ..Default::default()
    });
    upsert_models_for_provider(&store, &caller, "prov", &[model], now_ms).unwrap();
    let mut prov_internal = unmetered;
    prov_internal.bucket_key = "prov:internal".into();
    prov_internal.bucket_id = "internal".into();
    seed_quota_profiles(&store, &caller, vec![prov_internal, multi.clone()]);
    let resolved = read_normalized_store_profiles(
        Some(&store),
        &["shared-a-high".to_string()],
        now_ms as u64,
        30_000,
    );
    assert_eq!(resolved.get("shared-a-high").unwrap().bucket_key, "slot:shared-a");

    // Blocking profile reports 0.0 headroom and enriches `trace.quota_cooldown` with `headroom_fraction`.
    multi.circuit_open_until_ms = Some(now_ms + 45_000);
    approx(fresh_headroom(&multi), 0.0);
    assert_eq!(multi.routing_block_until_ms(now_ms, 30_000), Some(now_ms + 45_000));
    let mut profiles = BTreeMap::new();
    profiles.insert("shared-a-high".to_string(), multi);
    let empty_marks = BTreeMap::new();
    let empty_cleared = BTreeMap::new();
    let dec = QuotaGuard::default()
        .evaluate_with_profiles(
            "model.call",
            &json!({ "model": "shared-a-high" }),
            QuotaBudget::default(),
            QuotaEvalCtx {
                marks: &empty_marks,
                profiles: &profiles,
                cleared: &empty_cleared,
                now_ms: now_ms as u64,
            },
        )
        .unwrap();
    assert!(dec.is_park());
    let trace = dec
        .emit
        .iter()
        .find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN)
        .expect("trace.quota_cooldown emitted");
    assert_eq!(trace.payload["headroom_fraction"], json!(0.0));

    // Checked-in `specs/user-docs.md` solo preset `[plugins.quota_guard]` parses strictly.
    let doc = include_str!("../../../specs/user-docs.md");
    let marker = "```toml\n# solo-tight-budget.toml\n";
    let start = doc.find(marker).expect("solo-tight-budget.toml block in specs/user-docs.md")
        + "```toml\n".len();
    let end = doc[start..].find("\n```").expect("closing fence") + start;
    let preset: serde_json::Value = parse_toml_str(&doc[start..end]).unwrap();
    let qg = QuotaGuard::from_config_value(&preset["plugins"]["quota_guard"]).unwrap();
    assert_eq!(qg.default_cooldown_ms, 60_000);
    assert_eq!(qg.max_cooldown_ms, 600_000);
    assert!(qg.park_on_exhausted);
    assert_eq!(qg.max_total_tokens, Some(2_000_000));
    assert!((qg.warn_at_ratio - 0.75).abs() < 1e-9);
}

#[test]
fn guardrail_axis_unavailable_pool_total_preserves_none_remaining_fraction() {
    let now_ms = 1_800_000_000_000_i64;
    // Share-based axis with unavailable pool_total and usage well above min_floor must NOT
    // collapse its ceiling to min_floor (which would report 0.0 remaining / exhausted).
    let unavail_axis = GuardrailAxis::from_series(
        GuardrailAxisKind::Qps,
        Some("req/s".into()),
        CapabilityValue::reported(5.0, now_ms),
        CapabilityValue::unavailable(UnavailableReason::StaleOrUnreachable),
        CapabilityValue::unavailable(UnavailableReason::StaleOrUnreachable),
        Some(0.25),
        Some(1.0),
    );
    assert_eq!(unavail_axis.effective_ceiling(), None);
    assert_eq!(unavail_axis.proximity(), None);

    let profile = QuotaProfile {
        bucket_key: "slot:shared-a".into(),
        provider: "prov".into(),
        surface: "prod".into(),
        bucket_id: "shared-a".into(),
        display_name: "Shared A".into(),
        sharing_scope: SharingScope::SharedPool,
        pool_kind: QuotaPoolKind::Slot,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: now_ms,
        constraints: vec![QuotaConstraint::SharedPoolGuardrail {
            id: "shared_guardrail".into(),
            window_ms: 300_000,
            sample_ts_ms: Some(now_ms),
            require_overload: true,
            endpoint_overloaded: None,
            overload_error_rate: None,
            clamp_hours: None,
            upstream_lag_ms: None,
            volume_floor_met: None,
            would_trigger: None,
            completeness: GuardrailCompleteness::LocalOnly,
            axes: vec![unavail_axis],
        }],
        ..Default::default()
    }
    .normalized()
    .unwrap();
    assert_eq!(profile.min_remaining_fraction_at(now_ms), None);
    let snaps = impromptu_models::snapshots_from_profile(&profile);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].pool_total, None);
    assert_eq!(snaps[0].remaining_fraction, None);
    assert_eq!(snaps[0].limit_units, None);

    // Lagging zero pool while actively sending traffic (mine > 0, share > 0) stays unknown
    // rather than collapsing to min_floor; a truly idle zero pool (mine == 0) keeps min_floor.
    let lagging_zero_pool = GuardrailAxis::from_series(
        GuardrailAxisKind::InputTps,
        Some("tok/s".into()),
        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
        CapabilityValue::reported(20_000.0, now_ms),
        CapabilityValue::reported(0.0, now_ms),
        Some(0.25),
        Some(25_000.0),
    );
    assert_eq!(lagging_zero_pool.effective_ceiling(), None);
    assert_eq!(lagging_zero_pool.proximity(), None);

    let idle_zero_pool = GuardrailAxis::from_series(
        GuardrailAxisKind::InputTps,
        Some("tok/s".into()),
        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
        CapabilityValue::reported(0.0, now_ms),
        CapabilityValue::reported(0.0, now_ms),
        Some(0.25),
        Some(25_000.0),
    );
    assert_eq!(idle_zero_pool.effective_ceiling(), Some(25_000.0));
    assert_eq!(idle_zero_pool.proximity(), Some(0.0));

    // Pure static floor (no share component) still applies when pool_total is unavailable.
    let static_floor = GuardrailAxis::from_series(
        GuardrailAxisKind::Qps,
        Some("req/s".into()),
        CapabilityValue::reported(1.0, now_ms),
        CapabilityValue::unavailable(UnavailableReason::ProviderDoesNotReport),
        CapabilityValue::unavailable(UnavailableReason::ProviderDoesNotReport),
        None,
        Some(2.0),
    );
    assert_eq!(static_floor.effective_ceiling(), Some(2.0));

    // Known positive pool computes max(min_floor, limit_share * max(pool_total, mine)).
    let known_pool = GuardrailAxis::from_series(
        GuardrailAxisKind::Qps,
        Some("req/s".into()),
        CapabilityValue::reported(5.0, now_ms),
        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
        CapabilityValue::reported(100.0, now_ms),
        Some(0.25),
        Some(1.0),
    );
    assert_eq!(known_pool.effective_ceiling(), Some(25.0));
    assert!((known_pool.proximity().unwrap() - 0.2).abs() < 1e-9);
}

#[test]
fn load_declarative_virtual_models_validates_and_propagates_errors() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.toml");
    assert!(impromptu_models::load_declarative_virtual_models(&missing).unwrap().is_empty());

    let cfg = dir.path().join("config.toml");
    std::fs::write(
        &cfg,
        r#"
[models]
default = "pool-worker"
quota_dial = "custom"

[[models.virtual]]
id = "pool-worker"
candidates = ["pool-a-high", "pool-b-high"]
sticky = "branch_sticky"
sharded = true
shard_count = 2
"#,
    )
    .unwrap();
    let map = impromptu_models::load_declarative_virtual_models(&cfg).unwrap();
    let vm = map.get("pool-worker").expect("pool-worker loaded");
    assert_eq!(vm.candidates, vec!["pool-a-high", "pool-b-high"]);
    assert!(vm.sharded);
    assert_eq!(vm.shard_count, Some(2));

    std::fs::write(&cfg, "[[models.virtual]]\nid = \"bad\"\ncandidates = []\n").unwrap();
    let err = impromptu_models::load_declarative_virtual_models(&cfg).unwrap_err();
    assert!(err.contains("at least one candidate"), "err={err}");

    std::fs::write(&cfg, "[models\nbroken = true\n").unwrap();
    assert!(impromptu_models::load_declarative_virtual_models(&cfg).is_err());
}

#[test]
fn read_normalized_store_profiles_is_ddl_free_and_opens_sibling_at_most_once() {
    use impromptu_models::{
        apply_catalog_delta, read_normalized_store_profiles, CatalogDelta, CatalogModelEntry,
    };
    use impromptu_core::state::{
        CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    };
    use impromptu_store::{MemoryBackend, Store};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct CountingBackend {
        inner: MemoryBackend,
        ensure_calls: Arc<AtomicUsize>,
        open_sibling_calls: Arc<AtomicUsize>,
    }

    impl StoreBackend for CountingBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.ensure_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.ensure_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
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
            self.open_sibling_calls.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    let ensure_calls = Arc::new(AtomicUsize::new(0));
    let open_sibling_calls = Arc::new(AtomicUsize::new(0));
    let store = Store::from_backend(Arc::new(CountingBackend {
        inner: MemoryBackend::new(),
        ensure_calls: Arc::clone(&ensure_calls),
        open_sibling_calls: Arc::clone(&open_sibling_calls),
    }));

    // 1. Fresh/empty Store where neither `models` nor `quota_profiles` exists yet: 0 DDL, 0 opens.
    let models = vec!["acme/m1".to_string(), "acme/m2".to_string()];
    let empty = read_normalized_store_profiles(Some(&store), &models, 1_000_000, 30_000);
    assert!(empty.is_empty());
    assert_eq!(ensure_calls.load(Ordering::SeqCst), 0, "fresh Store read must run 0 DDL");
    assert_eq!(
        open_sibling_calls.load(Ordering::SeqCst),
        0,
        "fresh Store read without models rows must not open sibling store"
    );

    // 2. Populate `models` with multiple candidate bucket keys while `quota_profiles` is still
    //    absent: 0 DDL and at most 1 `open_sibling` call across all models & candidate keys.
    let caller = store.default_caller().clone();
    let models_only_delta = CatalogDelta {
        provider: "acme".into(),
        discovered_at_ms: 1_000_000,
        models: vec![
            CatalogModelEntry {
                id: "acme/m1".into(),
                bare_id: "m1".into(),
                display_name: "M1".into(),
                provider: "acme".into(),
                surface: "api".into(),
                bucket_id: "b1".into(),
                bucket_key: "acme:api:b1".into(),
                available: true,
                status: "live".into(),
                meta: json!({"bucket_keys": ["acme:api:b1", "slot:s1"]}),
                ..Default::default()
            },
            CatalogModelEntry {
                id: "acme/m2".into(),
                bare_id: "m2".into(),
                display_name: "M2".into(),
                provider: "acme".into(),
                surface: "api".into(),
                bucket_id: "b2".into(),
                bucket_key: "acme:api:b2".into(),
                available: true,
                status: "live".into(),
                meta: json!({"bucket_keys": ["acme:api:b2", "slot:s2"]}),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    apply_catalog_delta(&store, &caller, &models_only_delta).unwrap();
    ensure_calls.store(0, Ordering::SeqCst);
    open_sibling_calls.store(0, Ordering::SeqCst);

    let absent_profiles = read_normalized_store_profiles(Some(&store), &models, 1_000_000, 30_000);
    assert!(absent_profiles.is_empty());
    assert_eq!(
        ensure_calls.load(Ordering::SeqCst),
        0,
        "read with absent quota_profiles must run 0 DDL"
    );
    assert_eq!(
        open_sibling_calls.load(Ordering::SeqCst),
        1,
        "read_normalized_store_profiles must open telemetry sibling at most once per call"
    );

    // 3. Write path (`apply_catalog_delta` -> `ingest_catalog_quota`) creates `quota_profiles`,
    //    and subsequent reads return profiles with 0 DDL and 1 `open_sibling`.
    let qp_delta = CatalogDelta {
        provider: "acme".into(),
        discovered_at_ms: 1_000_100,
        quota_profiles: vec![
            rolling_profile("acme:api:b1", "acme", "api", Some(0.5), None, None, 1_000_100),
            rolling_profile("acme:api:b2", "acme", "api", Some(0.25), None, None, 1_000_100),
        ],
        ..Default::default()
    };
    apply_catalog_delta(&store, &caller, &qp_delta).unwrap();
    assert!(ensure_calls.load(Ordering::SeqCst) > 0, "write path must still create tables");
    ensure_calls.store(0, Ordering::SeqCst);
    open_sibling_calls.store(0, Ordering::SeqCst);

    let resolved = read_normalized_store_profiles(Some(&store), &models, 1_000_200, 30_000);
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved["acme/m1"].bucket_key, "acme:api:b1");
    assert_eq!(resolved["acme/m2"].bucket_key, "acme:api:b2");
    assert_eq!(ensure_calls.load(Ordering::SeqCst), 0, "populated profile read must run 0 DDL");
    assert_eq!(
        open_sibling_calls.load(Ordering::SeqCst),
        1,
        "populated profile read must open telemetry sibling once"
    );
}

#[tokio::test]
async fn shared_quota_mark_tags_quota_state_passes_protected_writes_and_avoids_state_scan() {
    use impromptu_models::{
        clear_shared_quota_mark, quota_cleared_key, quota_mark_key, read_shared_quota_marks,
        write_shared_quota_mark, QuotaMark, EVENT_QUOTA_CLEARED,
    };
    use impromptu_core::state::{
        Caller, CommitError, CommitOp, CommitResult, Handle, Node, NodeKind, NodeSchema,
        Precondition, StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
        TableSpec, STORE_PRINCIPAL,
    };
    use impromptu_store::{
        format_state_node_id, GraphSchemaRegistry, MemoryBackend, ProtectedWrites, Store,
    };
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct StateScanSpyBackend {
        inner: MemoryBackend,
        broad_state_queries: Arc<AtomicUsize>,
    }

    impl StoreBackend for StateScanSpyBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::Nodes { tags, .. }
                    if tags.iter().any(|t| t == "state")
                        && !tags.iter().any(|t| t == "quota_state") =>
                {
                    self.broad_state_queries.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::NodeTagEntries { tag: Some(tag), .. } if tag == "state" => {
                    self.broad_state_queries.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
            self.inner.read(req)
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
        fn active_nodes_page(
            &self,
            after_id: Option<&str>,
            limit: usize,
        ) -> Result<Vec<Node>, String> {
            self.inner.active_nodes_page(after_id, limit)
        }
    }

    let broad_state_queries = Arc::new(AtomicUsize::new(0));
    let raw_store = Store::from_backend(Arc::new(StateScanSpyBackend {
        inner: MemoryBackend::new(),
        broad_state_queries: Arc::clone(&broad_state_queries),
    }))
    .with_protected_writes(ProtectedWrites::default())
    .ensure_hooks("quota-state-spy")
    .unwrap();
    raw_store
        .register_graph_schemas(|reg: &mut GraphSchemaRegistry| {
            reg.register_node(NodeSchema::new(NodeKind::new("task")?))?;
            reg.enforce_registered_schemas = true;
            Ok(())
        })
        .unwrap();

    let writer_store = raw_store.clone().with_plugin_actor("agent:worker-q1");
    let reader_store = raw_store.clone().with_plugin_actor("agent:worker-q2");

    // Seed > 500 unrelated `state` filler nodes to exceed any StoreRead::Nodes limit clamp.
    let sc = Caller::store();
    let filler_ops: Vec<CommitOp> = (0..550)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("state:store:unrelated.filler.{i:04}")),
            tags: vec!["state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({ "idx": i }),
        })
        .collect();
    raw_store.commit_as(&sc, &[], &filler_ops).unwrap();

    let now_ms = 1_800_000_000_000_u64;
    let mark = QuotaMark {
        model: "acme/guarded".into(),
        status: Some(429),
        error_kind: Some("rate_limit".into()),
        marked_at_ms: now_ms,
        until_ms: now_ms + 60_000,
        cooldown_ms: 60_000,
        retry_after_ms: None,
        strikes: 1,
    };

    // Pass a Store-backed `StatePutFn` (`store_write_state_fn`, which writes only `["state"]`)
    // alongside `Some(&writer_store)`: `state_put` must run BEFORE `store` commit so the final
    // node retains `["state", "quota_state"]` and passes `ProtectedWrites` + strict schemas.
    let writer_backend = writer_store.as_hooked_backend();
    let reader_backend = reader_store.as_hooked_backend();
    let state_put = Some(writer_store.scoped_state_put_fn("agent:worker-q1"));
    write_shared_quota_mark(&state_put, Some(&writer_backend), &mark)
        .await
        .expect("write_shared_quota_mark must pass ProtectedWrites");

    let mark_id =
        format_state_node_id("agent:worker-q1", &quota_mark_key("acme/guarded")).unwrap();
    let saved_mark = raw_store.node_get(&mark_id).unwrap().expect("mark node persisted");
    assert_eq!(saved_mark.owner, "agent:worker-q1");
    assert!(
        saved_mark.has_tag("state") && saved_mark.has_tag("quota_state"),
        "shared quota mark must carry ['state', 'quota_state'], got {:?}",
        saved_mark.tags
    );

    // Sibling reader finds the mark past > 500 unrelated `state` nodes with ZERO broad `state`
    // scans via both `StateFn` (`nodes?tag=quota_state`) and direct `Store`.
    broad_state_queries.store(0, Ordering::SeqCst);
    let sibling_sf = Some(reader_store.scoped_state_fn("agent:worker-q2"));
    let via_sf = read_shared_quota_marks(&sibling_sf, None, &["acme/guarded".into()])
        .await
        .unwrap();
    assert!(
        via_sf.contains_key("acme/guarded"),
        "StateFn read must find sibling mark past 550 unrelated state nodes: {via_sf:?}"
    );
    let via_store = read_shared_quota_marks(&None, Some(&reader_backend), &["acme/guarded".into()])
        .await
        .unwrap();
    assert!(
        via_store.contains_key("acme/guarded"),
        "Store read must find sibling mark past 550 unrelated state nodes: {via_store:?}"
    );
    assert_eq!(
        broad_state_queries.load(Ordering::SeqCst),
        0,
        "read_shared_quota_marks must issue 0 broad tags=['state'] scans"
    );

    // Clearing from a sibling whose own `mark_k` is absent must NOT fail, must persist
    // `quota.cleared.*` with `["state", "quota_state"]`, and must suppress the older mark.
    let seq_before_clear = raw_store.head_seq().unwrap();
    let reader_put = Some(reader_store.scoped_state_put_fn("agent:worker-q2"));
    clear_shared_quota_mark(&reader_put, Some(&reader_backend), "acme/guarded", now_ms + 1_000)
        .await
        .expect("clear_shared_quota_mark must succeed when own mark_k is absent");
    let clr_id =
        format_state_node_id("agent:worker-q2", &quota_cleared_key("acme/guarded")).unwrap();
    let saved_clr = raw_store.node_get(&clr_id).unwrap().expect("cleared node persisted");
    assert_eq!(saved_clr.owner, "agent:worker-q2");
    assert!(
        saved_clr.has_tag("state") && saved_clr.has_tag("quota_state"),
        "shared quota cleared node must carry ['state', 'quota_state'], got {:?}",
        saved_clr.tags
    );
    let after_clear =
        read_shared_quota_marks(&sibling_sf, Some(&reader_backend), &["acme/guarded".into()])
            .await
            .unwrap();
    assert!(after_clear.is_empty(), "newer cleared watermark must suppress older mark");
    assert_eq!(
        broad_state_queries.load(Ordering::SeqCst),
        0,
        "zero broad tags=['state'] scans after clear"
    );
    assert!(raw_store
        .events_since(seq_before_clear, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_QUOTA_CLEARED && e.target == "acme/guarded"));

    // Clearing from the mark owner deletes `mark_id` cleanly.
    clear_shared_quota_mark(&state_put, Some(&writer_backend), "acme/guarded", now_ms + 2_000)
        .await
        .unwrap();
    assert!(raw_store.node_get(&mark_id).unwrap().is_none(), "owner clear must delete mark node");
}

#[test]
fn core_agent_models_wire_single_type_parity_and_compat() {
    use impromptu_core::agent::models_wire as core_wire;
    use impromptu_models::wire;
    use std::any::TypeId;

    assert_eq!(
        TypeId::of::<impromptu_core::agent::model::TokenJob>(),
        TypeId::of::<impromptu_core::agent::TokenJob>()
    );
    assert_eq!(
        TypeId::of::<impromptu_core::agent::model::TokenJob>(),
        TypeId::of::<wire::TokenJob>()
    );
    assert_eq!(
        TypeId::of::<core_wire::QuotaProfile>(),
        TypeId::of::<wire::QuotaProfile>()
    );
    assert_eq!(
        TypeId::of::<core_wire::QuotaSnapshot>(),
        TypeId::of::<wire::QuotaSnapshot>()
    );
    assert_eq!(
        TypeId::of::<core_wire::QuotaConstraint>(),
        TypeId::of::<wire::QuotaConstraint>()
    );
    assert_eq!(
        TypeId::of::<core_wire::QuotaPoolKind>(),
        TypeId::of::<wire::QuotaPoolKind>()
    );
    assert_eq!(
        TypeId::of::<core_wire::SharingScope>(),
        TypeId::of::<wire::SharingScope>()
    );
    assert_eq!(
        TypeId::of::<core_wire::PoolHealthSignals>(),
        TypeId::of::<wire::PoolHealthSignals>()
    );
    assert_eq!(
        TypeId::of::<core_wire::QuotaWindow>(),
        TypeId::of::<wire::QuotaWindow>()
    );
    assert_eq!(
        TypeId::of::<core_wire::CatalogDelta>(),
        TypeId::of::<wire::CatalogDelta>()
    );
    assert_eq!(TypeId::of::<core_wire::Usage>(), TypeId::of::<wire::Usage>());
    assert_eq!(
        TypeId::of::<core_wire::UsageEvent>(),
        TypeId::of::<wire::UsageEvent>()
    );
    assert_eq!(
        TypeId::of::<core_wire::TokenUsage>(),
        TypeId::of::<wire::TokenUsage>()
    );
    assert_eq!(
        TypeId::of::<core_wire::ModalityTokens>(),
        TypeId::of::<wire::ModalityTokens>()
    );
    assert_eq!(
        TypeId::of::<core_wire::QuotaScope>(),
        TypeId::of::<wire::QuotaScope>()
    );
    assert_eq!(wire::TAG_QUOTA_STATE, impromptu_models::TAG_QUOTA_STATE);

    // ModalityTokens keeps JSON key `"image"` for `image_tokens`.
    let mod_tokens = wire::ModalityTokens { image_tokens: Some(42), ..Default::default() };
    let encoded = serde_json::to_value(&mod_tokens).unwrap();
    assert_eq!(encoded, serde_json::json!({ "image": 42 }));
    assert_eq!(
        serde_json::from_value::<wire::ModalityTokens>(encoded).unwrap(),
        mod_tokens
    );

    // QuotaScope custom Deserialize maps `"personal"` -> `PersonalUnlimited` and rejects unknown.
    assert_eq!(
        serde_json::from_str::<wire::QuotaScope>("\"personal\"").unwrap(),
        wire::QuotaScope::PersonalUnlimited
    );
    assert_eq!(
        serde_json::from_str::<wire::QuotaScope>("\"personal_unlimited\"").unwrap(),
        wire::QuotaScope::PersonalUnlimited
    );
    assert!(serde_json::from_str::<wire::QuotaScope>("\"bogus\"").is_err());

    // set_reply_usage / reply_usage accept canonical `impromptu_core::agent::ModelReply` directly.
    let mut reply = impromptu_core::agent::ModelReply::default();
    let usage = wire::Usage { tokens_in: 17, tokens_out: 9, ..Default::default() };
    wire::set_reply_usage(&mut reply, &usage);
    assert_eq!(wire::reply_usage(&reply), usage);
}
