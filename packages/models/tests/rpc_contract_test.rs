//! Contract tests for provider-neutral L1 `packages/models/` (`impromptu-models`):
//! `plugin.toml` parity (`models` + decoupled `quota_guard` groups, zero bundled `gemini` or
//! `net.http`), live NDJSON `plugin/hello` / `rpc/methods` / `plugin/shutdown`, fail-closed
//! `-32602` config validation, and independent group disables.

use agent_test_common::find_runfile;
use impromptu_core::agent::model::StepDecision;
use impromptu_core::agent::{
    Message, ModelCompleteParams, ModelCompleteResult, StreamChunk, METHOD_MODEL_COMPLETE,
};
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, parse_toml_str, reject_legacy_plugin_config_keys,
    ConfigFormat,
};
use impromptu_core::plugin::{
    core_contract_methods, is_spec_enabled_in_config, merge_scoped_plugin_config_stripping_enabled,
    parse_plugin_manifest_str, resolve_spec_group_configs, DefaultRuntimeBridge, EventHandleResult,
    EventParams, ExecPlugins, GroupConfigEntry, HelloParams, HelloReply, HostContext, OnTimeout,
    PluginManifest, PluginPolicyConfig, PluginSpec, PluginsConfig, ShutdownParams,
    CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{
    validate_hello_methods_against, MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry,
    RPC_METHODS_METHOD,
};
use impromptu_core::StateFn;
use impromptu_models::wire::{CATALOG_DELTA_EVENT, MODELS_REFRESH_EVENT};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;

const MODELS_PLUGIN_TOML: &str = include_str!("../plugin.toml");

fn load_test_plugins_from_config(cfg_path: &Path) -> Result<Vec<PluginSpec>, String> {
    let raw = std::fs::read_to_string(cfg_path)
        .map_err(|e| format!("failed to read {}: {e}", cfg_path.display()))?;
    let root_val = if raw.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        let fmt = ConfigFormat::from_path(cfg_path);
        parse_config_str(Some(fmt.as_str()), &raw)?
    };
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        reject_legacy_plugin_config_keys(obj, Some(cfg_path))?;
    }
    let section: PluginsConfig = match lookup_config_value(&root_val, "plugins") {
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] in {}: {e}", cfg_path.display()))?,
        None => PluginsConfig::default(),
    };
    let policies = section.parse_policies()?;
    let cfg_dir = cfg_path.parent();
    let host = HostContext {
        config_path: Some(cfg_path.to_path_buf()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    for raw_entry in &section.paths {
        let entry = Path::new(raw_entry.trim());
        let resolved = match (entry.is_absolute(), cfg_dir) {
            (true, _) | (false, None) => entry.to_path_buf(),
            (false, Some(dir)) => dir.join(entry),
        };
        let (root_dir, manifest_path) = if resolved.is_dir() {
            (resolved.clone(), resolved.join("plugin.toml"))
        } else {
            (resolved.parent().unwrap_or_else(|| Path::new(".")).to_path_buf(), resolved)
        };
        let manifest_toml = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
        let dir_name = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin");
        let parsed: PluginManifest = parse_toml_str(&manifest_toml)?;
        let policy_key = parsed.name.as_deref().unwrap_or(dir_name);
        let (mut spec, _) = parse_plugin_manifest_str(
            dir_name,
            &root_dir,
            &manifest_toml,
            policies.get(policy_key),
        )?;
        if !spec.is_agent_oop_eligible() {
            continue;
        }
        spec.host = host.clone();
        let scope = spec.effective_scope().to_string();
        let mut merged =
            root_obj.and_then(|r| r.get(&spec.name)).cloned().unwrap_or(Value::Null);
        merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            root_obj,
            &scope,
            &spec.name,
            host.role.as_deref(),
            None,
        );
        spec.config = merged;
        spec.group_configs = resolve_spec_group_configs(
            &spec,
            root_obj,
            host.role.as_deref(),
            None,
            &BTreeMap::new(),
        )?;
        if !is_spec_enabled_in_config(&spec, root_obj, None, None) {
            continue;
        }
        out.push(spec);
    }
    Ok(out)
}

