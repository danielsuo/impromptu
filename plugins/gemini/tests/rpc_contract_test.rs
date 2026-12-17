//! Contract tests for `plugins/gemini/` (`MethodSpec` catalog, `plugin.toml` parity,
//! `Value::Null` defaulting, schema bounds, fail-closed `-32602` config validation,
//! and live `impromptu-gemini` NDJSON wire checks).

use agent_test_common::find_runfile;
use agent_test_common::http::{LoopbackServer, Resp};
use impromptu_host::config::parse_toml_str;
use impromptu_host::plugin::{
    parse_plugin_manifest_str, validate_hello_methods, validate_hello_surface_methods,
    CallbackMode, EventHandleResult, EventParams, HelloParams, HelloReply, PluginManifest,
    PluginPolicyConfig, ShutdownParams, StateView, ToolCallParams, ToolCallResult,
    ToolsListParams, ToolsListResult, METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_host::parse_null_default;
use impromptu_host::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_gemini::{
    config_schema, gemini_discover_tool_decl, gemini_host_methods, gemini_model_decl,
    gemini_plugin_methods, methods, plugin_builder, GeminiDiscoverArgs, GeminiPluginConfig,
    GeminiRuntime, EVENT_CATALOG_DELTA, EVENT_GEMINI_DISCOVERED, EVENT_GEMINI_USAGE,
    EVENT_MODELS_REFRESH, GEMINI_CAPABILITIES_ALLOW, GEMINI_EMITTED_EVENTS, GEMINI_OBSERVED_EVENTS,
    GEMINI_PLUGIN_TOML, GEMINI_SCHEMES, GEMINI_TOOL_NAMES, MODEL_NAME_GEMINI, PLUGIN_NAME,
    PLUGIN_VERSION, RPC_VERSION, TOOL_GEMINI_DISCOVER,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::BufReader;

fn find_gemini_bin() -> PathBuf {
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
fn gemini_method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = gemini_plugin_methods();
    let host_methods = gemini_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(!host_methods.is_empty());
    assert!(all_methods.len() >= plugin_methods.len());
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, false, true, true, &plugin_methods).unwrap();

    let builder_methods = plugin_builder(GeminiRuntime::default())
        .method_specs()
        .unwrap();
    assert_eq!(
        specs_by_name(builder_methods),
        specs_by_name(plugin_methods)
    );

    let raw_manifest: PluginManifest = parse_toml_str(GEMINI_PLUGIN_TOML).unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        GEMINI_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(manifest.name, PLUGIN_NAME);
    assert_eq!(manifest.version.as_deref(), Some(PLUGIN_VERSION));
    assert_eq!(raw_manifest.rpc_version, Some(RPC_VERSION));
    assert_eq!(manifest.cmd, vec!["impromptu-gemini".to_string()]);
    assert!(raw_manifest.capabilities.allow_in_subagent);

    let cap_allow: BTreeSet<&str> = raw_manifest
        .capabilities
        .allow
        .iter()
        .map(String::as_str)
        .collect();
    let expected_allow: BTreeSet<&str> = GEMINI_CAPABILITIES_ALLOW.iter().copied().collect();
    assert_eq!(cap_allow, expected_allow);

    assert_eq!(raw_manifest.models.len(), 1);
    assert_eq!(raw_manifest.models[0].name, MODEL_NAME_GEMINI);
    assert_eq!(
        raw_manifest.models[0].schemes,
        GEMINI_SCHEMES
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(raw_manifest.models, vec![gemini_model_decl()]);

    let expected_observed: BTreeSet<&str> = GEMINI_OBSERVED_EVENTS.iter().copied().collect();
    let toml_callbacks: BTreeSet<&str> = manifest
        .callbacks
        .iter()
        .map(|c| c.pattern.as_str())
        .collect();
    assert_eq!(toml_callbacks, expected_observed);
    for cb in &manifest.callbacks {
        assert_eq!(cb.mode, CallbackMode::Observe);
        assert_eq!(cb.state, StateView::None);
    }

    let expected_emitted: BTreeSet<&str> = GEMINI_EMITTED_EVENTS.iter().copied().collect();
    let toml_emits: BTreeSet<&str> = raw_manifest.emits.iter().map(String::as_str).collect();
    let toml_cap_emits: BTreeSet<&str> = raw_manifest
        .capabilities
        .emit_allow
        .iter()
        .map(String::as_str)
        .collect();
    let toml_emit_allow: BTreeSet<&str> =
        manifest.emit_allow.iter().map(String::as_str).collect();
    assert_eq!(toml_emits, expected_emitted);
    assert_eq!(toml_cap_emits, expected_emitted);
    assert_eq!(toml_emit_allow, expected_emitted);
    assert!(expected_emitted.contains(EVENT_CATALOG_DELTA));
    assert!(expected_emitted.contains(EVENT_GEMINI_DISCOVERED));
    assert!(expected_emitted.contains(EVENT_GEMINI_USAGE));

    let toml_tool_names: BTreeSet<&str> = manifest.tools.iter().map(|t| t.name.as_str()).collect();
    let const_tool_names: BTreeSet<&str> = GEMINI_TOOL_NAMES.iter().copied().collect();
    assert_eq!(toml_tool_names, const_tool_names);
    assert_eq!(manifest.tools, vec![gemini_discover_tool_decl()]);
}

#[test]
fn gemini_config_and_tool_schemas_enforce_bounds_and_null_defaulting() {
    assert_eq!(
        GeminiPluginConfig::from_plugin_value(&Value::Null).unwrap(),
        GeminiPluginConfig::default()
    );
    assert_eq!(
        parse_null_default::<GeminiDiscoverArgs>(Value::Null).unwrap(),
        GeminiDiscoverArgs::default()
    );
    assert!(parse_null_default::<GeminiDiscoverArgs>(json!({"bogus": true})).is_err());
    assert!(parse_null_default::<GeminiDiscoverArgs>(json!({"write_store": "yes"})).is_err());

    let valid = GeminiPluginConfig::from_plugin_value(&json!({
        "default_model": "gemini-2.5-flash",
        "base_url": "http://127.0.0.1:8080",
        "api_version": "v1beta",
        "allow_unauthenticated": true,
        "timeout_secs": 30,
        "max_tokens": 1024,
        "temperature": 0.5,
        "tier": "paid",
        "headers": {"X-Custom": "ok"},
        "pricing": {
            "gemini-2.5-flash": {"input_per_1m": 0.15, "output_per_1m": 0.60}
        },
        "retry": {"max_retries": 1, "jitter_ratio": 0.5}
    }))
    .unwrap();
    assert_eq!(valid.timeout_secs, Some(30));

    // Reject non-object, unknown/typoed keys, empty strings, out-of-bounds numbers, and insecure URLs.
    for bad in [
        json!("not-an-object"),
        json!(123),
        json!(["bad"]),
        json!({"unknown_key": true}),
        json!({"retry": {"bogus": 1}}),
        json!({"pricing": {"gemini-2.5": {"input_per_1m": 1.0, "output_per_1m": 2.0, "extra": 3.0}}}),
        json!({"timeout_secs": 0}),
        json!({"max_tokens": 0}),
        json!({"temperature": -0.1}),
        json!({"retry": {"jitter_ratio": 1.5}}),
        json!({"pricing": {"gemini-2.5": {"input_per_1m": -1.0, "output_per_1m": 1.0}}}),
        json!({"pricing": {"": {"input_per_1m": 1.0, "output_per_1m": 1.0}}}),
        json!({"default_model": "  "}),
        json!({"model": ""}),
        json!({"base_url": ""}),
        json!({"base_url": "http://remote.example.com"}),
        json!({"base_url": "not-a-url"}),
        json!({"api_version": ""}),
        json!({"api_key_env": "  "}),
        json!({"tier": ""}),
        json!({"headers": {"Bad Header": "v"}}),
        json!({"headers": {"X-Ok": "bad\nval"}}),
    ] {
        assert!(
            GeminiPluginConfig::from_plugin_value(&bad).is_err(),
            "expected invalid GeminiPluginConfig for {bad}"
        );
    }

    let schema = config_schema();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["timeout_secs"]["minimum"], 1);
    assert_eq!(schema["properties"]["max_tokens"]["minimum"], 1);
    assert_eq!(schema["properties"]["temperature"]["minimum"], 0.0);
    assert_eq!(schema["properties"]["base_url"]["minLength"], 1);
    assert_eq!(schema["properties"]["default_model"]["minLength"], 1);
}

#[tokio::test]
async fn live_gemini_binary_ndjson_contract_and_fail_closed_hello() {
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

    let bin = find_gemini_bin();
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

    // 1) Fail-closed `-32602` on malformed/unknown/out-of-bounds `plugin/hello` `params.config`.
    for bad_cfg in [
        json!({"unknown_key": 1}),
        json!({"timeout_secs": 0}),
        json!({"base_url": "http://remote.example.com"}),
        json!("not-an-object"),
    ] {
        let err = peer
            .call_typed::<_, HelloReply>(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: RPC_VERSION,
                    config: bad_cfg.clone(),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect_err(&format!("expected -32602 for {bad_cfg}"));
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code());
    }

    // 2) `plugin/hello` with `Value::Null` config succeeds and advertises exact MethodSpecs & schema.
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
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.version.as_deref(), Some(PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, RPC_VERSION);
    assert_eq!(hello.config_schema, Some(config_schema()));
    assert_eq!(hello.models, vec![gemini_model_decl()]);
    assert_eq!(hello.tools, vec![gemini_discover_tool_decl()]);
    assert_eq!(
        specs_by_name(hello.methods),
        specs_by_name(gemini_plugin_methods())
    );

    // 3) Live `rpc/methods` matches `gemini_plugin_methods()` 1:1.
    let live_methods: Vec<MethodSpec> = peer
        .call_typed(RPC_METHODS_METHOD, &Value::Null, None, None)
        .await
        .unwrap();
    assert_eq!(
        specs_by_name(live_methods),
        specs_by_name(gemini_plugin_methods())
    );

    // 4) Live `tools/list` matches `gemini_discover_tool_decl()`.
    let listed: ToolsListResult = peer
        .call_typed(METHOD_TOOLS_LIST, &ToolsListParams::default(), None, None)
        .await
        .unwrap();
    assert_eq!(listed.tools, vec![gemini_discover_tool_decl()]);

    // 5) `plugin/hello` with valid non-null config updates effective config for subsequent RPCs.
    let hello_cfg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: vec!["events.emit".into()],
                config: json!({
                    "base_url": srv.base_url,
                    "allow_unauthenticated": true,
                    "timeout_secs": 15 }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello_cfg.name.as_deref(), Some(PLUGIN_NAME));

    // 6) `tools/call` with `args: Value::Null` defaults cleanly and rejects unknown keys.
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

    // 7) `event/observe` (notification) and `event/handle` succeed on non-matching event payload.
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

    // 8) Clean `plugin/shutdown` (notification).
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "contract_test".into(),
        })
        .unwrap(),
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
