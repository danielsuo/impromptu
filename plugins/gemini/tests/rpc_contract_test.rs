//! Contract tests for peer `plugins/gemini/` (`impromptu-gemini`, `[contracts] model_provider = 1`):
//! `MethodSpec` catalog, `plugin.toml` parity, `Value::Null` defaulting, schema bounds, fail-closed
//! `-32602` config validation (`[gemini]` and `[plugins.gemini]`), and live NDJSON wire checks.

use agent_test_common::find_runfile;
use agent_test_common::http::{LoopbackServer, Resp};
use impromptu_core::{Context, Event, EventQueue};
use impromptu_turn::{ContextTurnExt, Message, Model};
use impromptu_core::config::parse_toml_str;
use impromptu_turn::parse_null_default;
use impromptu_core::plugin::{
    load_plugins_from_config,
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    EventParams,
    GroupConfigEntry,
    HelloParams,
    HelloReply,
    PluginManifest,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolsListParams,
    ToolsListResult,
    METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::{
    validate_hello_methods,
    EventHandleResult,
    ExecPlugins,
    ToolCallResult,
};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_gemini::{
    gemini_config_schema, gemini_discover_tool_decl, gemini_host_methods, gemini_model_decl,
    methods, models_plugin_methods, GeminiDiscoverArgs, GeminiGroupConfig, EVENT_CATALOG_DELTA,
    EVENT_GEMINI_DISCOVERED, EVENT_GEMINI_USAGE, EVENT_MODELS_REFRESH, GEMINI_CAPABILITIES_ALLOW,
    GEMINI_EMITTED_EVENTS, GEMINI_OBSERVED_EVENTS, GEMINI_PLUGIN_TOML, GEMINI_PLUGIN_VERSION,
    GEMINI_SCHEMES, GEMINI_TOOL_NAMES, MODEL_NAME_GEMINI, RPC_VERSION, TOOL_GEMINI_DISCOVER,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::BufReader;

fn find_models_bin() -> PathBuf {
    let raw = option_env!("CARGO_BIN_EXE_impromptu-gemini")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .unwrap_or_else(|| find_runfile("impromptu-gemini"));
    if raw.is_absolute() {
        raw
    } else {
        std::env::current_dir().unwrap().join(raw)
    }
}

fn specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs
        .into_iter()
        .map(|spec| (spec.method.clone(), spec))
        .collect()
}

#[test]
fn gemini_plugin_method_specs_and_plugin_toml_parity() {
    let plugin_methods = models_plugin_methods();
    let host_methods = gemini_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(!host_methods.is_empty());
    assert!(all_methods.len() >= plugin_methods.len());
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods("gemini", &plugin_methods).unwrap();
    validate_hello_surface_methods("gemini", true, false, true, true, &plugin_methods).unwrap();

    let raw_manifest: PluginManifest = parse_toml_str(GEMINI_PLUGIN_TOML).unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        "gemini",
        &std::env::temp_dir(),
        GEMINI_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(manifest.name, "gemini");
    assert_eq!(manifest.version.as_deref(), Some(GEMINI_PLUGIN_VERSION));
    assert_eq!(raw_manifest.rpc_version, Some(RPC_VERSION));
    assert_eq!(manifest.cmd, vec!["impromptu-gemini".to_string()]);
    assert!(raw_manifest.capabilities.allow_in_subagent);
    assert_eq!(manifest.contracts.get("model_provider").copied(), Some(1));

    let groups_by_name: BTreeMap<&str, Option<impromptu_core::contracts::PluginGroupKind>> =
        manifest.groups.iter().map(|g| (g.name.as_str(), g.kind)).collect();
    assert_eq!(groups_by_name.len(), 1);
    assert_eq!(
        groups_by_name.get("gemini").copied().flatten(),
        Some(impromptu_core::contracts::PluginGroupKind::Capability)
    );

    let cap_allow: BTreeSet<&str> = raw_manifest
        .capabilities
        .allow
        .iter()
        .map(String::as_str)
        .collect();
    for cap in GEMINI_CAPABILITIES_ALLOW {
        assert!(cap_allow.contains(cap), "missing capability `{cap}` in models manifest");
    }

    let gem_decl = raw_manifest
        .models
        .iter()
        .find(|m| m.name == MODEL_NAME_GEMINI)
        .expect("consolidated models manifest must declare [[models]] name = \"gemini\"");
    assert_eq!(
        gem_decl.schemes,
        GEMINI_SCHEMES.iter().map(|s| (*s).to_string()).collect::<Vec<_>>()
    );
    assert_eq!(gem_decl, &gemini_model_decl());

    let toml_callbacks: BTreeSet<&str> =
        manifest.callbacks.iter().map(|c| c.pattern.as_str()).collect();
    for ev in GEMINI_OBSERVED_EVENTS {
        assert!(toml_callbacks.contains(ev), "missing callback `{ev}` in models manifest");
    }

    let toml_emits: BTreeSet<&str> = raw_manifest.emits.iter().map(String::as_str).collect();
    let toml_emit_allow: BTreeSet<&str> =
        manifest.emit_allow.iter().map(String::as_str).collect();
    for ev in GEMINI_EMITTED_EVENTS {
        assert!(toml_emits.contains(ev), "missing emit `{ev}`");
        assert!(toml_emit_allow.contains(ev), "missing emit_allow `{ev}`");
    }
    assert!(toml_emits.contains(EVENT_CATALOG_DELTA));
    assert!(toml_emits.contains(EVENT_GEMINI_DISCOVERED));
    assert!(toml_emits.contains(EVENT_GEMINI_USAGE));

    let toml_tool_names: BTreeSet<&str> = manifest.tools.iter().map(|t| t.name.as_str()).collect();
    for tool in GEMINI_TOOL_NAMES {
        assert!(toml_tool_names.contains(tool), "missing tool `{tool}`");
    }
    let gem_tool = manifest
        .tools
        .iter()
        .find(|t| t.name == TOOL_GEMINI_DISCOVER)
        .expect("gemini_discover tool decl");
    assert_eq!(gem_tool, &gemini_discover_tool_decl());
}

#[test]
fn gemini_setup_manifest_is_api_only_with_explicit_shared_with() {
    let (manifest, enabled) = parse_plugin_manifest_str(
        "gemini",
        &std::env::temp_dir(),
        GEMINI_PLUGIN_TOML,
        None,
    )
    .expect("parse gemini plugin.toml");
    assert!(!enabled, "gemini must remain default-OFF");
    let setup = manifest.setup.as_ref().expect("gemini [setup]");
    assert_eq!(setup.last_verified.as_deref(), Some("2026-12-25"));
    assert!(
        setup.auth.is_none(),
        "gemini is API-only and must not declare [setup.auth]"
    );
    assert!(
        setup.requires_binaries.is_empty(),
        "gemini is API-only and must not require a CLI binary"
    );
    assert_eq!(setup.secrets.len(), 1);
    let sec = &setup.secrets[0];
    assert_eq!(sec.key, "GEMINI_API_KEY");
    assert!(!sec.optional);
    assert_eq!(sec.shared_with, vec!["acp", "models"]);
    let desc = sec.description.as_deref().unwrap_or("");
    assert!(
        desc.contains("API-only") && desc.contains("acp") && desc.contains("OneWay"),
        "expected API-only + explicit OneWay acp sharing guidance in description, got: {desc}"
    );
    let detect_body = setup
        .steps
        .iter()
        .find(|s| s.id == "detect")
        .map(|s| s.body.as_str())
        .unwrap_or("");
    assert!(
        detect_body.contains("API-only") && detect_body.contains("acp"),
        "expected detect step to distinguish API-only gemini from acp CLI login, got: {detect_body}"
    );
}

#[test]
fn gemini_config_and_tool_schemas_enforce_bounds_and_null_defaulting() {
    let cfg: GeminiGroupConfig = parse_null_default(Value::Null).unwrap();
    assert_eq!(cfg, GeminiGroupConfig::default());
    let cfg_obj: GeminiGroupConfig = parse_null_default(json!({})).unwrap();
    assert_eq!(cfg_obj, GeminiGroupConfig::default());
    let args: GeminiDiscoverArgs = parse_null_default(Value::Null).unwrap();
    assert_eq!(args, GeminiDiscoverArgs::default());

    for bad in [
        json!({"unknown_field": true}),
        json!({"retry": {"unknown_retry_field": 1}}),
        json!({"pricing": {"gemini-2.5-flash": {"bogus": 1.0}}}),
        json!({"timeout_secs": 0}),
        json!({"timeout_secs": 3601}),
        json!({"max_tokens": 0}),
        json!({"thinking_budget": -2}),
        json!({"thinking_budget": 1000001}),
        json!({"temperature": -0.1}),
        json!({"temperature": 2.1}),
        json!({"base_url": ""}),
        json!({"default_model": "   "}),
        json!({"base_url": "http://example.com"}),
        json!({"retry": {"jitter_ratio": 1.5}}),
        json!({"retry": {"jitter_ratio": -0.1}}),
        json!({"retry": {"base_delay_ms": 5000, "max_delay_ms": 100}}),
        json!({"pricing": {"gemini-2.5-flash": {"input_per_1m": -1.0}}}),
        json!("not-an-object"),
    ] {
        let res = GeminiGroupConfig::from_group_value(&bad);
        assert!(res.is_err(), "expected validation failure for {bad}");
    }

    assert!(parse_null_default::<GeminiDiscoverArgs>(json!({"unexpected": 1})).is_err());

    let schema = gemini_config_schema();
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["timeout_secs"]["minimum"], 1);
    assert_eq!(schema["properties"]["timeout_secs"]["maximum"], 3600);
    assert_eq!(schema["properties"]["max_tokens"]["minimum"], 1);
    assert_eq!(schema["properties"]["temperature"]["minimum"], 0.0);
    assert_eq!(schema["properties"]["temperature"]["maximum"], 2.0);
    assert_eq!(schema["properties"]["base_url"]["minLength"], 1);
    assert_eq!(schema["properties"]["default_model"]["minLength"], 1);
}