fn find_models_bin() -> PathBuf {
    let raw = option_env!("CARGO_BIN_EXE_impromptu-models")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .unwrap_or_else(|| find_runfile("impromptu-models"));
    if raw.is_absolute() {
        raw
    } else {
        std::env::current_dir().unwrap().join(raw)
    }
}

fn specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|spec| (spec.method.clone(), spec)).collect()
}

#[test]
fn provider_neutral_models_manifest_parity_and_zero_http_transport() {
    let raw: PluginManifest = parse_toml_str(MODELS_PLUGIN_TOML).unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        "models",
        &std::env::temp_dir(),
        MODELS_PLUGIN_TOML,
        Some(&PluginPolicyConfig { grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert_eq!(manifest.name, "models");
    assert_eq!(raw.rpc_version, Some(CORE_PLUGIN_RPC_VERSION));
    assert_eq!(manifest.cmd, vec!["impromptu-models".to_string()]);
    assert!(raw.capabilities.allow_in_subagent);
    assert!(
        !raw.capabilities.allow.iter().any(|c| c == "net.http"),
        "L1 models substrate must not request net.http"
    );
    assert!(
        !raw.capabilities.allow.iter().any(|c| c == "graph.read" || c == "graph.write"),
        "models must stay least-privilege without graph.read/graph.write: {:?}",
        raw.capabilities.allow
    );
    assert!(
        raw.capabilities.emit_allow.iter().any(|e| e == "quota.updated")
            && raw.capabilities.emit_allow.iter().any(|e| e == "quota.cleared"),
        "models emit_allow must permit quota.updated and quota.cleared over the Store bridge: {:?}",
        raw.capabilities.emit_allow
    );

    let groups: BTreeMap<&str, Option<PluginGroupKind>> =
        manifest.groups.iter().map(|g| (g.name.as_str(), g.kind)).collect();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups.get("models").copied().flatten(), Some(PluginGroupKind::Capability));
    assert_eq!(groups.get("quota_guard").copied().flatten(), Some(PluginGroupKind::Policy));

    assert_eq!(raw.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), vec!["models"]);
    for pat in ["model.call", "model.error", "model.done"] {
        let cb = raw
            .callbacks
            .iter()
            .find(|c| c.pattern == pat)
            .unwrap_or_else(|| panic!("missing manifest callback '{pat}'"));
        assert_eq!(cb.timeout_ms, Some(15_000), "manifest callback '{pat}' timeout_ms");
        assert_eq!(cb.on_timeout, OnTimeout::FailClosed, "manifest callback '{pat}' on_timeout");
    }
    assert!(!manifest.tools.iter().any(|t| t.name == "gemini_discover"));
    let emits: BTreeSet<&str> = raw.emits.iter().map(String::as_str).collect();
    assert!(!emits.contains("gemini.discovered") && !emits.contains("gemini.usage"));

    let cargo_toml = include_str!("../Cargo.toml");
    let normal_deps = cargo_toml
        .split("[dependencies]")
        .nth(1)
        .and_then(|s| s.split("[dev-dependencies]").next())
        .expect("[dependencies] section");
    assert!(!normal_deps.contains("reqwest"), "packages/models must stay reqwest-free");
    assert!(
        !normal_deps.contains("impromptu_store"),
        "packages/models must have zero normal dependency on impromptu_store"
    );
    assert!(
        !normal_deps.contains("impromptu_turn"),
        "packages/models must have zero runtime dependency on impromptu_turn"
    );
    assert!(
        !cargo_toml.contains("impromptu_telemetry"),
        "packages/models must have zero runtime or dev dependency on impromptu_telemetry"
    );
    assert!(
        !normal_deps.contains("impromptu_gemini"),
        "packages/models must have zero dependency on peer impromptu_gemini"
    );
}

