//! Contract tests for peer `packages/gemini/` (`impromptu-gemini`, `[contracts] model_provider = 1`):
//! `MethodSpec` catalog, `plugin.toml` parity, `Value::Null` defaulting, schema bounds, fail-closed
//! `-32602` config validation (`[gemini]` and `[plugins.gemini]`), and live NDJSON wire checks.

use agent_test_common::find_runfile;
use agent_test_common::http::{LoopbackServer, Resp};
use impromptu_core::agent::{
    Message, ModelCompleteParams, ModelCompleteResult, ModelErrorKind, ModelRpcError, StreamChunk,
    METHOD_MODEL_COMPLETE,
};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    core_contract_methods,
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    ConfigReloadParams,
    ConfigReloadResult,
    EventHandleResult,
    EventParams,
    GroupConfigEntry,
    HelloParams,
    HelloReply,
    PluginManifest,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolCallResult,
    ToolsListParams,
    ToolsListResult,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    validate_hello_methods_against, MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry,
    RPC_METHODS_METHOD,
};
use impromptu_core::tool::parse_null_default;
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

fn load_plugins_from_config(
    cfg_path: Option<&std::path::Path>,
) -> Result<Vec<impromptu_core::plugin::PluginSpec>, String> {
    use impromptu_core::pkg::runtime::{
        lookup_config_value, parse_config_str, reject_legacy_plugin_config_keys, ConfigFormat,
    };
    use impromptu_core::plugin::{
        is_spec_enabled_in_config, merge_scoped_plugin_config_stripping_enabled,
        parse_plugin_manifest_str, resolve_spec_group_configs, HostContext, PluginManifest,
        PluginsConfig,
    };
    let Some(cfg) = cfg_path.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let raw = std::fs::read_to_string(cfg)
        .map_err(|e| format!("failed to read {}: {e}", cfg.display()))?;
    let root_val = if raw.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        let fmt = ConfigFormat::from_path(cfg);
        parse_config_str(Some(fmt.as_str()), &raw)
            .map_err(|e| format!("{}: {e}", cfg.display()))?
    };
    let root_obj = root_val.as_object();
    if let Some(obj) = root_obj {
        reject_legacy_plugin_config_keys(obj, Some(cfg))?;
    }
    let section: PluginsConfig = match lookup_config_value(&root_val, "plugins") {
        None => PluginsConfig::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] in {}: {e}", cfg.display()))?,
    };
    let policies = section.parse_policies()?;
    let cfg_dir = cfg.parent();
    let host = HostContext {
        config_path: Some(cfg.to_path_buf()),
        cwd: std::env::current_dir().ok(),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for raw_path in &section.paths {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = std::path::PathBuf::from(trimmed);
        let entry = match cfg_dir {
            Some(base) if p.is_relative() => base.join(p),
            _ => p,
        };
        let (root_dir, manifest_path) = if entry.is_dir() {
            (entry.clone(), entry.join("plugin.toml"))
        } else {
            let dir = entry.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf();
            (dir, entry)
        };
        let manifest_raw = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
        let fallback = root_dir.file_name().and_then(|s| s.to_str()).unwrap_or("plugin");
        let parsed_manifest: PluginManifest =
            impromptu_core::pkg::runtime::parse_toml_str(&manifest_raw)?;
        let policy_key = parsed_manifest.name.as_deref().unwrap_or(fallback);
        let (mut spec, _) = parse_plugin_manifest_str(
            fallback,
            &root_dir,
            &manifest_raw,
            policies.get(policy_key),
        )?;
        if !spec.is_agent_oop_eligible() {
            continue;
        }
        spec.host = host.clone();
        let scope = spec.effective_scope();
        let mut merged = if scope.eq_ignore_ascii_case("store") {
            Value::Null
        } else {
            root_obj.and_then(|r| r.get(&spec.name)).cloned().unwrap_or(Value::Null)
        };
        merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            root_obj,
            scope,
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
            &std::collections::BTreeMap::new(),
        )?;
        spec.group_config_error = None;
        if !is_spec_enabled_in_config(&spec, root_obj, None, None) {
            continue;
        }
        if !seen.insert(spec.name.clone()) {
            return Err(format!("duplicate plugin name '{}'", spec.name));
        }
        out.push(spec);
    }
    Ok(out)
}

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