#[tokio::test]
async fn live_models_binary_gemini_group_ndjson_contract_and_fail_closed_hello() {
    let srv = LoopbackServer::start(vec![Resp::raw(
        200,
        "application/json",
        json!({
            "models": [{
                "name": "models/gemini-2.5-flash",
                "displayName": "Gemini 2.5 Flash",
                "inputTokenLimit": 1048576,
                "outputTokenLimit": 65536,
                "supportedGenerationMethods": ["generateContent"]
            }]
        })
        .to_string(),
    )])
    .await;

    let bin = find_models_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", bin.display()));

    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );

    // 1) Fail-closed `-32602` on malformed/unknown/out-of-bounds `group_configs.gemini`
    //    (zero silent `.unwrap_or_default()`).
    for bad_cfg in [
        json!({"unknown_key": 1}),
        json!({"timeout_secs": 0}),
        json!({"base_url": "http://remote.example.com"}),
        json!("not-an-object"),
    ] {
        let mut group_configs = BTreeMap::new();
        group_configs.insert(
            "gemini".into(),
            GroupConfigEntry { enabled: true, config: bad_cfg.clone() },
        );
        let err = peer
            .call_typed::<_, HelloReply>(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: RPC_VERSION,
                    group_configs,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect_err(&format!("expected -32602 for group_configs.gemini={bad_cfg}"));
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code());
    }

    // 2) `plugin/hello` with `Value::Null` config succeeds and advertises both `models` & `gemini`
    //    providers plus `gemini_discover` alongside `models.*` tools.
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: vec!["events.emit".into()],
                config: Value::Null,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("gemini"));
    assert_eq!(hello.version.as_deref(), Some(GEMINI_PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, RPC_VERSION);
    assert_eq!(hello.models, vec![gemini_model_decl()]);
    assert!(hello.tools.iter().any(|t| t.name == TOOL_GEMINI_DISCOVER));
    validate_hello_methods("gemini", &hello.methods).unwrap();

    // 3) Live `rpc/methods` matches `hello.methods` 1:1.
    let live_methods: Vec<MethodSpec> = peer
        .call_typed(RPC_METHODS_METHOD, &Value::Null, None, None)
        .await
        .unwrap();
    assert_eq!(specs_by_name(live_methods), specs_by_name(hello.methods));

    // 4) Live `tools/list` includes `gemini_discover`.
    let listed: ToolsListResult = peer
        .call_typed(METHOD_TOOLS_LIST, &ToolsListParams::default(), None, None)
        .await
        .unwrap();
    assert!(listed.tools.contains(&gemini_discover_tool_decl()));

    // 5) `plugin/hello` with valid `group_configs.gemini` updates effective Gemini config.
    let mut gem_gc = BTreeMap::new();
    gem_gc.insert(
        "gemini".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({
                "base_url": srv.base_url,
                "allow_unauthenticated": true,
                "timeout_secs": 15,
            }),
        },
    );
    let hello_cfg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: vec!["events.emit".into()],
                group_configs: gem_gc,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello_cfg.name.as_deref(), Some("gemini"));

    // 6) `tools/call(gemini_discover)` with `args: Value::Null` defaults cleanly and rejects unknown keys.
    let tool_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_GEMINI_DISCOVER.into(),
                args: Value::Null,
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(tool_res.text.as_deref().unwrap()).unwrap();
    assert_eq!(parsed["count"], 1);
    assert_eq!(parsed["models"][0]["bare_id"], "gemini-2.5-flash");

    let bad_tool = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_GEMINI_DISCOVER.into(),
                args: json!({"bogus": 1}),
                turn: 1,
            },
            None,
            None,
        )
        .await;
    assert!(bad_tool.is_err());

    // 7) `event/observe` and `event/handle` succeed on non-matching event payload.
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: EVENT_MODELS_REFRESH.into(),
            payload: json!({"target": "other-provider"}),
            state: None,
            state_meta: None,
            turn: 1,
        })
        .unwrap(),
    )
    .await
    .unwrap();
    let ev_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_MODELS_REFRESH.into(),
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

    // 8) Clean `plugin/shutdown`.
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "contract_test".into() }).unwrap(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("plugin exit timeout")
        .unwrap();
    assert!(status.success(), "unexpected exit status: {status:?}");
}

