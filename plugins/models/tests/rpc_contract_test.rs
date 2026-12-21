//! Contract tests for consolidated `plugins/models/` (including folded `gemini` capability group
//! and decoupled `quota_guard` policy group): `MethodSpec` catalog, `plugin.toml` parity,
//! `Value::Null` defaulting, schema bounds, fail-closed `-32602` config validation (both direct
//! `[gemini]` and backward-compatible `[plugins.gemini]` config keys), independent group disables,
//! and live `impromptu-models` NDJSON wire checks.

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
use impromptu_models::gemini::{
    gemini_config_schema, gemini_discover_tool_decl, gemini_host_methods, gemini_model_decl,
    methods, models_plugin_methods, GeminiDiscoverArgs, GeminiGroupConfig, EVENT_CATALOG_DELTA,
    EVENT_GEMINI_DISCOVERED, EVENT_GEMINI_USAGE, EVENT_MODELS_REFRESH, GEMINI_CAPABILITIES_ALLOW,
    GEMINI_EMITTED_EVENTS, GEMINI_OBSERVED_EVENTS, GEMINI_SCHEMES, GEMINI_TOOL_NAMES,
    MODELS_PLUGIN_TOML, MODELS_PLUGIN_VERSION, MODEL_NAME_GEMINI, RPC_VERSION,
    TOOL_GEMINI_DISCOVER,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::BufReader;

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
    specs
        .into_iter()
        .map(|spec| (spec.method.clone(), spec))
        .collect()
}