fn validate_gemini_hello_methods(methods: &[MethodSpec]) -> Result<(), String> {
    let mut contracts = core_contract_methods();
    contracts.push(MethodSpec::stream::<ModelCompleteParams, StreamChunk, ModelCompleteResult>(
        METHOD_MODEL_COMPLETE,
    ));
    validate_hello_methods_against(
        "gemini",
        methods,
        &contracts,
        &[METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN],
    )
}

async fn spawn_and_hello_spec(
    spec: &impromptu_core::plugin::PluginSpec,
) -> Result<(tokio::process::Child, RpcPeer, HelloReply), String> {
    let mut child = tokio::process::Command::new(&spec.cmd[0])
        .args(&spec.cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", spec.cmd[0]))?;
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    let hello = peer
        .call_typed::<HelloParams, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "contract-test".into(),
                runtime_id: 0,
                granted: spec.allowed.as_strings(),
                host: spec.host.clone(),
                config: spec.config.clone(),
                group_configs: spec.group_configs.clone(),
                auth_token: None,
            },
            Some(Duration::from_secs(30)),
            None,
        )
        .await;
    match hello {
        Ok(reply) => {
            if let Err(err) = validate_gemini_hello_methods(&reply.methods) {
                shutdown_oop(child, &peer).await;
                return Err(err);
            }
            Ok((child, peer, reply))
        }
        Err(err) => {
            shutdown_oop(child, &peer).await;
            Err(err.message)
        }
    }
}