#[tokio::test]
async fn peer_gemini_plugin_enable_disable_config_and_fail_closed_parity() {
    let unary_reply = || {
        Resp::raw(
            200,
            "application/json",
            json!({
                "candidates": [{
                    "finishReason": "STOP",
                    "content": { "role": "model", "parts": [{ "text": "gem-group-ok" }] }
                }],
                "usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 4, "totalTokenCount": 14 }
            })
            .to_string(),
        )
    };
    let srv = LoopbackServer::start(vec![unary_reply(), unary_reply()]).await;

    let dir = tempfile::tempdir().unwrap();
    let pdir = dir.path().join("gemini_plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let bin = find_models_bin();
    let manifest_raw = GEMINI_PLUGIN_TOML.replace(
        "cmd = [\"impromptu-gemini\"]",
        &format!("cmd = [{:?}]", bin.display().to_string()),
    );
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();

    let base_paths = format!("[plugins]\npaths = [{:?}]\n", pdir.display().to_string());

    // Case A0: `plugins/gemini` is OFF by default (`default_enabled = false`) with no config override.
    let cfg_default = dir.path().join("default_gemini.toml");
    std::fs::write(&cfg_default, &base_paths).unwrap();
    let mut oop_def = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_default)).unwrap());
    Box::pin(oop_def.prepare()).await.unwrap();
    assert!(
        impromptu_models::exec_model_for(&oop_def, "gemini/gemini-2.5-flash").is_none(),
        "gemini must be OFF by default when [plugins.gemini].enabled is unset"
    );

    // Case A: `[plugins.gemini] enabled = false` cleanly disables Gemini provider & `gemini_discover`.
    let cfg_no_gem = dir.path().join("no_gemini.toml");
    std::fs::write(&cfg_no_gem, format!("{base_paths}\n[plugins.gemini]\nenabled = false\n"))
        .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_no_gem)).unwrap());
    oop.prepare().await.unwrap();
    assert!(
        impromptu_models::exec_model_for(&oop, "gemini/gemini-2.5-flash").is_none(),
        "[plugins.gemini].enabled = false must remove gemini provider"
    );
    let mut ctx = Context::default();
    oop.register(&mut ctx);
    assert!(!ctx.funcs.iter().any(|f| f.name == TOOL_GEMINI_DISCOVER));
    drop(ctx);

    // Case B: `[plugins.gemini]` inline settings (default_model, base_url, api_key, stream) work
    // directly with zero dependency on `plugins/models` being loaded.
    let cfg_gem = dir.path().join("gem_inline.toml");
    std::fs::write(
        &cfg_gem,
        format!(
            "{base_paths}\n[plugins.gemini]\nenabled = true\ngrant_manifest = true\ndefault_model = \"gemini-2.5-flash\"\nbase_url = {:?}\napi_key = \"legacy-table-key\"\nstream = false\n",
            srv.base_url
        ),
    )
    .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_gem)).unwrap());
    oop.prepare().await.unwrap();
    let gem_pm =
        impromptu_models::exec_model_for(&oop, "gemini/gemini-2.5-flash").expect("gemini active");
    let mut noop = |_| {};
    let rep = gem_pm
        .for_model("gemini")
        .complete(&[Message::user("hello")], &[], &mut noop)
        .await
        .unwrap();
    assert_eq!(rep.text, "gem-group-ok");
    let rec0 = &srv.recorded()[0];
    assert_eq!(rec0.path, "/v1beta/models/gemini-2.5-flash:generateContent");
    assert_eq!(rec0.headers.get("x-goog-api-key").map(String::as_str), Some("legacy-table-key"));
    let mut ctx = Context::default();
    oop.register(&mut ctx);
    assert!(ctx.funcs.iter().any(|f| f.name == TOOL_GEMINI_DISCOVER));
    let q = EventQueue::default();
    ctx.dispatch_turn_event(
        Event::new(EVENT_CATALOG_DELTA, json!({"provider": "gemini"})),
        1,
        &q,
        &ctx.cancel.clone(),
    )
    .await
    .unwrap();
    drop(ctx);

    // Case C: Top-level `[gemini]` config section is also honored when `[plugins.gemini]` only sets policy.
    let cfg_top = dir.path().join("gem_top.toml");
    std::fs::write(
        &cfg_top,
        format!(
            "{base_paths}\n[plugins.gemini]\nenabled = true\ngrant_manifest = true\n\n[gemini]\nbase_url = {:?}\nallow_unauthenticated = true\nstream = false\n",
            srv.base_url
        ),
    )
    .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_top)).unwrap());
    oop.prepare().await.unwrap();
    let gem_pm =
        impromptu_models::exec_model_for(&oop, "gemini/gemini-2.5-flash").expect("gemini active");
    let rep = gem_pm.complete(&[Message::user("solo")], &[], &mut noop).await.unwrap();
    assert_eq!(rep.text, "gem-group-ok");

    // Case D: Malformed `[plugins.gemini]` config fails closed during `prepare()`.
    let cfg_bad_gem = dir.path().join("bad_gemini.toml");
    std::fs::write(
        &cfg_bad_gem,
        format!("{base_paths}\n[plugins.gemini]\nenabled = true\ngrant_manifest = true\ntimeout_secs = 0\n"),
    )
    .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_bad_gem)).unwrap());
    let err = oop.prepare().await.expect_err("malformed [plugins.gemini] must fail closed");
    assert!(err.contains("timeout_secs"), "unexpected error: {err}");
}