#[tokio::test]
async fn live_models_binary_ndjson_contract_and_independent_group_disables() {
    let bin = find_models_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", bin.display()));
    let stdout = child.stdout.take().unwrap();
    let stdin = child.stdin.take().unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());

    // 1) Fail-closed `-32602` on malformed `group_configs.quota_guard`.
    let mut bad_gc = BTreeMap::new();
    bad_gc.insert(
        "quota_guard".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"default_cooldown_ms": 60_000, "max_cooldown_ms": 1_000}),
        },
    );
    let err = peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                group_configs: bad_gc,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect_err("malformed group_configs.quota_guard must fail closed");
    assert_eq!(err.code, RpcErrorCode::InvalidParams.code());

    // 2) Clean `plugin/hello` + `rpc/methods` 1:1 parity + `event/handle` + `plugin/shutdown`.
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                granted: vec!["events.emit".into()],
                config: Value::Null,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("models"));
    assert_eq!(hello.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), vec!["models"]);
    for pat in ["model.call", "model.error", "model.done"] {
        let cb = hello
            .events
            .iter()
            .find(|c| c.pattern == pat)
            .unwrap_or_else(|| panic!("missing plugin/hello callback '{pat}'"));
        assert_eq!(cb.timeout_ms, Some(15_000), "plugin/hello callback '{pat}' timeout_ms");
        assert_eq!(cb.on_timeout, OnTimeout::FailClosed, "plugin/hello callback '{pat}' on_timeout");
    }
    let mut contracts = core_contract_methods();
    contracts.push(MethodSpec::stream::<ModelCompleteParams, StreamChunk, ModelCompleteResult>(
        METHOD_MODEL_COMPLETE,
    ));
    validate_hello_methods_against(
        "models",
        &hello.methods,
        &contracts,
        &[METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN],
    )
    .unwrap();

    // Verify `config/reload` preserves `timeout_ms = Some(15_000)` + `FailClosed` parity across
    // group toggles (and restores both groups afterward).
    for (models_on, qg_on) in [(true, false), (false, true), (true, true)] {
        let mut gc = BTreeMap::new();
        gc.insert("models".into(), GroupConfigEntry { enabled: models_on, config: json!({}) });
        gc.insert("quota_guard".into(), GroupConfigEntry { enabled: qg_on, config: json!({}) });
        let reloaded: impromptu_core::plugin::ConfigReloadResult = peer
            .call_typed(
                METHOD_CONFIG_RELOAD,
                &impromptu_core::plugin::ConfigReloadParams {
                    config: Value::Null,
                    group_configs: gc,
                },
                None,
                None,
            )
            .await
            .unwrap();
        for pat in ["model.call", "model.error", "model.done"] {
            let cb = reloaded
                .events
                .iter()
                .find(|c| c.pattern == pat)
                .unwrap_or_else(|| panic!("missing config/reload callback '{pat}'"));
            assert_eq!(
                cb.timeout_ms,
                Some(15_000),
                "config/reload({models_on},{qg_on}) '{pat}' timeout_ms"
            );
            assert_eq!(
                cb.on_timeout,
                OnTimeout::FailClosed,
                "config/reload({models_on},{qg_on}) '{pat}' on_timeout"
            );
        }
    }

    let live_methods: Vec<MethodSpec> =
        peer.call_typed(RPC_METHODS_METHOD, &Value::Null, None, None).await.unwrap();
    assert_eq!(specs_by_name(live_methods), specs_by_name(hello.methods));

    let ev_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: MODELS_REFRESH_EVENT.into(),
                payload: json!({"target": "other-provider"}),
                state: None,
                state_meta: None,
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(ev_res.emit.is_empty());

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "contract_test".into() }).unwrap(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait()).await.unwrap().unwrap();
    assert!(status.success());

    // 3) `ExecPlugins` group disables: `models` (`echo`) + `quota_guard` park, then `quota_guard`
    //    disabled (no park), then `models` disabled cleanly.
    let dir = tempfile::tempdir().unwrap();
    let pdir = dir.path().join("models_plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let manifest_raw = MODELS_PLUGIN_TOML
        .replace("cmd = [\"impromptu-models\"]", &format!("cmd = [{:?}]", bin.display()));
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();
    let base = format!(
        "[plugins]\npaths = [{:?}]\n\n[plugins.models]\ngrant_manifest = true\n",
        pdir.display()
    );

    let decode_decision = |res: &EventHandleResult| -> Option<StepDecision> {
        res.decision
            .as_ref()
            .map(|v| serde_json::from_value(v.clone()).expect("valid StepDecision JSON"))
    };
    let call_event = |peer: RpcPeer, kind: &'static str, payload: Value, turn: u64| async move {
        peer.call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams { kind: kind.into(), payload, state: None, state_meta: None, turn },
            None,
            None,
        )
        .await
        .unwrap()
    };

    let cfg_default = dir.path().join("default.toml");
    std::fs::write(&cfg_default, &base).unwrap();
    let mut oop = ExecPlugins::new(
        load_test_plugins_from_config(&cfg_default).unwrap(),
        Arc::new(DefaultRuntimeBridge),
    );
    oop.prepare().await.unwrap();
    let echo_pm = impromptu_models::exec_model_for(&oop, "echo/test").expect("models active");
    let mut noop = |_| {};
    assert_eq!(
        echo_pm.for_model("echo").complete(&[Message::user("hi")], &[], &mut noop).await.unwrap().text,
        "echo: hi"
    );
    let default_handle = oop
        .with_prepared("models", |p| p.handle.clone())
        .flatten()
        .expect("models child handle");
    let host_state = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
    let state_fn: StateFn = {
        let host_state = Arc::clone(&host_state);
        Arc::new(move |key: String| {
            let val = host_state.lock().unwrap().get(&key).cloned();
            Box::pin(async move { Ok(val) })
        })
    };
    let state_guard = default_handle.enter_state(Some(state_fn), true);
    let err_out = call_event(
        default_handle.peer().clone(),
        "model.error",
        json!({"model": "echo", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 30_000}),
        1,
    )
    .await;
    assert!(matches!(decode_decision(&err_out), Some(StepDecision::Park(_))));
    {
        let mut map = host_state.lock().unwrap();
        for (k, v) in err_out.state_patch {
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
    let blocked =
        call_event(default_handle.peer().clone(), "model.call", json!({"model": "echo"}), 2).await;
    assert!(matches!(decode_decision(&blocked), Some(StepDecision::Park(_))));
    drop(state_guard);
    drop(default_handle);
    drop(echo_pm);
    oop.shutdown().await;

    let cfg_no_qg = dir.path().join("no_qg.toml");
    std::fs::write(&cfg_no_qg, format!("{base}\n[plugins.quota_guard]\nenabled = false\n"))
        .unwrap();
    let mut oop = ExecPlugins::new(
        load_test_plugins_from_config(&cfg_no_qg).unwrap(),
        Arc::new(DefaultRuntimeBridge),
    );
    oop.prepare().await.unwrap();
    let no_qg_peer = oop
        .with_prepared("models", |p| p.handle.as_ref().map(|h| h.peer().clone()))
        .flatten()
        .expect("models child peer");
    let no_qg = call_event(
        no_qg_peer,
        "model.error",
        json!({"model": "echo", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 30_000}),
        1,
    )
    .await;
    assert!(no_qg.decision.is_none());
    oop.shutdown().await;

    let cfg_no_models = dir.path().join("no_models.toml");
    std::fs::write(
        &cfg_no_models,
        format!("{base}enabled = false\n\n[plugins.quota_guard]\nenabled = true\n"),
    )
    .unwrap();
    let mut oop = ExecPlugins::new(
        load_test_plugins_from_config(&cfg_no_models).unwrap(),
        Arc::new(DefaultRuntimeBridge),
    );
    oop.prepare().await.unwrap();
    assert!(impromptu_models::exec_model_for(&oop, "echo/test").is_none());
    let (has_advisor, no_models_peer) = oop
        .with_prepared("models", |p| {
            (
                p.tools.iter().any(|t| t.name == "advisor"),
                p.handle.as_ref().map(|h| h.peer().clone()),
            )
        })
        .unwrap_or((false, None));
    assert!(!has_advisor);
    if let Some(p) = no_models_peer {
        let _ = call_event(p, CATALOG_DELTA_EVENT, json!({"provider": "gemini"}), 1).await;
    }
    oop.shutdown().await;
}

#[tokio::test]
async fn standalone_oop_models_binary_bridges_catalog_and_lifecycle_via_manifest_acl() {
    use impromptu_core::plugin::{
        apply_host_and_config, LayoutDescriptor, PluginStoreBridge, TableDecl, WidgetDescriptor,
    };
    use impromptu_core::rpc::RpcError;
    use impromptu_core::state::is_store_bridge_method;
    use impromptu_models::wire::{
        CatalogDelta, CatalogModelEntry, QuotaConstraint, QuotaPoolKind, QuotaProfile,
        RateAxisLimit, RateLimitSource, QUOTA_UPDATED_EVENT,
    };
    use impromptu_models::{
        list_active_models, query_quota_profiles_and_snapshots, quota_mark_key,
        EVENT_MODEL_FORK, EVENT_MODEL_SWAP, EVENT_QUOTA_CLEARED, STATE_MODELS_BRANCH,
    };
    use impromptu_store::{exec_store_bridge_rpc, open_store_path, Store};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestStoreBridge {
        store: Store,
        calls: Arc<AtomicUsize>,
    }

    impl PluginStoreBridge for TestStoreBridge {
        fn ensure_tables(&self, _plugin: &str, _tables: &[TableDecl]) -> Result<(), String> {
            Ok(())
        }

        fn call_rpc(&self, plugin: &str, method: &str, params: Value) -> Result<Value, RpcError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if !is_store_bridge_method(method) {
                return Err(RpcError::new(
                    RpcErrorCode::MethodNotFound,
                    format!("unexpected non-bridge method '{method}'"),
                ));
            }
            exec_store_bridge_rpc(&self.store, plugin, None, method, params)
        }

        fn publish_descriptors(
            &self,
            _plugin: &str,
            _widgets: &[WidgetDescriptor],
            _layouts: &[LayoutDescriptor],
        ) -> Result<(), String> {
            Ok(())
        }
    }

    let bin = find_models_bin();
    let dir = tempfile::tempdir().unwrap();
    let pdir = dir.path().join("models_plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let manifest_raw = MODELS_PLUGIN_TOML
        .replace("cmd = [\"impromptu-models\"]", &format!("cmd = [{:?}]", bin.display()));
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();

    let cfg_path = dir.path().join("bridged.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [{:?}]\n\n[plugins.models]\ngrant_manifest = true\n",
            pdir.display()
        ),
    )
    .unwrap();

    let db_path = dir.path().join("store.db");
    let store = open_store_path(&db_path).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));

    let mut specs = load_test_plugins_from_config(&cfg_path).unwrap();
    apply_host_and_config(
        &mut specs,
        &HostContext {
            config_path: Some(cfg_path.clone()),
            store_target: Some(db_path.display().to_string()),
            ..Default::default()
        },
        &BTreeMap::new(),
    );
    let mut oop = ExecPlugins::new(specs, Arc::new(DefaultRuntimeBridge))
        .with_store_bridge(Arc::new(TestStoreBridge {
            store: store.clone(),
            calls: Arc::clone(&calls),
        }));
    oop.prepare().await.expect("prepare standalone bridged impromptu-models");

    let peer = oop
        .with_prepared("models", |p| p.handle.as_ref().map(|h| h.peer().clone()))
        .flatten()
        .expect("models peer");
    let send_ev = |kind: &'static str, payload: Value, turn: u64| {
        let peer = peer.clone();
        async move {
            peer.call_typed::<_, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &EventParams { kind: kind.into(), payload, state: None, state_meta: None, turn },
                Some(Duration::from_secs(10)),
                None,
            )
            .await
        }
    };

    // 1. `models.refresh` for foreign provider `acme` writes `models` + sibling `telemetry.db`
    //    `quota_profiles` and emits `quota.updated` strictly as `agent:plugin.models`.
    let now_ms = 1_800_000_000_000_i64;
    let delta = CatalogDelta {
        provider: "acme".into(),
        discovered_at_ms: now_ms,
        models: vec![CatalogModelEntry {
            id: "acme/pro".into(),
            bare_id: "pro".into(),
            display_name: "Acme Pro".into(),
            provider: "acme".into(),
            tier: "paid".into(),
            surface: "api".into(),
            available: true,
            status: "live".into(),
            bucket_id: "b1".into(),
            ..Default::default()
        }],
        quota_profiles: vec![QuotaProfile {
            bucket_key: "acme:api:b1".into(),
            provider: "acme".into(),
            surface: "api".into(),
            bucket_id: "b1".into(),
            display_name: "Acme B1".into(),
            pool_kind: QuotaPoolKind::default(),
            updated_ms: now_ms,
            constraints: vec![QuotaConstraint::RateLimit {
                id: "rpm".into(),
                window_ms: 60_000,
                axes: vec![RateAxisLimit {
                    unit: "rpm".into(),
                    remaining: Some(80.0),
                    limit: 100.0,
                    reset_at_ms: None,
                    burndown_multiplier: None,
                }],
                retry_after_ms: None,
                source: RateLimitSource::ResponseHeaders,
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    send_ev(
        MODELS_REFRESH_EVENT,
        json!({
            "provider": "acme",
            "payload": {
                "request_seq": 42,
                "catalog_delta": delta,
            }
        }),
        1,
    )
    .await
    .expect("bridged models.refresh must succeed under manifest ACL");
    assert!(calls.load(Ordering::SeqCst) > 0, "must route through Store bridge");
    assert!(
        list_active_models(&store, now_ms)
            .unwrap()
            .iter()
            .any(|m| m.record.id == "acme/pro"),
        "acme/pro must persist in primary store.db"
    );
    let (profiles, _) =
        query_quota_profiles_and_snapshots(&store, Some("acme"), None, false, 0).unwrap();
    assert_eq!(profiles.len(), 1, "quota_profile must persist in sibling telemetry.db");
    assert_eq!(profiles[0].bucket_key, "acme:api:b1");
    assert!(
        dir.path().join("telemetry.db").exists(),
        "sibling telemetry.db must be opened through bridge"
    );

    // 2. `catalog.delta` completion error + ok for `acme` also commit as `agent:plugin.models`.
    send_ev(
        CATALOG_DELTA_EVENT,
        json!({
            "provider": "acme",
            "target": "acme/pro",
            "error": {
                "kind": "rate_limited",
                "message": "HTTP 429",
                "http_status": 429,
                "provider": "acme"
            }
        }),
        2,
    )
    .await
    .expect("bridged catalog.delta error must succeed");
    send_ev(
        CATALOG_DELTA_EVENT,
        json!({
            "provider": "acme",
            "target": "acme/pro",
            "meta": {}
        }),
        3,
    )
    .await
    .expect("bridged catalog.delta ok must succeed");

    // 3. `model.swap`, `model.fork`, `model.error`, and `model.done` succeed without
    //    `graph.read`/`graph.write` (no `state:*` or `delegated_tags` bridge writes).
    let swap_res = send_ev(EVENT_MODEL_SWAP, json!({ "model": "acme/pro" }), 4)
        .await
        .expect("bridged model.swap must succeed");
    assert_eq!(
        swap_res.state_patch.get("model_hint").and_then(|v| v.as_ref()).map(|v| &v["model"]),
        Some(&json!("acme/pro"))
    );
    let fork_res = send_ev(EVENT_MODEL_FORK, json!({ "branch_id": "child-b" }), 5)
        .await
        .expect("bridged model.fork must succeed without delegated state:* bridge write");
    assert!(fork_res.state_patch.contains_key(STATE_MODELS_BRANCH));

    let err_res = send_ev(
        "model.error",
        json!({ "model": "acme/pro", "status": 429, "error": "HTTP 429 rate limit" }),
        6,
    )
    .await
    .expect("bridged model.error must succeed");
    assert!(
        err_res.state_patch.get(&quota_mark_key("acme/pro")).is_some_and(Option::is_some),
        "model.error must return quota mark in state_patch: {:?}",
        err_res.state_patch
    );

    let done_res = send_ev("model.done", json!({ "model": "acme/pro" }), 7)
        .await
        .expect("bridged model.done must succeed");
    assert_eq!(done_res.state_patch.get(&quota_mark_key("acme/pro")), Some(&None));

    let events = store.events_since(0, Some(200)).unwrap();
    let updated = events
        .iter()
        .find(|e| e.kind == QUOTA_UPDATED_EVENT)
        .expect("quota.updated must persist over bridge");
    assert_eq!(updated.actor, "agent:plugin.models");
    assert_eq!(updated.payload["provider"], json!("acme"));
    assert_eq!(updated.payload["request_seq"], json!(42));

    let cleared = events
        .iter()
        .find(|e| e.kind == EVENT_QUOTA_CLEARED && e.target == "acme/pro")
        .expect("quota.cleared must persist over bridge on model.done");
    assert_eq!(cleared.actor, "agent:plugin.models");
    assert!(
        events.iter().all(|e| e.actor != "agent:acme"),
        "bridged writes must never commit as foreign provider agent:acme: {events:?}"
    );

    oop.shutdown().await;
}