async fn shutdown_oop(mut child: tokio::process::Child, peer: &RpcPeer) {
    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "contract_test".into() }).unwrap(),
        )
        .await;
    peer.close();
    let _ = child.wait().await;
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

    validate_gemini_hello_methods(&plugin_methods).unwrap();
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
    assert_eq!(setup.last_verified.as_deref(), Some("2026-12-30"));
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
        desc.contains("API-only")
            && desc.contains("acp")
            && desc.contains("explicit share grant")
            && !desc.contains("OneWay"),
        "expected API-only + explicit share grant acp guidance (no OneWay) in description, got: {desc}"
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
    validate_gemini_hello_methods(&hello.methods).unwrap();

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
    assert_eq!(bad_tool.unwrap_err().error_code(), Some(RpcErrorCode::InvalidParams));

    let unknown_tool = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallParams { name: "nope".into(), args: Value::Null, turn: 1 },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(unknown_tool.error_code(), Some(RpcErrorCode::MethodNotFound));
    assert_eq!(unknown_tool.message, "gemini: unknown tool 'nope'");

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

    // 7b) Disabling `gemini` via `config/reload` blocks `gemini_discover` and `model/complete`.
    let reload_off: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: BTreeMap::from([(
                    MODEL_NAME_GEMINI.to_string(),
                    GroupConfigEntry::disabled(),
                )]),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(reload_off.ok);
    assert!(reload_off.active_groups.is_empty());
    assert!(reload_off.tools.is_empty());
    let disabled_tool = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_GEMINI_DISCOVER.into(),
                args: Value::Null,
                turn: 2,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(disabled_tool.error_code(), Some(RpcErrorCode::MethodNotFound));
    assert_eq!(disabled_tool.message, format!("gemini: unknown tool '{TOOL_GEMINI_DISCOVER}'"));
    let disabled_comp = peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini/gemini-2.5-flash".into(),
                messages: vec![Message::user("hi")],
                ..Default::default()
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .unwrap_err();
    assert_eq!(disabled_comp.error_code(), Some(RpcErrorCode::InvalidParams));
    assert_eq!(ModelRpcError::from_rpc_error(disabled_comp).kind, ModelErrorKind::InvalidConfig);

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

    // Case A0: `packages/gemini` is OFF by default (`default_enabled = false`) with no config override.
    let cfg_default = dir.path().join("default_gemini.toml");
    std::fs::write(&cfg_default, &base_paths).unwrap();
    let specs_def = load_plugins_from_config(Some(&cfg_default)).unwrap();
    assert!(
        specs_def.is_empty(),
        "gemini must be OFF by default when [plugins.gemini].enabled is unset"
    );

    // Case A: `[plugins.gemini] enabled = false` cleanly disables Gemini provider & `gemini_discover`.
    let cfg_no_gem = dir.path().join("no_gemini.toml");
    std::fs::write(&cfg_no_gem, format!("{base_paths}\n[plugins.gemini]\nenabled = false\n"))
        .unwrap();
    let specs_no_gem = load_plugins_from_config(Some(&cfg_no_gem)).unwrap();
    assert!(
        specs_no_gem.is_empty(),
        "[plugins.gemini].enabled = false must remove gemini provider"
    );

    // Case B: `[plugins.gemini]` inline settings (default_model, base_url, api_key, stream) work
    // directly with zero dependency on `packages/models` being loaded.
    let cfg_gem = dir.path().join("gem_inline.toml");
    std::fs::write(
        &cfg_gem,
        format!(
            "{base_paths}\n[plugins.gemini]\nenabled = true\ngrant_manifest = true\ndefault_model = \"gemini-2.5-flash\"\nbase_url = {:?}\napi_key = \"legacy-table-key\"\nstream = false\n",
            srv.base_url
        ),
    )
    .unwrap();
    let specs_gem = load_plugins_from_config(Some(&cfg_gem)).unwrap();
    assert_eq!(specs_gem.len(), 1);
    let (child, gem_peer, hello_gem) =
        spawn_and_hello_spec(&specs_gem[0]).await.expect("gemini active");
    assert_eq!(hello_gem.models, vec![gemini_model_decl()]);
    let rep = gem_peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini".into(),
                messages: vec![Message::user("hello")],
                tool_specs: Vec::new(),
                stream: true,
                effort: None,
            },
            Some(Duration::from_secs(30)),
            None,
            |_| Ok(()),
        )
        .await
        .unwrap()
        .reply;
    assert_eq!(rep.text, "gem-group-ok");
    let rec0 = &srv.recorded()[0];
    assert_eq!(rec0.path, "/v1beta/models/gemini-2.5-flash:generateContent");
    assert_eq!(rec0.headers.get("x-goog-api-key").map(String::as_str), Some("legacy-table-key"));
    assert!(hello_gem.tools.iter().any(|t| t.name == TOOL_GEMINI_DISCOVER));
    assert!(!hello_gem.events.iter().any(|e| e.pattern == EVENT_CATALOG_DELTA));
    let delta_res: EventHandleResult = gem_peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_CATALOG_DELTA.into(),
                turn: 1,
                payload: json!({"provider": "gemini"}),
                ..Default::default()
            },
            Some(Duration::from_secs(10)),
            None,
        )
        .await
        .unwrap();
    assert!(delta_res.emit.is_empty());
    shutdown_oop(child, &gem_peer).await;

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
    let specs_top = load_plugins_from_config(Some(&cfg_top)).unwrap();
    assert_eq!(specs_top.len(), 1);
    let (child, gem_peer, hello_top) =
        spawn_and_hello_spec(&specs_top[0]).await.expect("gemini active");
    assert_eq!(hello_top.models, vec![gemini_model_decl()]);
    let rep = gem_peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "gemini/gemini-2.5-flash".into(),
                messages: vec![Message::user("solo")],
                tool_specs: Vec::new(),
                stream: true,
                effort: None,
            },
            Some(Duration::from_secs(30)),
            None,
            |_| Ok(()),
        )
        .await
        .unwrap()
        .reply;
    assert_eq!(rep.text, "gem-group-ok");
    shutdown_oop(child, &gem_peer).await;

    // Case D: Malformed `[plugins.gemini]` config fails closed during `plugin/hello`.
    let cfg_bad_gem = dir.path().join("bad_gemini.toml");
    std::fs::write(
        &cfg_bad_gem,
        format!("{base_paths}\n[plugins.gemini]\nenabled = true\ngrant_manifest = true\ntimeout_secs = 0\n"),
    )
    .unwrap();
    let specs_bad = load_plugins_from_config(Some(&cfg_bad_gem)).unwrap();
    assert_eq!(specs_bad.len(), 1);
    let err = match spawn_and_hello_spec(&specs_bad[0]).await {
        Err(err) => err,
        Ok((child, peer, _)) => {
            shutdown_oop(child, &peer).await;
            panic!("malformed [plugins.gemini] must fail closed");
        }
    };
    assert!(err.contains("timeout_secs"), "unexpected error: {err}");
}

#[test]
fn gemini_spec_detection_and_non_finite_quota_header_resilience() {
    use impromptu_gemini::plugin::{is_gemini_model_spec, usage_to_catalog_delta};
    use impromptu_gemini::{GeminiQuotaHint, GeminiUsage, GeminiUsageEvent};
    use impromptu_core::agent::models_wire::{QuotaPoolKind, DEFAULT_QUOTA_STALE_AFTER_MS};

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