#[test]
fn gemini_spec_detection_and_non_finite_quota_header_resilience() {
    use impromptu_gemini::plugin::{is_gemini_model_spec, usage_to_catalog_delta};
    use impromptu_gemini::{GeminiQuotaHint, GeminiUsage, GeminiUsageEvent};
    use impromptu_models::wire::{QuotaPoolKind, DEFAULT_QUOTA_STALE_AFTER_MS};

    let t0 = 1_700_000_000_000_i64;
    assert!(is_gemini_model_spec("GEMINI:gemini-2.5-flash"));
    assert!(is_gemini_model_spec("Gemini/gemini-2.5-flash"));
    assert!(!is_gemini_model_spec("gateway:gemini-2.5-flash"));
    let delta = usage_to_catalog_delta(&GeminiUsageEvent {
        model_id: "gemini/gemini-2.5-flash".into(),
        bare_model: "gemini-2.5-flash".into(),
        surface: "gemini_api".into(),
        tier: "standard".into(),
        ts_ms: t0,
        latency_ms: 12,
        http_status: 429,
        is_429: true,
        usage: GeminiUsage::default(),
        error: Some("429".into()),
        quota: Some(GeminiQuotaHint {
            bucket_key: "gemini:standard:gemini-2.5-flash".into(),
            bucket_id: "standard:gemini-2.5-flash".into(),
            surface: "gemini_api".into(),
            capacity: Some(f64::NAN),
            capacity_unit: Some("RPM".into()),
            remaining_fraction: None,
            remaining_units_est: None,
            reset_time_ms: None,
            reset_after_ms: None,
            ratelimit_headers: Vec::new(),
        }),
    });
    let gem = delta
        .health_events
        .first()
        .and_then(|ev| ev.quota_profile.as_ref())
        .expect("gemini quota_profile emitted");
    assert_eq!(gem.pool_kind, QuotaPoolKind::Model);
    assert_eq!(gem.stale_after_ms, DEFAULT_QUOTA_STALE_AFTER_MS);
    assert!(gem.errors_429_tracked);
    assert_eq!(gem.circuit_open_until_ms, Some(t0 + 60_000));
    assert!(gem.clone().normalized().is_ok());
}