#[test]
fn consolidated_models_and_gemini_method_specs_and_plugin_toml_parity() {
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

    validate_hello_methods("models", &plugin_methods).unwrap();
    validate_hello_surface_methods("models", true, false, true, true, &plugin_methods).unwrap();

    let raw_manifest: PluginManifest = parse_toml_str(MODELS_PLUGIN_TOML).unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        "models",
        &std::env::temp_dir(),
        MODELS_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(manifest.name, "models");
    assert_eq!(manifest.version.as_deref(), Some(MODELS_PLUGIN_VERSION));
    assert_eq!(raw_manifest.rpc_version, Some(RPC_VERSION));
    assert_eq!(manifest.cmd, vec!["impromptu-models".to_string()]);
    assert!(raw_manifest.capabilities.allow_in_subagent);

    let groups_by_name: BTreeMap<&str, Option<impromptu_core::contracts::PluginGroupKind>> =
        manifest.groups.iter().map(|g| (g.name.as_str(), g.kind)).collect();
    assert_eq!(
        groups_by_name.get("models").copied().flatten(),
        Some(impromptu_core::contracts::PluginGroupKind::Capability)
    );
    assert_eq!(
        groups_by_name.get("gemini").copied().flatten(),
        Some(impromptu_core::contracts::PluginGroupKind::Capability)
    );
    assert_eq!(
        groups_by_name.get("quota_guard").copied().flatten(),
        Some(impromptu_core::contracts::PluginGroupKind::Policy)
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
    assert_eq!(hello.name.as_deref(), Some("models"));
    assert_eq!(hello.version.as_deref(), Some(MODELS_PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, RPC_VERSION);
    assert!(hello.models.contains(&gemini_model_decl()));
    assert!(hello.models.iter().any(|m| m.name == "models"));
    assert!(hello.tools.iter().any(|t| t.name == TOOL_GEMINI_DISCOVER));
    validate_hello_methods("models", &hello.methods).unwrap();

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
    assert_eq!(hello_cfg.name.as_deref(), Some("models"));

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
async fn independent_group_disables_and_legacy_plugins_gemini_config_parity() {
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
    let pdir = dir.path().join("models_plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let bin = find_models_bin();
    let manifest_raw = MODELS_PLUGIN_TOML.replace(
        "cmd = [\"impromptu-models\"]",
        &format!("cmd = [{:?}]", bin.display().to_string()),
    );
    std::fs::write(pdir.join("plugin.toml"), manifest_raw).unwrap();

    let base_policy = format!(
        "[plugins]\npaths = [{:?}]\n\n[plugins.models]\ngrant_manifest = true\n",
        pdir.display().to_string()
    );

    // Case A: `[plugins.gemini] enabled = false` disables Gemini provider & `gemini_discover`
    // while keeping `models` (`echo`) and `quota_guard` active.
    let cfg_no_gem = dir.path().join("no_gemini.toml");
    std::fs::write(&cfg_no_gem, format!("{base_policy}\n[plugins.gemini]\nenabled = false\n"))
        .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_no_gem)).unwrap());
    oop.prepare().await.unwrap();
    assert!(
        impromptu_models::exec_model_for(&oop, "gemini/gemini-2.5-flash").is_none(),
        "[plugins.gemini].enabled = false must remove gemini provider"
    );
    let echo_pm = impromptu_models::exec_model_for(&oop, "echo/test").expect("models provider must stay active");
    let mut noop = |_| {};
    let echo_rep =
        echo_pm.for_model("echo").complete(&[Message::user("hi")], &[], &mut noop).await.unwrap();
    assert_eq!(echo_rep.text, "echo: hi");
    let mut ctx = Context::default();
    oop.register(&mut ctx);
    assert!(!ctx.funcs.iter().any(|f| f.name == TOOL_GEMINI_DISCOVER));
    // `models` + `quota_guard` blocking hooks stay active and enforce 429 cooldowns.
    let q = EventQueue::default();
    let cancel = ctx.cancel.clone();
    let err_out = ctx
        .dispatch_turn_event(
            Event::new(
                "model.error",
                json!({"model": "echo", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 30_000}),
            ),
            1,
            &q,
            &cancel,
        )
        .await
        .unwrap();
    assert!(
        matches!(err_out.decision, Some(impromptu_turn::StepDecision::Park(_))),
        "quota_guard must park on 429 when only gemini is disabled, got {:?}",
        err_out.decision
    );
    let blocked = ctx
        .dispatch_turn_event(Event::new("model.call", json!({"model": "echo"})), 2, &q, &cancel)
        .await
        .unwrap();
    assert!(
        matches!(blocked.decision, Some(impromptu_turn::StepDecision::Park(_))),
        "quota_guard must stay active and park cooled model when only gemini is disabled, got {:?}",
        blocked.decision
    );
    drop(ctx);

    // Case B: `[plugins.quota_guard] enabled = false` + backward-compatible `[plugins.gemini]`
    // user settings (default_model, base_url, auth, stream) keep both `models` and `gemini`
    // functional with zero breaking config rename.
    let cfg_no_qg = dir.path().join("no_qg.toml");
    std::fs::write(
        &cfg_no_qg,
        format!(
            "{base_policy}\n[plugins.quota_guard]\nenabled = false\n\n[plugins.gemini]\ndefault_model = \"gemini-2.5-flash\"\nbase_url = {:?}\napi_key = \"legacy-table-key\"\nstream = false\n",
            srv.base_url
        ),
    )
    .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_no_qg)).unwrap());
    oop.prepare().await.unwrap();
    let gem_pm = impromptu_models::exec_model_for(&oop, "gemini/gemini-2.5-flash").expect("gemini active");
    assert!(impromptu_models::exec_model_for(&oop, "echo/test").is_some(), "models active");
    let rep = gem_pm
        .for_model("gemini")
        .complete(&[Message::user("hello")], &[], &mut noop)
        .await
        .unwrap();
    assert_eq!(rep.text, "gem-group-ok");
    let rec0 = &srv.recorded()[0];
    assert_eq!(rec0.path, "/v1beta/models/gemini-2.5-flash:generateContent");
    assert_eq!(rec0.headers.get("x-goog-api-key").map(String::as_str), Some("legacy-table-key"));
    let mut ctx_no_qg = Context::default();
    oop.register(&mut ctx_no_qg);
    let q2 = EventQueue::default();
    let no_qg_err = ctx_no_qg
        .dispatch_turn_event(
            Event::new(
                "model.error",
                json!({"model": "gemini/gemini-2.5-flash", "status": 429, "error_kind": "rate_limit", "retry_after_ms": 30_000}),
            ),
            1,
            &q2,
            &ctx_no_qg.cancel.clone(),
        )
        .await
        .unwrap();
    assert!(
        no_qg_err.decision.is_none(),
        "[plugins.quota_guard].enabled = false must not park on 429, got {:?}",
        no_qg_err.decision
    );
    let no_qg_call = ctx_no_qg
        .dispatch_turn_event(
            Event::new("model.call", json!({"model": "gemini/gemini-2.5-flash"})),
            2,
            &q2,
            &ctx_no_qg.cancel.clone(),
        )
        .await
        .unwrap();
    assert!(
        no_qg_call.decision.is_none(),
        "[plugins.quota_guard].enabled = false must not park model.call, got {:?}",
        no_qg_call.decision
    );
    drop(ctx_no_qg);

    // Case C: `[plugins.models] enabled = false` disables `models` provider/swap/fork tools
    // cleanly without panic while keeping `gemini` functional when `[plugins.gemini] enabled = true`.
    let cfg_no_models = dir.path().join("no_models.toml");
    std::fs::write(
        &cfg_no_models,
        format!(
            "[plugins]\npaths = [{:?}]\n\n[plugins.models]\nenabled = false\ngrant_manifest = true\n\n[plugins.gemini]\nenabled = true\nbase_url = {:?}\nallow_unauthenticated = true\nstream = false\n",
            pdir.display().to_string(),
            srv.base_url
        ),
    )
    .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_no_models)).unwrap());
    oop.prepare().await.unwrap();
    assert!(
        impromptu_models::exec_model_for(&oop, "echo/test").is_none(),
        "[plugins.models].enabled = false must remove models"
    );
    let gem_pm = impromptu_models::exec_model_for(&oop, "gemini/gemini-2.5-flash").expect("gemini remains enabled");
    let rep = gem_pm.complete(&[Message::user("solo")], &[], &mut noop).await.unwrap();
    assert_eq!(rep.text, "gem-group-ok");
    let mut ctx = Context::default();
    oop.register(&mut ctx);
    assert!(ctx.funcs.iter().any(|f| f.name == TOOL_GEMINI_DISCOVER));
    assert!(!ctx.funcs.iter().any(|f| f.name == "advisor"));
    // Disabling `models` leaves no dangling/panicking callback on `model.call` or `catalog.delta`.
    let q3 = EventQueue::default();
    ctx.dispatch_turn_event(
        Event::new("model.call", json!({"model": "gemini/gemini-2.5-flash"})),
        1,
        &q3,
        &ctx.cancel.clone(),
    )
    .await
    .unwrap();
    ctx.dispatch_turn_event(
        Event::new(EVENT_CATALOG_DELTA, json!({"provider": "gemini"})),
        1,
        &q3,
        &ctx.cancel.clone(),
    )
    .await
    .unwrap();
    drop(ctx);

    // Case D: Malformed `[plugins.gemini]` config fails closed during `prepare()` (never silently
    // swallowed by `.unwrap_or_default()`).
    let cfg_bad_gem = dir.path().join("bad_gemini.toml");
    std::fs::write(
        &cfg_bad_gem,
        format!("{base_policy}\n[plugins.gemini]\ntimeout_secs = 0\n"),
    )
    .unwrap();
    let mut oop = ExecPlugins::from_specs(load_plugins_from_config(Some(&cfg_bad_gem)).unwrap());
    let err = oop.prepare().await.expect_err("malformed [plugins.gemini] must fail closed");
    assert!(err.contains("timeout_secs"), "unexpected error: {err}");
}
