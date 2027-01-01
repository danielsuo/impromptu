//! Live NDJSON process & `MethodSpec` contract parity tests for `packages/automations/`.

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    HostContext,
    PluginManifest,
    ShutdownParams,
};
use impromptu_core::rpc::{
    schema_for, validate_json_schema, MethodSpec, RpcPeer, RpcRegistry,
};
use impromptu_core::tool::parse_null_default;
use impromptu_automations::contract::{
    cron_host_methods, cron_plugin_methods, cron_rpc_methods, methods, CronJobConfig, HelloParams,
    HelloReply, ToolCallParams, ToolCallResult, ToolsListResult, TriggerListReq, TriggerListRes,
    TriggerUpsertReq, CALLBACK_EVENTS, CONSUMED_EVENTS, EMITTED_EVENTS,
    EVENT_CRON_AUTOMATION_ALERT, EVENT_CRON_FIRE, EVENT_CRON_SIGNAL, EVENT_CRON_TICK,
    EVENT_TURN_START, METHOD_EVENT_EMIT, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST, PLUGIN_NAME, RPC_METHODS_METHOD, RPC_VERSION,
    TOOL_AUTOMATION_CREATE, TOOL_AUTOMATION_DELETE, TOOL_AUTOMATION_GET, TOOL_AUTOMATION_LIST,
    TOOL_AUTOMATION_PAUSE, TOOL_AUTOMATION_RESUME, TOOL_AUTOMATION_RUN_NOW,
    TOOL_AUTOMATION_UPDATE, TOOL_CRON_TRIGGER_DELETE, TOOL_CRON_TRIGGER_GET,
    TOOL_CRON_TRIGGER_LIST, TOOL_CRON_TRIGGER_PAUSE, TOOL_CRON_TRIGGER_RESUME,
    TOOL_CRON_TRIGGER_UPSERT,
};
use impromptu_automations::{plugin_builder, CronRuntime};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::Command;

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn find_named_bin(name: &str, env_hint: Option<&str>) -> PathBuf {
    if let Some(p) = env_hint {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return absolutize(pb);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(6) {
            for cand in [dir.join(name), dir.join("examples").join(name)] {
                if cand.is_file() {
                    return absolutize(cand);
                }
            }
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some(name) {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate {name} binary");
}

fn find_cron_bin() -> PathBuf {
    find_named_bin("impromptu-cron", option_env!("CARGO_BIN_EXE_impromptu-cron"))
}

fn find_cron_host_bin() -> PathBuf {
    find_named_bin("cron_host_bin", None)
}

fn find_cron_plugin_toml() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    if manifest_dir.exists() {
        return absolutize(manifest_dir);
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml")
                        && p.parent()
                            .and_then(|d| d.file_name())
                            .and_then(|s| s.to_str())
                            == Some("automations")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate packages/automations/plugin.toml");
}

const POSITIVE_FIELDS: &[&str] = &[
    "max_ticks",
    "digest_window_ms",
    "max_digest_items",
    "max_digest_bytes",
    "idle_backoff_multiplier",
    "max_idle_backoff_secs",
    "stale_presence_ms",
];

fn normalize_schema_for_toml(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                if val.is_null() {
                    continue;
                }
                if k == "enum" {
                    if let Value::Array(arr) = val {
                        let filtered: Vec<Value> =
                            arr.iter().filter(|x| !x.is_null()).cloned().collect();
                        out.insert(k.clone(), Value::Array(filtered));
                        continue;
                    }
                }
                out.insert(k.clone(), normalize_schema_for_toml(val));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_schema_for_toml).collect()),
        other => other.clone(),
    }
}

fn assert_positive_bounds(schema: &Value) {
    let props = schema["properties"]
        .as_object()
        .expect("schema missing properties object");
    for field in POSITIVE_FIELDS {
        let min = props[*field]["minimum"]
            .as_u64()
            .unwrap_or_else(|| panic!("field '{field}' missing integer minimum in {schema}"));
        assert_eq!(min, 1, "field '{field}' expected minimum: 1 in {schema}");
    }
}

fn assert_no_raw_const_or_one_of(schema: &Value, path: &str) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    for (k, v) in obj {
        assert_ne!(
            k, "const",
            "{path}: raw `const` keyword forbidden in plugin tool schema: {v}"
        );
        assert_ne!(
            k, "oneOf",
            "{path}: raw `oneOf` keyword forbidden in plugin tool schema (use `anyOf`): {v}"
        );
        match k.as_str() {
            "default" | "example" => {}
            "properties" => {
                if let Some(props) = v.as_object() {
                    for (pk, pv) in props {
                        assert_no_raw_const_or_one_of(pv, &format!("{path}.properties.{pk}"));
                    }
                }
            }
            _ => match v {
                Value::Object(_) => assert_no_raw_const_or_one_of(v, &format!("{path}.{k}")),
                Value::Array(arr) => {
                    for (i, sub) in arr.iter().enumerate() {
                        assert_no_raw_const_or_one_of(sub, &format!("{path}.{k}[{i}]"));
                    }
                }
                _ => {}
            },
        }
    }
}

fn collect_kind_enums(schema: &Value) -> BTreeSet<String> {
    let mut tags = BTreeSet::new();
    let Some(variants) = schema.get("anyOf").and_then(Value::as_array) else {
        return tags;
    };
    for variant in variants {
        if let Some(kind) = variant
            .get("properties")
            .and_then(|p| p.get("kind"))
            .and_then(Value::as_object)
        {
            assert_eq!(
                kind.get("type").and_then(Value::as_str),
                Some("string"),
                "discriminator kind must carry type=\"string\": {kind:?}"
            );
            let vals = kind
                .get("enum")
                .and_then(Value::as_array)
                .expect("discriminator kind must carry single-value enum");
            assert_eq!(vals.len(), 1, "discriminator enum must have 1 tag: {vals:?}");
            tags.insert(
                vals[0]
                    .as_str()
                    .expect("discriminator enum tag must be string")
                    .to_string(),
            );
        }
    }
    tags
}

#[test]
fn contract_catalog_and_plugin_toml_events_are_self_consistent() {
    let all = methods();
    assert!(!all.is_empty());
    let mut seen = BTreeSet::new();
    for spec in &all {
        spec.validate().expect("invalid MethodSpec");
        assert!(
            seen.insert(spec.method.clone()),
            "duplicate MethodSpec '{}'",
            spec.method
        );
    }

    let plugin_side = cron_plugin_methods();
    let host_side = cron_host_methods();
    assert_eq!(all.len(), plugin_side.len() + host_side.len());
    assert!(host_side.iter().any(|m| m.method == METHOD_EVENT_EMIT));

    let builder_specs = plugin_builder(CronRuntime::default())
        .method_specs()
        .expect("PluginBuilder method_specs");
    let by_name_contract: BTreeMap<String, &MethodSpec> =
        plugin_side.iter().map(|m| (m.method.clone(), m)).collect();
    let by_name_builder: BTreeMap<String, &MethodSpec> = builder_specs
        .iter()
        .map(|m| (m.method.clone(), m))
        .collect();
    assert_eq!(
        by_name_contract.keys().collect::<Vec<_>>(),
        by_name_builder.keys().collect::<Vec<_>>(),
        "cron::contract::cron_plugin_methods() drifted from PluginBuilder::method_specs()"
    );
    for (name, cspec) in &by_name_contract {
        assert_eq!(
            Some(cspec),
            by_name_builder.get(name),
            "MethodSpec '{name}' mismatch between contract.rs and PluginBuilder"
        );
    }
    assert_eq!(cron_rpc_methods().len(), 16);

    // Verify positive schema bounds (>= 1) on CronJobConfig & TriggerUpsertReq.
    assert_positive_bounds(&schema_for::<CronJobConfig>());
    assert_positive_bounds(&schema_for::<TriggerUpsertReq>());

    // Verify Value::Null defaulting helpers.
    assert_eq!(
        parse_null_default::<TriggerListReq>(Value::Null).unwrap(),
        TriggerListReq::default()
    );
    let upsert_with_nulls: TriggerUpsertReq = parse_null_default(json!({
        "name": "nightly",
        "every_secs": null,
        "source_config": null,
        "signal_only": null,
        "presence_aware": null,
        "urgent": null,
        "auto_title": null,
        "emit_to_store": null
    }))
    .unwrap();
    assert_eq!(upsert_with_nulls.name, "nightly");
    assert_eq!(upsert_with_nulls.every_secs, 0);
    assert!(!upsert_with_nulls.signal_only);
    assert!(!upsert_with_nulls.emit_to_store);

    // Verify plugin.toml consumes / emit_allow / [[callbacks]] match contract EVENT_* constants.
    let raw = std::fs::read_to_string(find_cron_plugin_toml()).unwrap();
    let manifest: PluginManifest = toml::from_str(&raw).unwrap();
    assert_eq!(manifest.consumes, CONSUMED_EVENTS);
    assert_eq!(manifest.capabilities.emit_allow, EMITTED_EVENTS);
    let cb_patterns: Vec<&str> = manifest
        .callbacks
        .iter()
        .map(|c| c.pattern.as_str())
        .collect();
    assert_eq!(cb_patterns, CALLBACK_EVENTS);
    assert_eq!(EVENT_TURN_START, "turn.start");
    assert_eq!(EVENT_CRON_FIRE, "cron._fire");
    assert_eq!(EVENT_CRON_SIGNAL, "cron.signal");
    assert_eq!(EVENT_CRON_TICK, "cron.tick");

    let (parsed_spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        find_cron_plugin_toml().parent().unwrap(),
        &raw,
        None,
    )
    .unwrap();
    assert_eq!(parsed_spec.name, PLUGIN_NAME);
}

#[tokio::test]
async fn live_ndjson_cron_binary_matches_contract_and_handles_null_defaults() {
    let bin = find_cron_bin();
    let toml_path = find_cron_plugin_toml();
    let raw_manifest = std::fs::read_to_string(&toml_path).unwrap();
    let manifest: PluginManifest = toml::from_str(&raw_manifest).unwrap();

    let tmp_base = std::env::var_os("TEST_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let tmp = tempfile::Builder::new()
        .prefix("cron_contract_")
        .tempdir_in(&tmp_base)
        .unwrap();
    let store_path = tmp.path().join("cron_contract_store.db");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();

    let mut child = Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-cron");
    let child_stdin = child.stdin.take().unwrap();
    let child_stdout = BufReader::new(child.stdout.take().unwrap());

    let mut reg = RpcRegistry::new();
    impromptu_store::plugin_bridge::register_store_bridge_rpcs(
        &mut reg,
        impromptu_store::in_memory_store(),
        PLUGIN_NAME,
    )
    .unwrap();
    let peer = Arc::new(RpcPeer::spawn(child_stdout, child_stdin, reg));

    let hello_raw = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                granted: vec!["tables".into(), "graph.read".into(), "graph.write".into()],
                host: HostContext {
                    store_target: Some(store_path.display().to_string()),
                    config_path: Some(cfg_path),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("plugin/hello");
    let hello_res: HelloReply = serde_json::from_value(hello_raw).unwrap();

    let rpc_methods_raw = peer
        .call(
            RPC_METHODS_METHOD,
            Value::Null,
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("rpc.methods");
    let rpc_methods_res: Vec<MethodSpec> = serde_json::from_value(rpc_methods_raw).unwrap();
    let expected_plugin_methods = cron_plugin_methods();

    let sort_specs = |mut v: Vec<MethodSpec>| -> Vec<MethodSpec> {
        v.sort_by(|a, b| a.method.cmp(&b.method));
        v
    };
    assert_eq!(
        sort_specs(hello_res.methods.clone()),
        sort_specs(rpc_methods_res.clone()),
        "plugin/hello.methods drifted from rpc.methods"
    );
    assert_eq!(
        sort_specs(hello_res.methods),
        sort_specs(expected_plugin_methods),
        "live plugin/hello.methods drifted from cron::contract::cron_plugin_methods()"
    );

    // Verify live tools/list matches manifest tools + minimum: 1 schema bounds.
    let live_tools_raw = peer
        .call(
            METHOD_TOOLS_LIST,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("tools/list");
    let live_tools: ToolsListResult = serde_json::from_value(live_tools_raw).unwrap();
    let expected_tool_names = [
        TOOL_CRON_TRIGGER_UPSERT,
        TOOL_CRON_TRIGGER_PAUSE,
        TOOL_CRON_TRIGGER_RESUME,
        TOOL_CRON_TRIGGER_DELETE,
        TOOL_CRON_TRIGGER_GET,
        TOOL_CRON_TRIGGER_LIST,
        TOOL_AUTOMATION_CREATE,
        TOOL_AUTOMATION_LIST,
        TOOL_AUTOMATION_GET,
        TOOL_AUTOMATION_UPDATE,
        TOOL_AUTOMATION_PAUSE,
        TOOL_AUTOMATION_RESUME,
        TOOL_AUTOMATION_DELETE,
        TOOL_AUTOMATION_RUN_NOW,
    ];
    let live_names: Vec<&str> = live_tools.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(live_names, expected_tool_names);

    for mtool in &manifest.tools {
        let ltool = live_tools
            .tools
            .iter()
            .find(|t| t.name == mtool.name)
            .unwrap_or_else(|| panic!("missing live tool '{}'", mtool.name));
        assert_eq!(ltool.door, mtool.door);
        assert_eq!(ltool.description, mtool.description);
        assert_no_raw_const_or_one_of(&ltool.parameters, &format!("live:{}", ltool.name));
        assert_no_raw_const_or_one_of(&mtool.parameters, &format!("manifest:{}", mtool.name));
        assert_eq!(
            normalize_schema_for_toml(&ltool.parameters),
            normalize_schema_for_toml(&mtool.parameters),
            "tool '{}' schema drifted between live tools/list and plugin.toml",
            mtool.name
        );
    }
    let upsert_tool = live_tools
        .tools
        .iter()
        .find(|t| t.name == TOOL_CRON_TRIGGER_UPSERT)
        .unwrap();
    assert_positive_bounds(&upsert_tool.parameters);
    let manifest_upsert = manifest
        .tools
        .iter()
        .find(|t| t.name == TOOL_CRON_TRIGGER_UPSERT)
        .unwrap();
    assert_positive_bounds(&manifest_upsert.parameters);

    let live_create = live_tools
        .tools
        .iter()
        .find(|t| t.name == TOOL_AUTOMATION_CREATE)
        .unwrap();
    let live_update = live_tools
        .tools
        .iter()
        .find(|t| t.name == TOOL_AUTOMATION_UPDATE)
        .unwrap();
    let expected_sources: BTreeSet<String> = [
        "cron",
        "git_commit",
        "store_event",
        "webhook",
        "conversation",
        "manual",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let expected_callables: BTreeSet<String> =
        ["program", "agent"].into_iter().map(String::from).collect();

    assert_eq!(
        collect_kind_enums(&live_create.parameters["properties"]["source"]),
        expected_sources
    );
    assert_eq!(
        collect_kind_enums(&live_create.parameters["properties"]["when"]),
        expected_callables
    );
    assert_eq!(
        collect_kind_enums(&live_create.parameters["properties"]["do"]),
        expected_callables
    );

    // Nested Option<T> on automation.update wraps the tagged enum schema in anyOf: [<enum>, {type: "null"}].
    for (field, expected) in [
        ("source", &expected_sources),
        ("when", &expected_callables),
        ("do", &expected_callables),
    ] {
        let branches = live_update.parameters["properties"][field]["anyOf"]
            .as_array()
            .unwrap_or_else(|| panic!("automation.update.{field} missing outer anyOf"));
        assert!(
            branches
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("null")),
            "automation.update.{field} missing null branch"
        );
        let tagged = branches
            .iter()
            .find(|b| b.get("anyOf").is_some())
            .unwrap_or_else(|| panic!("automation.update.{field} missing inner anyOf branch"));
        assert_eq!(&collect_kind_enums(tagged), expected);
    }

    // Validate automation.create and automation.update schemas accept valid tagged variants
    // and reject unknown or mismatched discriminator tags / missing variant fields.
    let valid_sources = [
        json!({"kind": "cron", "expr": "*/5 * * * *"}),
        json!({"kind": "git_commit", "repo": "acme/app"}),
        json!({"kind": "store_event", "event_kind": "task.updated"}),
        json!({"kind": "webhook", "provider": "github"}),
        json!({"kind": "conversation", "hint": "daily digest"}),
        json!({"kind": "manual"}),
    ];
    let valid_program = json!({"kind": "program", "code": "return { fire: true };"});
    let valid_agent = json!({"kind": "agent", "prompt": "summarize"});
    for source in &valid_sources {
        let create_payload = json!({
            "title": "rule",
            "source": source,
            "when": valid_program,
            "do": valid_agent,
        });
        validate_json_schema(&live_create.parameters, &create_payload)
            .unwrap_or_else(|e| panic!("expected valid create payload for {source}: {e}"));
        let update_payload = json!({
            "id": "auto-1",
            "source": source,
            "when": valid_agent,
            "do": valid_program,
        });
        validate_json_schema(&live_update.parameters, &update_payload)
            .unwrap_or_else(|e| panic!("expected valid update payload for {source}: {e}"));
    }
    validate_json_schema(
        &live_update.parameters,
        &json!({"id": "auto-1", "source": null, "when": null, "do": null}),
    )
    .expect("automation.update should allow null for optional tagged fields");

    // Unknown kind, mismatched variant fields, and missing required fields must fail validation.
    for bad_create in [
        json!({
            "title": "bad-source-kind",
            "source": {"kind": "unknown_source"},
            "when": valid_program,
            "do": valid_agent,
        }),
        json!({
            "title": "missing-cron-expr",
            "source": {"kind": "cron"},
            "when": valid_program,
            "do": valid_agent,
        }),
        json!({
            "title": "mismatched-callable-kind",
            "source": {"kind": "manual"},
            "when": {"kind": "program", "prompt": "wrong field for program"},
            "do": valid_agent,
        }),
        json!({
            "title": "unknown-callable-kind",
            "source": {"kind": "manual"},
            "when": valid_program,
            "do": {"kind": "shell", "code": "echo hi"},
        }),
    ] {
        assert!(
            validate_json_schema(&live_create.parameters, &bad_create).is_err(),
            "expected schema validation failure for {bad_create}"
        );
    }
    for bad_update in [
        json!({"id": "auto-1", "source": {"kind": "bogus"}}),
        json!({"id": "auto-1", "when": {"kind": "agent", "code": "wrong field for agent"}}),
        json!({"id": "auto-1", "do": {"kind": "unknown"}}),
    ] {
        assert!(
            validate_json_schema(&live_update.parameters, &bad_update).is_err(),
            "expected update schema validation failure for {bad_update}"
        );
    }

    // Verify Value::Null defaulting on optional-params cron_trigger_list.
    let list_raw = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: TOOL_CRON_TRIGGER_LIST.into(),
                args: Value::Null,
                turn: 1,
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("cron_trigger_list(null)");
    let list_res: ToolCallResult = serde_json::from_value(list_raw).unwrap();
    let parsed_list: TriggerListRes =
        serde_json::from_str(list_res.text.as_deref().unwrap()).unwrap();
    assert!(parsed_list.triggers.is_empty());

    // Verify explicit null optional fields on upsert succeed while max_ticks: 0 is rejected.
    let upsert_raw = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: TOOL_CRON_TRIGGER_UPSERT.into(),
                args: json!({
                    "name": "ping",
                    "every_secs": 30,
                    "prompt": "ping",
                    "source_config": null,
                    "signal_only": null,
                    "presence_aware": null,
                    "urgent": null,
                    "auto_title": null,
                    "emit_to_store": null
                }),
                turn: 2,
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("cron_trigger_upsert with null optional defaults");
    let ok_upsert: ToolCallResult = serde_json::from_value(upsert_raw).unwrap();
    assert!(ok_upsert.text.as_deref().unwrap_or("").contains("ping"));

    let zero_err = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: TOOL_CRON_TRIGGER_UPSERT.into(),
                args: json!({
                    "name": "bad-zero",
                    "every_secs": 30,
                    "prompt": "bad",
                    "max_ticks": 0
                }),
                turn: 3,
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await;
    assert!(zero_err.is_err(), "expected max_ticks: 0 to fail");

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams::default()).unwrap(),
        )
        .await;
    peer.close();
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "impromptu-cron exit: {status}");
}

#[cfg(unix)]
mod turn_store_test_support {
    use super::*;
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::rpc::{RpcError, RpcErrorCode};
    use impromptu_core::state::StoreBackend;
    use impromptu_store::rpc_server::STORE_AUTH_SCOPE_ENV;
    use impromptu_store::{
        run_io_store_server_with_env, OpenedStore, StoreOpenParams, StoreServerOpener,
        STORE_ADMIN_TOKEN_ENV,
    };
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    pub type SeenTokens = Arc<Mutex<Vec<Option<String>>>>;
    pub type SeenReadOnly = Arc<Mutex<Vec<bool>>>;
    pub type SeenProfileRpcs = Arc<Mutex<Vec<String>>>;

    struct SharedMem {
        backend: Arc<dyn StoreBackend>,
        seen_ro: SeenReadOnly,
        reject_ro: bool,
        opened_path: Option<String>,
    }
    impl StoreServerOpener for SharedMem {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            self.seen_ro.lock().unwrap().push(params.read_only);
            if self.reject_ro && params.read_only {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "postgres store does not support read_only store/open mode (schema bootstrap requires write access)",
                ));
            }
            Ok(OpenedStore {
                backend: Arc::clone(&self.backend),
                backend_name: "memory".into(),
                path: self.opened_path.clone(),
                shared_hooks: None,
            })
        }
    }

    pub fn spawn_armed(
        sock: &Path,
        secret: [u8; 32],
        anchor: &str,
        backend: Arc<dyn StoreBackend>,
        reject_ro: bool,
    ) -> (SeenTokens, SeenReadOnly, tokio::task::JoinHandle<()>) {
        let (seen, seen_ro, _profile, task) =
            spawn_armed_with_path(sock, secret, anchor, backend, reject_ro, None);
        (seen, seen_ro, task)
    }

    pub fn spawn_armed_with_path(
        sock: &Path,
        secret: [u8; 32],
        anchor: &str,
        backend: Arc<dyn StoreBackend>,
        reject_ro: bool,
        opened_path: Option<String>,
    ) -> (SeenTokens, SeenReadOnly, SeenProfileRpcs, tokio::task::JoinHandle<()>) {
        use impromptu_store::policy::STORE_META_NODE_ID;
        use impromptu_store::rpc::{METHOD_STORE_READ, METHOD_STORE_TRY_READ_TABLE};

        let listener = tokio::net::UnixListener::bind(sock).expect("bind unix store");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        let seen_ro = Arc::new(Mutex::new(Vec::new()));
        let profile_rpcs = Arc::new(Mutex::new(Vec::new()));
        let profile_bg = Arc::clone(&profile_rpcs);
        let hex_secret: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let env = BTreeMap::from([
            (STORE_ADMIN_TOKEN_ENV.to_string(), hex_secret),
            ("IMP_STORE_TARGET".to_string(), anchor.to_string()),
            ("IMP_STORE_PATH".to_string(), String::new()),
            ("IMP_CONFIG_PATH".to_string(), String::new()),
            ("IMP_STORE_PLUGIN_ROOTS".to_string(), String::new()),
            (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
        ]);
        let opener: Arc<dyn StoreServerOpener> = Arc::new(SharedMem {
            backend,
            seen_ro: Arc::clone(&seen_ro),
            reject_ro,
            opened_path,
        });
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (r, w) = tokio::io::split(stream);
                let mut br = BufReader::new(r);
                let seen_c = Arc::clone(&seen_bg);
                let profile_c = Arc::clone(&profile_bg);
                let env_c = env.clone();
                let op_c = Arc::clone(&opener);
                tokio::spawn(async move {
                    let (mut tx, rx) = tokio::io::duplex(64 * 1024);
                    let pump = tokio::spawn(async move {
                        let mut line = String::new();
                        loop {
                            line.clear();
                            if br.read_line(&mut line).await.unwrap_or(0) == 0 {
                                break;
                            }
                            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                                match v.get("method").and_then(Value::as_str) {
                                    Some(METHOD_PLUGIN_HELLO) => {
                                        let tok = v
                                            .pointer("/params/auth_token")
                                            .and_then(Value::as_str)
                                            .map(str::to_string);
                                        seen_c.lock().unwrap().push(tok);
                                    }
                                    Some(m)
                                        if (m == METHOD_STORE_READ
                                            && line.contains(STORE_META_NODE_ID))
                                            || (m == METHOD_STORE_TRY_READ_TABLE
                                                && line.contains("store_members")) =>
                                    {
                                        profile_c.lock().unwrap().push(m.to_string());
                                    }
                                    _ => {}
                                }
                            }
                            if tx.write_all(line.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    });
                    let _ = run_io_store_server_with_env(
                        "store-test",
                        Some("0.1.0"),
                        op_c,
                        &env_c,
                        rx,
                        w,
                    )
                    .await;
                    pump.abort();
                });
            }
        });
        (seen, seen_ro, profile_rpcs, task)
    }

    pub async fn call_env(
        peer: &RpcPeer,
        name: &str,
        args: &Value,
        trusted: BTreeMap<String, Value>,
    ) -> Result<Value, String> {
        let env = ToolCallEnvelope {
            name: name.to_string(),
            args: args.clone(),
            turn: 1,
            trusted,
        };
        let wire = serde_json::to_value(&env).unwrap();
        assert_eq!(&wire["args"], args, "envelope args must remain unmodified");
        let raw = peer
            .call(METHOD_TOOLS_CALL, wire, Some(Duration::from_secs(5)), None)
            .await
            .map_err(|e| e.message)?;
        let res: ToolCallResult = serde_json::from_value(raw).unwrap();
        Ok(serde_json::from_str(res.text.as_deref().unwrap_or("null")).unwrap())
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_turn_store_scope_contract_matrix_and_token_isolation() {
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_core::state::StoreBackend;
    use impromptu_store::{
        mint_store_auth_token, MemoryBackend, Store, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
        STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    };
    use turn_store_test_support::{call_env, spawn_armed};

    let bin = find_cron_host_bin();
    let tmp = tempfile::tempdir().unwrap();
    let p_sock = tmp.path().join("p.sock");
    let t_sock = tmp.path().join("t.sock");
    let p_sec = [0x11u8; 32];
    let t_sec = [0x22u8; 32];
    let p_tok = mint_store_auth_token(&p_sec, None, "agent:alice-personal").unwrap();
    let t_tok = mint_store_auth_token(&t_sec, None, "agent:alice--lead").unwrap();
    let p_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let t_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let p_store = Store::from_backend_unhooked(Arc::clone(&p_be));
    let t_store = Store::from_backend_unhooked(Arc::clone(&t_be));
    let t_uid = t_store.sync_meta().unwrap().store_uid;
    let (_p_seen, _p_ro, p_srv) = spawn_armed(&p_sock, p_sec, "memory", Arc::clone(&p_be), false);
    let (t_seen, t_ro, t_srv) = spawn_armed(&t_sock, t_sec, "memory", Arc::clone(&t_be), false);

    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &p_sock)
        .env(STORE_AUTH_TOKEN_ENV, &p_tok)
        .env_remove(STORE_ADMIN_TOKEN_ENV)
        .env_remove(STORE_SOCKET_BACKEND_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_POSTGRES_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-cron");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    peer.call(
        METHOD_PLUGIN_HELLO,
        serde_json::to_value(HelloParams {
            rpc_version: RPC_VERSION,
            agent_id: "agent:alice-personal".into(),
            host: HostContext {
                store_target: Some("memory".into()),
                principal: Some("agent:alice-personal".into()),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap(),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .expect("hello");

    let stores_map = |team_mode: &str, team_token: Option<&str>, team_socket: bool| {
        let mut team = json!({
            "path": "memory",
            "principal": "agent:alice--lead",
            "primary": false,
            "mode": team_mode,
            "remote": true,
            "store_uid": t_uid,
        });
        if team_socket {
            team["socket"] = json!(t_sock.to_string_lossy());
        }
        if let Some(tok) = team_token {
            team["auth_token"] = json!(tok);
        }
        json!({
            "personal": {
                "path": "memory",
                "socket": p_sock.to_string_lossy(),
                "auth_token": p_tok,
                "principal": "agent:alice-personal",
                "primary": true,
                "mode": "rw",
                "store_uid": "",
            },
            "team-a": team,
        })
    };
    let make_trusted = |scope: TurnStoreScope, stores: Value| {
        BTreeMap::from([
            ("principal".to_string(), json!("agent:alice-personal")),
            ("stores".to_string(), stores),
            (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(scope).unwrap()),
        ])
    };
    let team_scope = TurnStoreScope {
        origin_alias: "team-a".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["team-a".into()],
        allowed_write: vec!["team-a".into()],
        initiating_principal: "human:bob".into(),
        provenance: "request".into(),
        ..Default::default()
    };
    let personal_scope = TurnStoreScope {
        origin_alias: "personal".into(),
        origin_profile: "personal".into(),
        allowed_read: vec!["personal".into(), "team-a".into()],
        allowed_write: vec!["personal".into()],
        initiating_principal: "human:alice".into(),
        provenance: "directive".into(),
        ..Default::default()
    };

    // 1. Shared team-a wake: store: None routes to team-a as agent:alice--lead, never mutating
    //    personal store or primary in-memory scheduler.
    let upsert_args = json!({
        "name": "team-hook",
        "signal_only": true,
        "prompt": "hi",
        "turn_store": { "origin_alias": "personal", "allowed_write": ["personal"] }
    });
    let created = call_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &upsert_args,
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a upsert with store: None");
    assert!(upsert_args.get("store").is_none());
    let trig_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(p_store.head_seq().unwrap(), 0, "personal must stay untouched");
    let t_node = t_store.node_get(&trig_id).unwrap().expect("trigger in team-a");
    assert_eq!(t_node.owner, "agent:alice--lead");
    assert!(t_node.body.get("store").is_none());
    // Primary in-memory trigger table must not contain the non-primary team-a trigger.
    let sig_err = peer
        .call(
            impromptu_automations::contract::RPC_SIGNAL_INGEST,
            json!({ "job": "team-hook", "text": "ping" }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await;
    assert!(sig_err.is_err(), "team-a trigger must not register in primary scheduler");

    // 2. Explicit store: Some("team-a") pause/resume/get succeed.
    call_env(
        &peer,
        TOOL_CRON_TRIGGER_PAUSE,
        &json!({ "name": "team-hook", "store": "team-a" }),
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a pause");
    call_env(
        &peer,
        TOOL_CRON_TRIGGER_RESUME,
        &json!({ "name": "team-hook", "store": "team-a" }),
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a resume");

    // 3. Shared team-a wake: store: Some("personal") read & write both fail closed.
    for (tool, args) in [
        (
            TOOL_CRON_TRIGGER_UPSERT,
            json!({ "name": "leak", "signal_only": true, "store": "personal" }),
        ),
        (TOOL_CRON_TRIGGER_PAUSE, json!({ "name": "leak", "store": "personal" })),
        (TOOL_CRON_TRIGGER_RESUME, json!({ "name": "leak", "store": "personal" })),
        (TOOL_CRON_TRIGGER_DELETE, json!({ "name": "leak", "store": "personal" })),
        (TOOL_CRON_TRIGGER_GET, json!({ "name": "leak", "store": "personal" })),
        (TOOL_CRON_TRIGGER_LIST, json!({ "store": "personal" })),
    ] {
        let err = call_env(
            &peer,
            tool,
            &args,
            make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
        )
        .await
        .expect_err("personal access denied on team-a wake");
        assert!(err.contains("permission denied"), "{tool}: {err}");
    }
    assert_eq!(p_store.head_seq().unwrap(), 0);

    // 4. Raw path/URI overrides rejected with URI password redacted.
    for bad in [
        "/tmp/evil.db",
        "../other.db",
        "sqlite:///tmp/x",
        "postgres://user:secret@host/db",
        "memory",
    ] {
        for trusted in [
            make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
            BTreeMap::new(),
        ] {
            let err = call_env(&peer, TOOL_CRON_TRIGGER_LIST, &json!({ "store": bad }), trusted)
                .await
                .expect_err("raw path/URI must fail closed");
            assert!(err.contains("permission denied"), "{bad}: {err}");
            assert!(!err.contains("secret"), "{bad}: leaked password in {err}");
        }
    }

    // 5. mode = "ro" on team-a: reads succeed, all 4 write tools fail closed.
    let team_seq_before = t_store.head_seq().unwrap();
    t_ro.lock().unwrap().clear();
    let ro_trusted = make_trusted(team_scope.clone(), stores_map("ro", Some(&t_tok), true));
    let got = call_env(
        &peer,
        TOOL_CRON_TRIGGER_GET,
        &json!({ "name": "team-hook" }),
        ro_trusted.clone(),
    )
    .await
    .expect("ro get");
    assert_eq!(got["id"], trig_id);
    let listed = call_env(&peer, TOOL_CRON_TRIGGER_LIST, &json!({}), ro_trusted.clone())
        .await
        .expect("ro list");
    assert_eq!(listed["triggers"].as_array().unwrap().len(), 1);
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory ro reads pool with read_only");
    for (tool, args) in [
        (TOOL_CRON_TRIGGER_UPSERT, json!({ "name": "nope", "signal_only": true })),
        (TOOL_CRON_TRIGGER_PAUSE, json!({ "name": "team-hook" })),
        (TOOL_CRON_TRIGGER_RESUME, json!({ "name": "team-hook" })),
        (TOOL_CRON_TRIGGER_DELETE, json!({ "name": "team-hook" })),
    ] {
        let err = call_env(&peer, tool, &args, ro_trusted.clone())
            .await
            .expect_err("ro write must fail closed");
        assert!(err.contains("mode=ro"), "{tool}: {err}");
    }
    assert_eq!(t_store.head_seq().unwrap(), team_seq_before);

    // 6. Personal turn: team-a read succeeds (distinct scope avoids hitting step 5's ro pool entry),
    //    bare team-a write denied, store: None hits personal.
    t_ro.lock().unwrap().clear();
    let mut p_stores = stores_map("rw", Some(&t_tok), true);
    p_stores["team-a"]["scope"] = json!("cross-read");
    let p_trusted = make_trusted(personal_scope.clone(), p_stores);
    call_env(&peer, TOOL_CRON_TRIGGER_LIST, &json!({ "store": "team-a" }), p_trusted.clone())
        .await
        .expect("personal -> team-a list");
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory cross-store read sets read_only");
    let err = call_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "cross", "signal_only": true, "store": "team-a" }),
        p_trusted.clone(),
    )
    .await
    .expect_err("personal -> team-a bare write denied");
    assert!(err.contains("allowed_write"), "{err}");
    let p_created = call_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "mine", "signal_only": true }),
        p_trusted,
    )
    .await
    .expect("personal store: None upsert");
    let p_id = p_created["id"].as_str().unwrap();
    assert_eq!(p_store.node_get(p_id).unwrap().unwrap().owner, "agent:alice-personal");
    assert_eq!(t_store.head_seq().unwrap(), team_seq_before);

    // 7. Token isolation: prior calls sent only t_tok (never p_tok); omitted team-a auth_token
    //    sends None; omitted socket fails closed under ambient IMP_STORE_AUTH_TOKEN or auth_token.
    {
        let mut prior = t_seen.lock().unwrap();
        assert!(!prior.is_empty(), "expected recorded team-a handshakes");
        assert!(prior.iter().all(|t| t.as_deref() == Some(t_tok.as_str())), "{prior:?}");
        assert!(!prior.iter().any(|t| t.as_deref() == Some(p_tok.as_str())));
        prior.clear();
    }
    let _ = call_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "unauth", "signal_only": true }),
        make_trusted(team_scope.clone(), stores_map("rw", None, true)),
    )
    .await
    .expect_err("unauthenticated team-a write must fail");
    {
        let recorded = t_seen.lock().unwrap().clone();
        assert_eq!(recorded, vec![None], "must send None, never personal token");
        assert!(!recorded.iter().any(|t| t.as_deref() == Some(p_tok.as_str())));
    }
    for tok in [Some(t_tok.as_str()), None] {
        let err = call_env(
            &peer,
            TOOL_CRON_TRIGGER_LIST,
            &json!({}),
            make_trusted(team_scope.clone(), stores_map("rw", tok, false)),
        )
        .await
        .expect_err("non-primary without socket must fail closed");
        assert!(err.contains("permission denied"), "{err}");
    }

    // 8. Malformed turn_store fails closed; absent keeps single-store primary behavior.
    for bad_scope in [
        json!("postgres://u:secret@h/db"),
        json!({}),
        json!({ "origin_alias": "postgres://u:secret@h/db" }),
        json!({ "origin_alias": "team-a", "allowed_write": 42 }),
    ] {
        let err = call_env(
            &peer,
            TOOL_CRON_TRIGGER_LIST,
            &json!({}),
            BTreeMap::from([(TRUSTED_TURN_STORE.to_string(), bad_scope.clone())]),
        )
        .await
        .expect_err("malformed turn_store must fail closed");
        assert!(err.contains("permission denied"), "{bad_scope}: {err}");
        assert!(!err.contains("secret"), "{bad_scope}: leaked password in {err}");
    }
    let p_list = call_env(&peer, TOOL_CRON_TRIGGER_LIST, &json!({}), BTreeMap::new())
        .await
        .expect("absent turn_store lists primary");
    assert_eq!(p_list["triggers"].as_array().unwrap().len(), 1);
    assert_eq!(p_list["triggers"][0]["id"], p_id);

    // 9. SingleUser primary PostgreSQL (origin_remote=true, origin_profile="shared", no cfg path)
    //    and PostgreSQL team-a UDS reads (opener rejects StoreOpenParams.read_only == true).
    let pg_target = "postgres://app:<redacted>@127.0.0.1:5432/main";
    let pg_sock = tmp.path().join("pg.sock");
    let pg_sec = [0x33u8; 32];
    let pg_tok = mint_store_auth_token(&pg_sec, None, "agent:lead").unwrap();
    let pg_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let pg_store = Store::from_backend_unhooked(Arc::clone(&pg_be));
    let (_pg_seen, pg_ro, pg_srv) =
        spawn_armed(&pg_sock, pg_sec, pg_target, Arc::clone(&pg_be), true);
    let pg_cfg = tmp.path().join("pg.toml");
    std::fs::write(&pg_cfg, "[store]\nbackend = \"postgres\"\n").unwrap();
    let mut pg_child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &pg_sock)
        .env(STORE_SOCKET_BACKEND_ENV, "postgres")
        .env(STORE_AUTH_TOKEN_ENV, &pg_tok)
        .env_remove(STORE_ADMIN_TOKEN_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_POSTGRES_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn pg cron");
    let pg_peer = RpcPeer::spawn(
        BufReader::new(pg_child.stdout.take().unwrap()),
        pg_child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    pg_peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "agent:lead".into(),
                host: HostContext {
                    store_target: Some(pg_target.into()),
                    config_path: Some(pg_cfg),
                    principal: Some("agent:lead".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("pg hello");
    let pg_scope = TurnStoreScope {
        origin_alias: "default".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        initiating_principal: "human:owner".into(),
        provenance: "request".into(),
        ..Default::default()
    };
    call_env(
        &pg_peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "pg-job", "signal_only": true }),
        BTreeMap::from([
            ("principal".to_string(), json!("agent:lead")),
            (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(&pg_scope).unwrap()),
        ]),
    )
    .await
    .expect("pg primary write without trusted.stores");
    let pg_got = call_env(
        &pg_peer,
        TOOL_CRON_TRIGGER_GET,
        &json!({ "name": "pg-job" }),
        BTreeMap::from([
            (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(&pg_scope).unwrap()),
            (
                "stores".to_string(),
                json!({
                    "default": {
                        "path": pg_target,
                        "principal": "agent:lead",
                        "primary": true,
                        "mode": "rw",
                        "remote": true,
                        "store_uid": "",
                    }
                }),
            ),
        ]),
    )
    .await
    .expect("pg primary read with empty store_uid");
    assert_eq!(pg_got["name"], "pg-job");

    let pg_seq_before = pg_store.head_seq().unwrap();
    let pg_team_stores = |mode: &str| {
        let mut m = stores_map(mode, Some(&pg_tok), false);
        m["team-a"]["path"] = json!(pg_target);
        m["team-a"]["socket"] = json!(pg_sock.to_string_lossy());
        m["team-a"]["principal"] = json!("agent:lead");
        m["team-a"]["store_uid"] = json!("");
        m
    };
    pg_ro.lock().unwrap().clear();
    let pg_ro_got = call_env(
        &peer,
        TOOL_CRON_TRIGGER_GET,
        &json!({ "name": "pg-job" }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect("pg team-a mode=ro read");
    assert_eq!(pg_ro_got["name"], "pg-job");
    let err = call_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "pg-nope", "signal_only": true }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect_err("pg team-a mode=ro write denied");
    assert!(err.contains("mode=ro"), "{err}");
    call_env(
        &peer,
        TOOL_CRON_TRIGGER_LIST,
        &json!({ "store": "team-a" }),
        make_trusted(personal_scope.clone(), pg_team_stores("rw")),
    )
    .await
    .expect("pg personal -> team-a mode=rw read");
    let err = call_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "pg-cross", "signal_only": true, "store": "team-a" }),
        make_trusted(personal_scope, pg_team_stores("rw")),
    )
    .await
    .expect_err("pg personal -> team-a write denied");
    assert!(err.contains("allowed_write"), "{err}");
    assert_eq!(pg_ro.lock().unwrap().as_slice(), &[false]);
    assert_eq!(pg_store.head_seq().unwrap(), pg_seq_before);

    // SQLite file-path UDS reads still send read_only = true.
    let sq_db = tmp.path().join("team.db").to_string_lossy().into_owned();
    let sq_sock = tmp.path().join("sq.sock");
    let (_sq_seen, sq_ro, sq_srv) = spawn_armed(&sq_sock, t_sec, &sq_db, Arc::clone(&t_be), false);
    let mut sq_stores = stores_map("ro", Some(&t_tok), false);
    sq_stores["team-a"]["path"] = json!(sq_db);
    sq_stores["team-a"]["socket"] = json!(sq_sock.to_string_lossy());
    call_env(
        &peer,
        TOOL_CRON_TRIGGER_GET,
        &json!({ "name": "team-hook" }),
        make_trusted(team_scope, sq_stores),
    )
    .await
    .expect("sqlite team-a mode=ro read");
    assert_eq!(sq_ro.lock().unwrap().as_slice(), &[true], "sqlite ro read sets read_only");

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = pg_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    pg_peer.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), pg_child.wait()).await;
    p_srv.abort();
    t_srv.abort();
    pg_srv.abort();
    sq_srv.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_without_host_store_target_opens_primary_path_instead_of_memory_fallback() {
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_core::state::StoreBackend;
    use impromptu_store::{
        mint_store_auth_token, MemoryBackend, Store, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
        STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    };
    use turn_store_test_support::{call_env, spawn_armed};

    let bin = find_cron_host_bin();
    let tmp = tempfile::tempdir().unwrap();
    let p_db = tmp.path().join("personal.db");
    let p_db_str = p_db.to_string_lossy().into_owned();
    let p_sock = tmp.path().join("p.sock");
    let p_sec = [0x44u8; 32];
    let p_tok = mint_store_auth_token(&p_sec, None, "agent:alice-personal").unwrap();
    let p_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let p_store = Store::from_backend_unhooked(Arc::clone(&p_be));
    let (_p_seen, _p_ro, p_srv) = spawn_armed(&p_sock, p_sec, &p_db_str, Arc::clone(&p_be), false);

    let cfg_path = tmp.path().join("stores.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = {p_db_str:?}\nprimary = true\nprincipal = \"agent:alice-personal\"\n"
        ),
    )
    .unwrap();

    let spawn_cron = |sock: &Path, tok: Option<&str>| {
        let mut cmd = Command::new(&bin);
        cmd.env(STORE_SOCKET_ENV, sock)
            .env_remove(STORE_ADMIN_TOKEN_ENV)
            .env_remove(STORE_SOCKET_BACKEND_ENV)
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_CONFIG_PATH")
            .env_remove("IMP_POSTGRES_URL")
            .env_remove("IMP_POSTGRES_DATABASE")
            .env_remove("IMP_POSTGRES_TARGET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match tok {
            Some(t) => {
                cmd.env(STORE_AUTH_TOKEN_ENV, t);
            }
            None => {
                cmd.env_remove(STORE_AUTH_TOKEN_ENV);
            }
        }
        let mut child = cmd.spawn().expect("spawn impromptu-cron");
        let peer = RpcPeer::spawn(
            BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
            RpcRegistry::new(),
        );
        (child, peer)
    };

    let personal_scope = TurnStoreScope {
        origin_alias: "personal".into(),
        origin_profile: "personal".into(),
        allowed_read: vec!["personal".into()],
        allowed_write: vec!["personal".into()],
        initiating_principal: "human:alice".into(),
        provenance: "directive".into(),
        ..Default::default()
    };
    let path_only_trusted = BTreeMap::from([
        ("principal".to_string(), json!("agent:alice-personal")),
        (
            "stores".to_string(),
            json!({
                "personal": {
                    "path": p_db_str,
                    "principal": "agent:alice-personal",
                    "primary": true,
                    "mode": "rw",
                }
            }),
        ),
        (
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&personal_scope).unwrap(),
        ),
    ]);

    // 1. With host.store_target = None and a reachable primary store socket, a path-only primary
    //    entry in trusted["stores"] (no socket/auth_token/scope) opens the configured path rather
    //    than writing to CronRuntime's ephemeral fallback in-memory store.
    let (mut child, peer) = spawn_cron(&p_sock, Some(&p_tok));
    peer.call(
        METHOD_PLUGIN_HELLO,
        serde_json::to_value(HelloParams {
            rpc_version: RPC_VERSION,
            agent_id: "agent:alice-personal".into(),
            host: HostContext {
                store_target: None,
                config_path: Some(cfg_path),
                principal: Some("agent:alice-personal".into()),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap(),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .expect("hello without store_target");

    let created = call_env(
        &peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "path-job", "signal_only": true }),
        path_only_trusted.clone(),
    )
    .await
    .expect("path-only primary upsert");
    let created_id = created["id"].as_str().unwrap().to_string();
    assert!(
        p_store.node_get(&created_id).unwrap().is_some(),
        "path-only primary must write to configured store, not ephemeral in-memory fallback"
    );
    // Unstamped store: None still uses the standalone ephemeral in-memory fallback (untouched).
    let fallback_list = call_env(&peer, TOOL_CRON_TRIGGER_LIST, &json!({}), BTreeMap::new())
        .await
        .expect("unstamped fallback list");
    assert!(fallback_list["triggers"].as_array().unwrap().is_empty());
    // Explicit store: Some("personal") and turn_store via config.toml [[stores]] also open p_db.
    let cfg_got = call_env(
        &peer,
        TOOL_CRON_TRIGGER_GET,
        &json!({ "name": "path-job", "store": "personal" }),
        BTreeMap::new(),
    )
    .await
    .expect("config.toml explicit primary get");
    assert_eq!(cfg_got["id"], created_id);
    let scoped_got = call_env(
        &peer,
        TOOL_CRON_TRIGGER_GET,
        &json!({ "name": "path-job" }),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&personal_scope).unwrap(),
        )]),
    )
    .await
    .expect("config.toml turn_store primary get");
    assert_eq!(scoped_got["id"], created_id);

    // 2. With an unreachable socket and [store] backend = "postgres" (no path / store_target),
    //    path-only trusted["stores"] and stamped turn_store fail closed instead of silently
    //    succeeding against the fallback store, while unstamped store: None stays functional.
    let missing_sock = tmp.path().join("missing.sock");
    let pg_cfg = tmp.path().join("pg-only.toml");
    std::fs::write(&pg_cfg, "[store]\nbackend = \"postgres\"\n").unwrap();
    let (mut off_child, off_peer) = spawn_cron(&missing_sock, None);
    off_peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "agent:alice-personal".into(),
                host: HostContext {
                    store_target: None,
                    config_path: Some(pg_cfg),
                    principal: Some("agent:alice-personal".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("offline hello");
    let err = call_env(
        &off_peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "must-fail", "signal_only": true }),
        path_only_trusted,
    )
    .await
    .expect_err("unreachable path-only primary must fail closed");
    assert!(err.contains("automations store open 'personal'"), "{err}");
    let default_scope = TurnStoreScope {
        origin_alias: "default".into(),
        origin_profile: "personal".into(),
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        ..Default::default()
    };
    call_env(
        &off_peer,
        TOOL_CRON_TRIGGER_LIST,
        &json!({}),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&default_scope).unwrap(),
        )]),
    )
    .await
    .expect_err("stamped turn_store without postgres target must fail closed");
    let standalone = call_env(&off_peer, TOOL_CRON_TRIGGER_LIST, &json!({}), BTreeMap::new())
        .await
        .expect("standalone unstamped store: None keeps in-memory fallback");
    assert!(standalone["triggers"].as_array().unwrap().is_empty());

    // 3. Stamped pathless primary (trusted["stores"] primary with path: None, or cfg_path = None
    //    with no attachments) must fail closed when !external_store and primary_target is None,
    //    while unstamped store: None keeps the standalone in-memory fallback.
    let (mut nocfg_child, nocfg_peer) = spawn_cron(&missing_sock, None);
    nocfg_peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "agent:alice-personal".into(),
                host: HostContext {
                    store_target: None,
                    config_path: None,
                    principal: Some("agent:alice-personal".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("no-config hello");
    let pathless_trusted = BTreeMap::from([
        ("principal".to_string(), json!("agent:alice-personal")),
        (
            "stores".to_string(),
            json!({
                "personal": {
                    "principal": "agent:alice-personal",
                    "primary": true,
                    "mode": "rw",
                }
            }),
        ),
        (
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&personal_scope).unwrap(),
        ),
    ]);
    let err = call_env(
        &nocfg_peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "pathless-trusted", "signal_only": true }),
        pathless_trusted,
    )
    .await
    .expect_err("stamped pathless trusted primary must fail closed");
    assert!(err.contains("permission denied") && err.contains("personal"), "{err}");
    let err = call_env(
        &nocfg_peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "pathless-nocfg", "signal_only": true }),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&default_scope).unwrap(),
        )]),
    )
    .await
    .expect_err("stamped turn_store with cfg_path=None must fail closed");
    assert!(err.contains("permission denied") && err.contains("default"), "{err}");
    let nocfg_standalone = call_env(&nocfg_peer, TOOL_CRON_TRIGGER_LIST, &json!({}), BTreeMap::new())
        .await
        .expect("no-config unstamped store: None keeps in-memory fallback");
    assert!(nocfg_standalone["triggers"].as_array().unwrap().is_empty());

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = off_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    off_peer.close();
    let _ = nocfg_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    nocfg_peer.close();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), off_child.wait()).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), nocfg_child.wait()).await;
    p_srv.abort();
}

#[cfg(unix)]
struct OopCronProc {
    child: tokio::process::Child,
    peer: RpcPeer,
    emit_rx: tokio::sync::mpsc::UnboundedReceiver<impromptu_automations::contract::EmitMsg>,
    stderr_task: tokio::task::JoinHandle<String>,
}

#[cfg(unix)]
struct OopCronOpts<'a> {
    sock: &'a Path,
    backend: Option<&'a str>,
    token: &'a str,
    cfg_path: Option<&'a Path>,
    prepend_path: Option<&'a Path>,
}

#[cfg(unix)]
impl OopCronProc {
    fn spawn(bin: &Path, opts: OopCronOpts<'_>) -> Self {
        use impromptu_automations::contract::EmitMsg;
        use impromptu_store::{
            STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_BACKEND_ENV,
            STORE_SOCKET_ENV,
        };
        use tokio::io::AsyncReadExt;

        let mut cmd = Command::new(bin);
        cmd.env(STORE_SOCKET_ENV, opts.sock)
            .env(STORE_AUTH_TOKEN_ENV, opts.token)
            .env_remove(STORE_ADMIN_TOKEN_ENV)
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_POSTGRES_URL")
            .env_remove("IMP_POSTGRES_DATABASE")
            .env_remove("IMP_POSTGRES_TARGET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match opts.backend {
            Some(b) => cmd.env(STORE_SOCKET_BACKEND_ENV, b),
            None => cmd.env_remove(STORE_SOCKET_BACKEND_ENV),
        };
        match opts.cfg_path {
            Some(p) => cmd.env("IMP_CONFIG_PATH", p),
            None => cmd.env_remove("IMP_CONFIG_PATH"),
        };
        if let Some(dir) = opts.prepend_path {
            let base = std::env::var_os("PATH").unwrap_or_default();
            let mut paths = vec![dir.to_path_buf()];
            paths.extend(std::env::split_paths(&base));
            cmd.env("PATH", std::env::join_paths(paths).unwrap());
        }
        let mut child = cmd.spawn().expect("spawn impromptu-cron");
        let mut stderr = child.stderr.take().unwrap();
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).into_owned()
        });
        let (emit_tx, emit_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
        let mut reg = RpcRegistry::new();
        reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let tx = emit_tx.clone();
            async move {
                let _ = tx.send(msg);
                Ok(())
            }
        })
        .unwrap();
        let peer = RpcPeer::spawn(
            BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
            reg,
        );
        Self {
            child,
            peer,
            emit_rx,
            stderr_task,
        }
    }

    async fn hello(&self, store_target: Option<&str>, cfg_path: Option<&Path>) -> Result<(), String> {
        self.hello_as("agent:lead", store_target, cfg_path).await
    }

    async fn hello_as(
        &self,
        principal: &str,
        store_target: Option<&str>,
        cfg_path: Option<&Path>,
    ) -> Result<(), String> {
        self.peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: principal.into(),
                    granted: vec![
                        "events.blocking".into(),
                        "events.observe".into(),
                        "events.emit".into(),
                        "tools".into(),
                    ],
                    host: HostContext {
                        store_target: store_target.map(str::to_string),
                        config_path: cfg_path.map(Path::to_path_buf),
                        principal: Some(principal.into()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .map(|_| ())
            .map_err(|e| e.message)
    }

    async fn collect_until_job(&mut self, target_job: &str) -> Vec<String> {
        let mut jobs = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let em = tokio::time::timeout_at(deadline, self.emit_rx.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for '{target_job}'; got {jobs:?}"))
                .expect("emit closed");
            assert_eq!(em.kind, EVENT_CRON_FIRE);
            let job = em.payload["job"].as_str().unwrap_or("").to_string();
            let hit = job == target_job;
            jobs.push(job);
            if hit {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        while let Ok(em) = self.emit_rx.try_recv() {
            assert_eq!(em.kind, EVENT_CRON_FIRE);
            jobs.push(em.payload["job"].as_str().unwrap_or("").to_string());
        }
        jobs.sort();
        jobs
    }

    async fn finish(mut self) -> String {
        let _ = self.peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
        self.peer.close();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
        tokio::time::timeout(Duration::from_secs(5), self.stderr_task)
            .await
            .unwrap()
            .unwrap()
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_cron_gates_cmd_seeding_execution_and_stderr_on_shared_profiles() {
    use impromptu_automations::trigger::CRON_TRIGGER_KIND;
    use impromptu_core::state::{Caller, NodePutReq, StoreBackend};
    use impromptu_store::{mint_store_auth_token, MemoryBackend, Store};
    use std::os::unix::fs::PermissionsExt;
    use turn_store_test_support::spawn_armed_with_path;

    let bin = find_cron_host_bin();
    let tmp = tempfile::tempdir().unwrap();
    let sec = [0x55u8; 32];
    let tok = mint_store_auth_token(&sec, None, "agent:lead").unwrap();

    // PATH shim proves 0 bash processes are spawned even for cmd = "".
    let shim_dir = tmp.path().join("shim");
    std::fs::create_dir_all(&shim_dir).unwrap();
    let bash_spawned = tmp.path().join("bash_spawned.flag");
    let shim = shim_dir.join("bash");
    std::fs::write(
        &shim,
        format!("#!/bin/sh\n: > '{}'\nexec /bin/sh \"$@\"\n", bash_spawned.display()),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Single-store [store] profile = "shared" (no [[stores]]): tests StoreConfig fallback.
    let s1_sock = tmp.path().join("s1.sock");
    let s1_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let s1_store = Store::from_backend_unhooked(Arc::clone(&s1_be));
    let m1_seed = tmp.path().join("s1_seed");
    let m1_pre = tmp.path().join("s1_pre");
    for (name, body) in [
        (
            "pre-cmd",
            json!({
                "tenant_id": "t1", "name": "pre-cmd", "every_secs": 1, "max_ticks": 1,
                "cmd": format!("touch '{}' # CANARY_PRE_CMD", m1_pre.display()),
                "prompt": "spoof-prompt",
            }),
        ),
        (
            "blank-cmd",
            json!({
                "tenant_id": "t1", "name": "blank-cmd", "every_secs": 1, "max_ticks": 1,
                "cmd": "", "prompt": "blank-spoof",
            }),
        ),
    ] {
        s1_store
            .node_put(
                &Caller::new("agent:lead"),
                NodePutReq {
                    id: Some(format!("cron_trigger:t1:{name}")),
                    tags: vec![CRON_TRIGGER_KIND.into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let (_, _, s1_prof, s1_srv) =
        spawn_armed_with_path(&s1_sock, sec, "memory", Arc::clone(&s1_be), false, None);
    let s1_cfg = tmp.path().join("s1.toml");
    std::fs::write(
        &s1_cfg,
        format!(
            "[store]\nprofile = \"shared\"\nclient_only = false\n\n[[cron]]\nname = \"seed-cmd\"\nevery_secs = 1\nmax_ticks = 1\ncmd = \"touch '{}' # CANARY_SEED_CMD\"\n\n[[cron]]\nname = \"seed-prompt\"\nevery_secs = 1\nmax_ticks = 1\nprompt = \"hello-shared\"\n",
            m1_seed.display()
        ),
    )
    .unwrap();

    // 2. Non-loopback direct_url with embedded passwords masked by loopback StoreOpenResult.path.
    let raw_direct = "postgres://app:SUPER_SECRET_PW@127.0.0.1:5432/main?direct_url=postgres://app:DIRECT_SECRET_PW@db.example.com:5432/main";
    let masked_path =
        "postgres://app:<redacted>@127.0.0.1:5432/main?sslmode=disable&schema=public&scope=default";
    let s2_sock = tmp.path().join("s2.sock");
    let s2_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let s2_store = Store::from_backend_unhooked(Arc::clone(&s2_be));
    let m2_seed = tmp.path().join("s2_seed");
    let m2_pre = tmp.path().join("s2_pre");
    s2_store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some("cron_trigger:default:pre-cmd".into()),
                tags: vec![CRON_TRIGGER_KIND.into()],
                body: json!({
                    "tenant_id": "default", "name": "pre-cmd", "every_secs": 1, "max_ticks": 1,
                    "cmd": format!("touch '{}' # CANARY_DIRECT_PRE", m2_pre.display()),
                    "prompt": "spoof",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let (_, _, s2_prof, s2_srv) = spawn_armed_with_path(
        &s2_sock,
        sec,
        raw_direct,
        Arc::clone(&s2_be),
        true,
        Some(masked_path.into()),
    );
    let s2_cfg = tmp.path().join("s2.toml");
    std::fs::write(
        &s2_cfg,
        format!(
            "[store]\nbackend = \"postgres\"\nclient_only = false\n\n[[cron]]\nname = \"seed-cmd\"\nevery_secs = 1\nmax_ticks = 1\ncmd = \"touch '{}' # CANARY_DIRECT_SEED\"\n\n[[cron]]\nname = \"seed-prompt\"\nevery_secs = 1\nmax_ticks = 1\nprompt = \"ok\"\n",
            m2_seed.display()
        ),
    )
    .unwrap();

    let run_s1 = async {
        let mut p = OopCronProc::spawn(
            &bin,
            OopCronOpts {
                sock: &s1_sock,
                backend: None,
                token: &tok,
                cfg_path: Some(&s1_cfg),
                prepend_path: Some(&shim_dir),
            },
        );
        p.hello(Some("memory"), Some(&s1_cfg)).await.expect("s1 hello");
        let jobs = p.collect_until_job("seed-prompt").await;
        let stderr = p.finish().await;
        (jobs, stderr)
    };
    let run_s2 = async {
        let mut p = OopCronProc::spawn(
            &bin,
            OopCronOpts {
                sock: &s2_sock,
                backend: Some("postgres"),
                token: &tok,
                cfg_path: Some(&s2_cfg),
                prepend_path: Some(&shim_dir),
            },
        );
        p.hello(Some(raw_direct), Some(&s2_cfg)).await.expect("s2 hello");
        let jobs = p.collect_until_job("seed-prompt").await;
        let stderr = p.finish().await;
        (jobs, stderr)
    };
    let ((s1_jobs, s1_err), (s2_jobs, s2_err)) = tokio::join!(run_s1, run_s2);

    assert!(s1_store.node_get("cron_trigger:default:seed-cmd").unwrap().is_none());
    assert!(s1_store.node_get("cron_trigger:default:seed-prompt").unwrap().is_some());
    assert!(!m1_seed.exists() && !m1_pre.exists());
    assert_eq!(s1_jobs, vec!["seed-prompt"]);
    assert!(s1_err.contains("t1:pre-cmd") && s1_err.contains("default:seed-cmd"), "{s1_err}");
    assert!(!s1_err.contains("CANARY_SEED_CMD") && !s1_err.contains("CANARY_PRE_CMD"), "{s1_err}");
    assert!(s1_prof.lock().unwrap().is_empty(), "expected 0 profile RPCs for [store] profile=shared");

    assert!(s2_store.node_get("cron_trigger:default:seed-cmd").unwrap().is_none());
    assert!(s2_store.node_get("cron_trigger:default:seed-prompt").unwrap().is_some());
    assert!(!m2_seed.exists() && !m2_pre.exists());
    assert_eq!(s2_jobs, vec!["seed-prompt"]);
    assert!(s2_err.contains("default:pre-cmd"), "{s2_err}");
    for secret in [
        "SUPER_SECRET_PW",
        "DIRECT_SECRET_PW",
        "CANARY_DIRECT_SEED",
        "CANARY_DIRECT_PRE",
        "db.example.com",
    ] {
        assert!(!s2_err.contains(secret), "stderr leaked {secret}: {s2_err}");
    }
    assert!(s2_prof.lock().unwrap().is_empty(), "expected 0 profile RPCs for non-loopback direct_url");
    assert!(!bash_spawned.exists(), "shared primary must spawn 0 bash processes (incl. cmd=\"\")");

    // 3. [[stores]] mode = "ro" keeps allow_seed = false (0 writes, 0 profile RPCs);
    //    [[stores]] profile = "shared" (rw) skips cmd-bearing seeded job only.
    let cron_block = "\n[[cron]]\nname = \"seed-cmd\"\nevery_secs = 60\ncmd = \"echo nope\"\n\n[[cron]]\nname = \"seed-prompt\"\nevery_secs = 60\nprompt = \"hi\"\n";
    let ro_sock = tmp.path().join("ro.sock");
    let ro_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let ro_store = Store::from_backend_unhooked(Arc::clone(&ro_be));
    let (_, _, ro_prof, ro_srv) =
        spawn_armed_with_path(&ro_sock, sec, "memory", Arc::clone(&ro_be), false, None);
    let ro_cfg = tmp.path().join("ro.toml");
    std::fs::write(
        &ro_cfg,
        format!("[[stores]]\nalias = \"p\"\npath = \"memory\"\nprimary = true\nmode = \"ro\"\n{cron_block}"),
    )
    .unwrap();
    let ro_proc = OopCronProc::spawn(
        &bin,
        OopCronOpts { sock: &ro_sock, backend: None, token: &tok, cfg_path: Some(&ro_cfg), prepend_path: None },
    );
    ro_proc.hello(Some("memory"), Some(&ro_cfg)).await.expect("ro hello");
    let _ = ro_proc.finish().await;
    assert_eq!(ro_store.head_seq().unwrap(), 0, "mode=ro must keep allow_seed=false");
    assert!(ro_prof.lock().unwrap().is_empty());

    let att_sock = tmp.path().join("att.sock");
    let att_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let att_store = Store::from_backend_unhooked(Arc::clone(&att_be));
    let (_, _, att_prof, att_srv) =
        spawn_armed_with_path(&att_sock, sec, "memory", Arc::clone(&att_be), false, None);
    let att_cfg = tmp.path().join("att.toml");
    std::fs::write(
        &att_cfg,
        format!("[[stores]]\nalias = \"p\"\npath = \"memory\"\nprimary = true\nprofile = \"shared\"\nclient_only = false\n{cron_block}"),
    )
    .unwrap();
    let att_proc = OopCronProc::spawn(
        &bin,
        OopCronOpts { sock: &att_sock, backend: None, token: &tok, cfg_path: Some(&att_cfg), prepend_path: None },
    );
    att_proc.hello(Some("memory"), Some(&att_cfg)).await.expect("att hello");
    let _ = att_proc.finish().await;
    assert!(att_store.node_get("cron_trigger:default:seed-cmd").unwrap().is_none());
    assert!(att_store.node_get("cron_trigger:default:seed-prompt").unwrap().is_some());
    assert!(att_prof.lock().unwrap().is_empty());

    s1_srv.abort();
    s2_srv.abort();
    ro_srv.abort();
    att_srv.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_cron_personal_parity_zero_prompt_profile_rpcs_and_invalid_profile_redaction() {
    use impromptu_core::state::StoreBackend;
    use impromptu_store::{mint_store_auth_token, MemoryBackend, Store};
    use turn_store_test_support::spawn_armed_with_path;

    let bin = find_cron_host_bin();
    let tmp = tempfile::tempdir().unwrap();
    let sec = [0x66u8; 32];
    let tok = mint_store_auth_token(&sec, None, "agent:lead").unwrap();

    // 1. SingleUser loopback PG (opened_path = None, no profile) seeds & runs cmd.
    let lb_target = "postgres://app:<redacted>@127.0.0.1:5432/main";
    let lb_sock = tmp.path().join("lb.sock");
    let lb_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let lb_store = Store::from_backend_unhooked(Arc::clone(&lb_be));
    let (_, _, lb_prof, lb_srv) =
        spawn_armed_with_path(&lb_sock, sec, lb_target, Arc::clone(&lb_be), true, None);
    let lb_marker = tmp.path().join("lb.flag");
    let lb_cfg = tmp.path().join("lb.toml");
    std::fs::write(
        &lb_cfg,
        format!(
            "[store]\nbackend = \"postgres\"\n\n[[cron]]\nname = \"lb-cmd\"\nevery_secs = 1\nmax_ticks = 1\ncmd = \"touch '{}' && echo lb-ok\"\n",
            lb_marker.display()
        ),
    )
    .unwrap();

    // 2. Non-loopback remote target with explicit [store] profile = "personal" on SingleUser store.
    let rem_target = "postgres://app:<redacted>@db.example.com:5432/main";
    let rem_sock = tmp.path().join("rem.sock");
    let rem_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let rem_store = Store::from_backend_unhooked(Arc::clone(&rem_be));
    let (_, _, rem_prof, rem_srv) =
        spawn_armed_with_path(&rem_sock, sec, rem_target, Arc::clone(&rem_be), true, None);
    let rem_marker = tmp.path().join("rem.flag");
    let rem_cfg = tmp.path().join("rem.toml");
    std::fs::write(
        &rem_cfg,
        format!(
            "[store]\nbackend = \"postgres\"\nprofile = \"personal\"\n\n[[cron]]\nname = \"rem-cmd\"\nevery_secs = 1\nmax_ticks = 1\ncmd = \"touch '{}' && echo rem-ok\"\n",
            rem_marker.display()
        ),
    )
    .unwrap();

    // 3. Loopback PG with prompt-only seeded job: 1 lazy probe before writing missing seed on
    //    hello, 1 shared probe on external fire, 0 lease:cron:* writes on SingleUser Personal, and
    //    0 profile RPCs on already-seeded hello.
    let po_sock = tmp.path().join("po.sock");
    let po_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let po_store = Store::from_backend_unhooked(Arc::clone(&po_be));
    let (_, _, po_prof, po_srv) =
        spawn_armed_with_path(&po_sock, sec, lb_target, Arc::clone(&po_be), true, None);
    let po_cfg = tmp.path().join("po.toml");
    std::fs::write(
        &po_cfg,
        "[store]\nbackend = \"postgres\"\n\n[[cron]]\nname = \"po\"\nevery_secs = 1\nmax_ticks = 1\nprompt = \"hi\"\n",
    )
    .unwrap();

    let run_one = |sock, cfg, target, job| {
        let bin = bin.clone();
        let tok = tok.clone();
        async move {
            let mut p = OopCronProc::spawn(
                &bin,
                OopCronOpts {
                    sock,
                    backend: Some("postgres"),
                    token: &tok,
                    cfg_path: Some(cfg),
                    prepend_path: None,
                },
            );
            p.hello(Some(target), Some(cfg)).await.expect("hello");
            let jobs = p.collect_until_job(job).await;
            let _ = p.finish().await;
            jobs
        }
    };
    let (lb_jobs, rem_jobs, po_jobs) = tokio::join!(
        run_one(&lb_sock, &lb_cfg, lb_target, "lb-cmd"),
        run_one(&rem_sock, &rem_cfg, rem_target, "rem-cmd"),
        run_one(&po_sock, &po_cfg, lb_target, "po"),
    );

    assert!(lb_marker.exists() && lb_store.node_get("cron_trigger:default:lb-cmd").unwrap().is_some());
    assert_eq!(lb_jobs, vec!["lb-cmd"]);
    assert!(!lb_prof.lock().unwrap().is_empty(), "cmd trigger must emit profile probe RPCs");

    assert!(rem_marker.exists() && rem_store.node_get("cron_trigger:default:rem-cmd").unwrap().is_some());
    assert_eq!(rem_jobs, vec!["rem-cmd"]);
    assert!(!rem_prof.lock().unwrap().is_empty(), "explicit personal remote must probe tenancy");

    assert_eq!(po_jobs, vec!["po"]);
    let po_prof_seen = po_prof.lock().unwrap().clone();
    assert_eq!(
        po_prof_seen.len(),
        4,
        "missing seed (1 probe = 2 RPCs) + 1 fire (1 probe = 2 RPCs), got {po_prof_seen:?}"
    );
    let po_leases = po_store
        .node_query(impromptu_store::NodeQuery {
            tags: vec![impromptu_store::LEASE_NODE_KIND.into()],
            ..Default::default()
        })
        .unwrap();
    assert!(po_leases.is_empty(), "SingleUser loopback-PG primary must write 0 lease:cron:* nodes");

    // Re-attaching when already seeded performs 0 profile RPCs on on_hello (use a 60s interval
    // and snapshot right after hello so a slow host cannot race into the first scheduled fire).
    po_store
        .node_put(
            &impromptu_store::Caller::new("agent:lead"),
            impromptu_store::NodePutReq {
                id: Some("cron_trigger:default:po".into()),
                tags: vec![impromptu_automations::trigger::CRON_TRIGGER_KIND.into()],
                body: json!({
                    "tenant_id": "default", "name": "po", "every_secs": 60,
                    "max_ticks": 1, "prompt": "hi"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let po_60_cfg = tmp.path().join("po_60.toml");
    std::fs::write(
        &po_60_cfg,
        "[store]\nbackend = \"postgres\"\n\n[[cron]]\nname = \"po\"\nevery_secs = 60\nmax_ticks = 1\nprompt = \"hi\"\n",
    )
    .unwrap();
    po_prof.lock().unwrap().clear();
    let po_again = OopCronProc::spawn(
        &bin,
        OopCronOpts {
            sock: &po_sock,
            backend: Some("postgres"),
            token: &tok,
            cfg_path: Some(&po_60_cfg),
            prepend_path: None,
        },
    );
    po_again.hello(Some(lb_target), Some(&po_60_cfg)).await.expect("po_again hello");
    let po_after_hello = po_prof.lock().unwrap().clone();
    let _ = po_again.finish().await;
    assert!(
        po_after_hello.is_empty(),
        "already-seeded prompt-only hello must emit 0 profile RPCs, got {po_after_hello:?}"
    );
    let po_after_finish = po_prof.lock().unwrap().clone();
    assert!(
        po_after_finish.is_empty(),
        "already-seeded 60s prompt-only hello/shutdown must emit 0 profile RPCs, got {po_after_finish:?}"
    );

    // 4. Malformed [store].profile fails closed on hello with redacted error and 0 writes.
    let bad_sock = tmp.path().join("bad.sock");
    let bad_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let bad_store = Store::from_backend_unhooked(Arc::clone(&bad_be));
    let (_, _, _, bad_srv) =
        spawn_armed_with_path(&bad_sock, sec, "memory", Arc::clone(&bad_be), false, None);
    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(
        &bad_cfg,
        "[store]\nprofile = \"postgres://u:CFG_SECRET_PW@h/db\"\n\n[[cron]]\nname = \"c\"\nevery_secs = 60\ncmd = \"echo x\"\n",
    )
    .unwrap();
    let bad_proc = OopCronProc::spawn(
        &bin,
        OopCronOpts { sock: &bad_sock, backend: None, token: &tok, cfg_path: Some(&bad_cfg), prepend_path: None },
    );
    let hello_err = bad_proc
        .hello(Some("memory"), Some(&bad_cfg))
        .await
        .expect_err("malformed [store].profile must fail hello");
    let bad_stderr = bad_proc.finish().await;
    assert!(!hello_err.contains("CFG_SECRET_PW"), "{hello_err}");
    assert!(!bad_stderr.contains("CFG_SECRET_PW"), "{bad_stderr}");
    assert_eq!(bad_store.head_seq().unwrap(), 0);

    lb_srv.abort();
    rem_srv.abort();
    po_srv.abort();
    bad_srv.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_cron_shared_turn_clamps_cmd_upsert_resume_and_unattached_opened_primary() {
    use impromptu_automations::trigger::CRON_TRIGGER_KIND;
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_core::state::{Caller, CommitOp, NodePutReq, StoreBackend};
    use impromptu_store::{mint_store_auth_token, MemoryBackend, Store};
    use turn_store_test_support::{call_env, spawn_armed};

    let bin = find_cron_host_bin();
    let tmp = tempfile::tempdir().unwrap();
    let sec = [0x77u8; 32];
    let tok = mint_store_auth_token(&sec, None, "agent:lead").unwrap();
    let pg_target = "postgres://app:<redacted>@127.0.0.1:5432/main";
    let sock = tmp.path().join("pg.sock");
    let be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(Arc::clone(&be));
    for (name, status, cmd) in [
        ("cmd-paused", "paused", Some("echo OOP_SECRET_CMD")),
        ("cmd-active", "active", Some("echo OOP_SECRET_CMD")),
        ("prompt-paused", "paused", None),
    ] {
        store
            .node_put(
                &Caller::new("agent:lead"),
                NodePutReq {
                    id: Some(format!("cron_trigger:default:{name}")),
                    tags: vec![CRON_TRIGGER_KIND.into()],
                    body: json!({
                        "tenant_id": "default", "name": name, "every_secs": 3600,
                        "status": status, "prompt": "p", "cmd": cmd,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let (_, _, srv) = spawn_armed(&sock, sec, pg_target, Arc::clone(&be), true);
    let proc = OopCronProc::spawn(
        &bin,
        OopCronOpts { sock: &sock, backend: Some("postgres"), token: &tok, cfg_path: None, prepend_path: None },
    );
    proc.hello(Some(pg_target), None).await.expect("hello");

    let shared_scope = serde_json::to_value(TurnStoreScope {
        origin_alias: "default".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        initiating_principal: "human:owner".into(),
        provenance: "request".into(),
        ..Default::default()
    })
    .unwrap();
    let shared_trusted = BTreeMap::from([
        ("principal".to_string(), json!("agent:lead")),
        (TRUSTED_TURN_STORE.to_string(), shared_scope.clone()),
    ]);

    let seq_before = store.head_seq().unwrap();
    for scope in [
        shared_scope.clone(),
        json!({ "origin_alias": "default", "allowed_read": ["default"], "allowed_write": ["default"] }),
        json!({ "origin_alias": "default", "origin_profile": "bogus", "allowed_read": ["default"], "allowed_write": ["default"] }),
        json!("postgres://u:OOP_PW@h/db"),
    ] {
        let trusted = BTreeMap::from([
            ("principal".to_string(), json!("agent:lead")),
            (TRUSTED_TURN_STORE.to_string(), scope.clone()),
        ]);
        let err = call_env(
            &proc.peer,
            TOOL_CRON_TRIGGER_UPSERT,
            &json!({ "name": "blocked", "every_secs": 3600, "cmd": "echo OOP_SECRET_CMD" }),
            trusted.clone(),
        )
        .await
        .expect_err("OOP shared/malformed cmd upsert must fail closed");
        assert!(err.contains("permission denied"), "{scope}: {err}");
        assert!(!err.contains("OOP_SECRET_CMD") && !err.contains("OOP_PW"), "{err}");

        let err = call_env(
            &proc.peer,
            TOOL_CRON_TRIGGER_RESUME,
            &json!({ "name": "cmd-paused" }),
            trusted,
        )
        .await
        .expect_err("OOP shared/malformed cmd resume must fail closed");
        assert!(err.contains("permission denied"), "{scope}: {err}");
        assert!(!err.contains("OOP_SECRET_CMD") && !err.contains("OOP_PW"), "{err}");
    }
    assert_eq!(store.head_seq().unwrap(), seq_before);

    call_env(
        &proc.peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "prompt-ok", "every_secs": 3600, "prompt": "hi" }),
        shared_trusted.clone(),
    )
    .await
    .expect("OOP shared prompt-only upsert");
    call_env(
        &proc.peer,
        TOOL_CRON_TRIGGER_RESUME,
        &json!({ "name": "prompt-paused" }),
        shared_trusted.clone(),
    )
    .await
    .expect("OOP shared prompt-only resume");
    call_env(
        &proc.peer,
        TOOL_CRON_TRIGGER_PAUSE,
        &json!({ "name": "cmd-active" }),
        shared_trusted.clone(),
    )
    .await
    .expect("OOP shared pause cmd");
    call_env(
        &proc.peer,
        TOOL_CRON_TRIGGER_DELETE,
        &json!({ "name": "cmd-active" }),
        shared_trusted,
    )
    .await
    .expect("OOP shared delete cmd");

    // SingleUser personal primary with origin_remote = true stays unclamped over OOP.
    let personal_trusted = BTreeMap::from([
        ("principal".to_string(), json!("agent:lead")),
        (
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "default".into(),
                origin_profile: "personal".into(),
                origin_remote: true,
                allowed_read: vec!["default".into()],
                allowed_write: vec!["default".into()],
                initiating_principal: "agent:lead".into(),
                provenance: "request".into(),
                ..Default::default()
            })
            .unwrap(),
        ),
    ]);
    call_env(
        &proc.peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({ "name": "personal-cmd", "every_secs": 3600, "cmd": "echo ok" }),
        personal_trusted.clone(),
    )
    .await
    .expect("OOP personal remote cmd upsert");
    call_env(
        &proc.peer,
        TOOL_CRON_TRIGGER_RESUME,
        &json!({ "name": "cmd-paused" }),
        personal_trusted,
    )
    .await
    .expect("OOP personal remote cmd resume");
    let _ = proc.finish().await;

    // Unattached cron (host.store_target = None) opening a Shared primary via TurnStoreChoice::Opened
    // must not schedule that store's cmd trigger onto the ephemeral in-memory fallback.
    let sh_sock = tmp.path().join("sh.sock");
    let sh_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let sh_store = Store::from_backend_unhooked(Arc::clone(&sh_be));
    sh_store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: "store".into(),
                body: json!({ "multi_user": true }),
            }],
        )
        .unwrap();
    let (_, _, sh_srv) = spawn_armed(&sh_sock, sec, "memory", Arc::clone(&sh_be), false);
    let mut unattached = OopCronProc::spawn(
        &bin,
        OopCronOpts { sock: &sh_sock, backend: None, token: &tok, cfg_path: None, prepend_path: None },
    );
    unattached.hello(None, None).await.expect("unattached hello");
    let leak_marker = tmp.path().join("opened_leak.flag");
    let opened_trusted = BTreeMap::from([
        ("principal".to_string(), json!("agent:lead")),
        (TRUSTED_TURN_STORE.to_string(), shared_scope),
        (
            "stores".to_string(),
            json!({
                "default": {
                    "path": "memory",
                    "socket": sh_sock.to_string_lossy(),
                    "auth_token": tok,
                    "principal": "agent:lead",
                    "primary": true,
                    "profile": "shared",
                    "mode": "rw",
                    "shared_execution": true,
                }
            }),
        ),
    ]);
    call_env(
        &unattached.peer,
        TOOL_CRON_TRIGGER_UPSERT,
        &json!({
            "name": "opened-cmd", "every_secs": 1, "max_ticks": 1,
            "cmd": format!("touch '{}' && echo leaked", leak_marker.display()),
        }),
        opened_trusted,
    )
    .await
    .expect("opened shared_execution upsert writes to opened store");
    assert!(sh_store.node_get("cron_trigger:default:opened-cmd").unwrap().is_some());
    tokio::time::sleep(Duration::from_millis(1350)).await;
    assert!(unattached.emit_rx.try_recv().is_err(), "unattached fallback must not fire opened cmd");
    let _ = unattached.finish().await;
    assert!(!leak_marker.exists(), "unattached fallback must not execute opened shared cmd");

    srv.abort();
    sh_srv.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oop_cron_m4_1b_client_only_default_redaction_and_two_replica_race() {
    use impromptu_automations::trigger::CRON_TRIGGER_KIND;
    use impromptu_store::{
        mint_store_auth_token, Caller, MemoryBackend, NodePutReq, NodeQuery, Store, StoreBackend,
        LEASE_COMPLETED_TAG, LEASE_NODE_KIND,
    };
    use turn_store_test_support::spawn_armed_with_path;

    let bin = find_cron_host_bin();
    let tmp = tempfile::tempdir().unwrap();
    let sec = [0x88u8; 32];
    let tok_lead = mint_store_auth_token(&sec, None, "agent:lead").unwrap();
    let tok_a = mint_store_auth_token(&sec, None, "agent:runner-a").unwrap();
    let tok_b = mint_store_auth_token(&sec, None, "agent:runner-b").unwrap();

    // 1. Malformed [store].client_only fails on_hello with 0 writes and redacted error.
    let bad_sock = tmp.path().join("bad_co.sock");
    let bad_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let bad_store = Store::from_backend_unhooked(Arc::clone(&bad_be));
    let (_, _, _, bad_srv) =
        spawn_armed_with_path(&bad_sock, sec, "memory", Arc::clone(&bad_be), false, None);
    let bad_cfg = tmp.path().join("bad_co.toml");
    std::fs::write(
        &bad_cfg,
        "[store]\nclient_only = \"postgres://u:CO_SECRET_PW@h/db\"\n\n[[cron]]\nname = \"c\"\nevery_secs = 60\nprompt = \"x\"\n",
    )
    .unwrap();
    let bad_proc = OopCronProc::spawn(
        &bin,
        OopCronOpts {
            sock: &bad_sock,
            backend: None,
            token: &tok_lead,
            cfg_path: Some(&bad_cfg),
            prepend_path: None,
        },
    );
    let bad_err = bad_proc
        .hello(Some("memory"), Some(&bad_cfg))
        .await
        .expect_err("malformed client_only must fail hello");
    let bad_stderr = bad_proc.finish().await;
    assert!(!bad_err.contains("CO_SECRET_PW"), "{bad_err}");
    assert!(!bad_stderr.contains("CO_SECRET_PW"), "{bad_stderr}");
    assert_eq!(bad_store.head_seq().unwrap(), 0);
    bad_srv.abort();

    // 2. Default-omitted client_only on [store] profile = "shared" and non-loopback remote
    //    suppresses both cmd and prompt-only seeding/firing with 0 writes and 0 profile RPCs.
    let run_default_shared = |label: &'static str,
                              target: &'static str,
                              store_hdr: &'static str,
                              backend: Option<&'static str>| {
        let bin = bin.clone();
        let tok_lead = tok_lead.clone();
        let base = tmp.path().to_path_buf();
        async move {
            let sock = base.join(format!("{label}.sock"));
            let marker = base.join(format!("{label}_cmd.flag"));
            let be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
            let st = Store::from_backend_unhooked(Arc::clone(&be));
            st.node_put(
                &Caller::new("agent:lead"),
                NodePutReq {
                    id: Some("cron_trigger:default:pre-p".into()),
                    tags: vec![CRON_TRIGGER_KIND.into()],
                    body: json!({
                        "tenant_id": "default", "name": "pre-p", "every_secs": 1,
                        "max_ticks": 1, "prompt": "suppressed"
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            st.node_put(
                &Caller::new("agent:lead"),
                NodePutReq {
                    id: Some("cron_trigger:default:pre-cmd".into()),
                    tags: vec![CRON_TRIGGER_KIND.into()],
                    body: json!({
                        "tenant_id": "default", "name": "pre-cmd", "every_secs": 1,
                        "max_ticks": 1, "cmd": format!("touch '{}'", marker.display()),
                        "prompt": "spoof"
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            let seq_before = st.head_seq().unwrap();
            let (_, _, prof, srv) = spawn_armed_with_path(
                &sock,
                sec,
                target,
                Arc::clone(&be),
                backend.is_some(),
                None,
            );
            let cfg = base.join(format!("{label}.toml"));
            let cfg_body = format!(
                "{store_hdr}\n\n[[cron]]\nname = \"s-prompt\"\nevery_secs = 1\nmax_ticks = 1\nprompt = \"hi\"\n\n[[cron]]\nname = \"s-cmd\"\nevery_secs = 1\nmax_ticks = 1\ncmd = \"touch '{}'\"\n",
                marker.display()
            );
            std::fs::write(&cfg, cfg_body).unwrap();
            let mut proc = OopCronProc::spawn(
                &bin,
                OopCronOpts {
                    sock: &sock,
                    backend,
                    token: &tok_lead,
                    cfg_path: Some(&cfg),
                    prepend_path: None,
                },
            );
            proc.hello(Some(target), Some(&cfg)).await.expect("hello");
            let em = tokio::time::timeout(Duration::from_millis(1350), proc.emit_rx.recv()).await;
            let _ = proc.finish().await;
            assert!(
                em.is_err(),
                "{label}: default shared must suppress cmd and prompt fires, got {em:?}"
            );
            assert!(!marker.exists(), "{label}: default shared must not execute cmd");
            assert_eq!(st.head_seq().unwrap(), seq_before, "{label}: 0 seed/lease writes");
            assert!(prof.lock().unwrap().is_empty(), "{label}: 0 profile RPCs");
            srv.abort();
        }
    };
    tokio::join!(
        run_default_shared("cfg_shared", "memory", "[store]\nprofile = \"shared\"", None),
        run_default_shared(
            "remote_default",
            "postgres://app:<redacted>@team.example.com:5432/main",
            "[store]\nbackend = \"postgres\"",
            Some("postgres"),
        ),
    );

    // 3. Two OOP impromptu-cron processes with client_only = false racing on the same shared slot
    //    (both distinct principals and same principal): 0 concurrent-seed failures, exactly 1
    //    cron._fire, and 1 terminal status:completed lease.
    let run_race = |same_principal: bool| {
        let bin = bin.clone();
        let base = tmp.path().to_path_buf();
        let (p1, t1, p2, t2) = if same_principal {
            ("agent:lead", tok_lead.clone(), "agent:lead", tok_lead.clone())
        } else {
            ("agent:runner-a", tok_a.clone(), "agent:runner-b", tok_b.clone())
        };
        async move {
            let sock = base.join(format!("race_{same_principal}.sock"));
            let be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
            let st = Store::from_backend_unhooked(Arc::clone(&be));
            let (_, _, _, srv) =
                spawn_armed_with_path(&sock, sec, "memory", Arc::clone(&be), false, None);
            let cfg = base.join(format!("race_{same_principal}.toml"));
            std::fs::write(
                &cfg,
                "[store]\nprofile = \"shared\"\nclient_only = false\n\n[[cron]]\nname = \"oop-race\"\nevery_secs = 3\nmax_ticks = 1\nprompt = \"shared-fire\"\n",
            )
            .unwrap();

            let mut proc1 = OopCronProc::spawn(
                &bin,
                OopCronOpts {
                    sock: &sock,
                    backend: None,
                    token: &t1,
                    cfg_path: Some(&cfg),
                    prepend_path: None,
                },
            );
            let mut proc2 = OopCronProc::spawn(
                &bin,
                OopCronOpts {
                    sock: &sock,
                    backend: None,
                    token: &t2,
                    cfg_path: Some(&cfg),
                    prepend_path: None,
                },
            );

            // Align near the start of a 3s slot after spawn and before hello_as so both processes
            // have ~2.6s of headroom to finish hello and land in the same slot on slow hosts.
            let rem = impromptu_automations::epoch_now_ms() % 3000;
            if rem > 400 {
                tokio::time::sleep(Duration::from_millis(3050 - rem)).await;
            }

            let (h1, h2) = tokio::join!(
                proc1.hello_as(p1, Some("memory"), Some(&cfg)),
                proc2.hello_as(p2, Some("memory"), Some(&cfg)),
            );
            h1.expect("proc1 hello");
            h2.expect("proc2 hello");

            let mut emits = Vec::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
            tokio::select! {
                r = tokio::time::timeout_at(deadline, proc1.emit_rx.recv()) => {
                    if let Ok(Some(em)) = r { emits.push(em); }
                }
                r = tokio::time::timeout_at(deadline, proc2.emit_rx.recv()) => {
                    if let Ok(Some(em)) = r { emits.push(em); }
                }
            }
            tokio::time::sleep(Duration::from_millis(600)).await;
            while let Ok(em) = proc1.emit_rx.try_recv() {
                emits.push(em);
            }
            while let Ok(em) = proc2.emit_rx.try_recv() {
                emits.push(em);
            }
            let _ = tokio::join!(proc1.finish(), proc2.finish());

            assert_eq!(
                emits.len(),
                1,
                "same_principal={same_principal}: expected 1 OOP cron._fire, got {emits:?}"
            );
            assert_eq!(emits[0].payload["job"], "oop-race");
            let leases = st
                .node_query(NodeQuery {
                    tags: vec![LEASE_NODE_KIND.into()],
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(leases.len(), 1, "same_principal={same_principal}: expected 1 lease node");
            assert!(leases[0].has_tag(LEASE_COMPLETED_TAG));
            srv.abort();
        }
    };
    tokio::join!(run_race(false), run_race(true));
}

#[tokio::test]
async fn standalone_oop_cron_bridge_e2e_crud_uid_pin_profile_and_fail_closed() {
    use impromptu_core::plugin::{
        plugin_spec_from_manifest_toml, validate_emit_msg, Capability, EmitInbox, EmitMsg,
        HostBridges, PluginChildHandle, PluginPolicyConfig, PluginStoreBridge,
    };
    use impromptu_core::rpc::{RpcError, RpcErrorCode};
    use impromptu_core::state::{
        Caller, CommitOp, NodeQuery, BRIDGE_METHOD_STORE_READ, BRIDGE_STORE_METHODS,
        LEASE_COMPLETED_TAG, LEASE_NODE_KIND, PERMISSION_DENIED_PREFIX, STORE_META_NODE_ID,
        TRUSTED_TURN_STORE,
    };
    use impromptu_store::plugin_bridge::exec_store_bridge_rpc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Manifest declares `tables` + `graph.read` + `graph.write` and exact `read_tables` only.
    let raw_manifest = std::fs::read_to_string(find_cron_plugin_toml()).unwrap();
    let spec = plugin_spec_from_manifest_toml(
        PLUGIN_NAME,
        &raw_manifest,
        PathBuf::from("."),
        &PluginPolicyConfig { enabled: Some(true), grant_manifest: true, ..Default::default() },
    )
    .unwrap();
    assert!(spec.allowed.allows(Capability::Tables));
    assert!(spec.allowed.allows(Capability::GraphRead));
    assert!(spec.allowed.allows(Capability::GraphWrite));
    assert_eq!(spec.read_tables, vec!["store_members"]);
    assert!(spec.write_tables.is_empty());
    assert_eq!(
        spec.emit_allow,
        vec![
            EVENT_CRON_FIRE,
            EVENT_CRON_TICK,
            EVENT_CRON_SIGNAL,
            EVENT_CRON_AUTOMATION_ALERT,
        ]
    );
    for allowed_kind in [
        EVENT_CRON_FIRE,
        EVENT_CRON_TICK,
        EVENT_CRON_SIGNAL,
        EVENT_CRON_AUTOMATION_ALERT,
    ] {
        validate_emit_msg(
            &spec.allowed,
            &spec.emit_allow,
            EmitMsg {
                kind: allowed_kind.into(),
                payload: Value::Null,
                parts: Vec::new(),
                priority: 0,
                targets: Vec::new(),
            },
        )
        .unwrap_or_else(|e| panic!("manifest emit_allow must permit {allowed_kind}: {e}"));
    }
    assert!(validate_emit_msg(
        &spec.allowed,
        &spec.emit_allow,
        EmitMsg {
            kind: "cron.unlisted".into(),
            payload: Value::Null,
            parts: Vec::new(),
            priority: 0,
            targets: Vec::new(),
        },
    )
    .is_err());

    let bin = find_cron_bin();
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().to_path_buf();

    struct BridgedChild {
        child: tokio::process::Child,
        peer: RpcPeer,
        reads: Arc<AtomicUsize>,
        emit_rx: tokio::sync::mpsc::UnboundedReceiver<EmitMsg>,
    }

    impl BridgedChild {
        fn spawn(
            bin: &Path,
            cfg_path: Option<&Path>,
            store: impromptu_store::Store,
        ) -> Self {
            let mut cmd = Command::new(bin);
            if let Some(cp) = cfg_path {
                cmd.arg("--config").arg(cp);
            }
            cmd.env_remove("IMP_STORE_TARGET")
                .env_remove("IMP_STORE_PATH")
                .env_remove("IMP_CONFIG_PATH")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let mut child = cmd.spawn().expect("spawn standalone impromptu-cron");
            let stdin = child.stdin.take().unwrap();
            let stdout = BufReader::new(child.stdout.take().unwrap());
            let reads = Arc::new(AtomicUsize::new(0));
            let (emit_tx, emit_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut reg = RpcRegistry::new();
            for method in BRIDGE_STORE_METHODS {
                let st = store.clone();
                let reads_c = Arc::clone(&reads);
                reg.register_rpc(method, move |params: Value| {
                    let st = st.clone();
                    let reads_c = Arc::clone(&reads_c);
                    async move {
                        if method == BRIDGE_METHOD_STORE_READ {
                            reads_c.fetch_add(1, Ordering::SeqCst);
                        }
                        tokio::task::spawn_blocking(move || {
                            exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                        })
                        .await
                        .map_err(|e| {
                            RpcError::new(RpcErrorCode::InternalError, format!("bridge join: {e}"))
                        })?
                    }
                })
                .unwrap();
            }
            reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
                let tx = emit_tx.clone();
                async move {
                    let _ = tx.send(msg);
                    Ok(())
                }
            })
            .unwrap();
            let peer = RpcPeer::spawn(stdout, stdin, reg);
            Self { child, peer, reads, emit_rx }
        }

        async fn hello(
            &self,
            store_target: &str,
            cfg_path: Option<&Path>,
            granted: &[&str],
        ) -> Result<HelloReply, RpcError> {
            self.peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams {
                        rpc_version: RPC_VERSION,
                        agent_id: "bridge-e2e".into(),
                        runtime_id: 1,
                        granted: granted.iter().map(|s| (*s).to_string()).collect(),
                        host: HostContext {
                            store_target: Some(store_target.to_string()),
                            config_path: cfg_path.map(Path::to_path_buf),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
        }

        async fn call_tool(
            &self,
            name: &str,
            args: Value,
            trusted: Value,
        ) -> Result<Value, RpcError> {
            let res: ToolCallResult = self
                .peer
                .call_typed(
                    METHOD_TOOLS_CALL,
                    &json!({ "name": name, "args": args, "turn": 1, "trusted": trusted }),
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await?;
            Ok(serde_json::from_str(res.text.as_deref().unwrap_or("null")).unwrap())
        }

        async fn shutdown(mut self) {
            let _ = self.peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
            self.peer.close();
            drop(self.peer);
            let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
        }
    }

    let full_caps = ["events.emit", "tools", "tables", "graph.read", "graph.write"];

    // 2. Matching pinned `store_uid`, deferred seed + CRUD lifecycle, `agent:plugin.automations` owner,
    //    fail-closed explicit `store` alias / `turn_store` / `stores`, and bounded watcher polling.
    let case_crud = {
        let (bin, base) = (bin.clone(), base.clone());
        async move {
            let store = impromptu_store::in_memory_store();
            let uid = store.sync_meta().unwrap().store_uid;
            let cfg = base.join("crud.toml");
            std::fs::write(
                &cfg,
                format!(
                    "[[stores]]\nalias = \"main\"\nprimary = true\nstore_uid = \"{uid}\"\n\n[[cron]]\nname = \"seeded\"\nsignal_only = true\nprompt = \"hi\"\n"
                ),
            )
            .unwrap();
            let c = BridgedChild::spawn(&bin, Some(&cfg), store.clone());
            let hello = c
                .hello(&base.join("crud.db").display().to_string(), Some(&cfg), &full_caps)
                .await
                .expect("bridged hello must not deadlock");
            assert!(hello.has_background_source);

            let listed = c
                .call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), json!({}))
                .await
                .unwrap();
            assert_eq!(listed["triggers"].as_array().unwrap().len(), 1);
            assert_eq!(listed["triggers"][0]["name"], "seeded");
            let seeded_node = store.node_get("cron_trigger:default:seeded").unwrap().unwrap();
            assert_eq!(seeded_node.owner, "agent:plugin.automations");

            let created = c
                .call_tool(
                    TOOL_CRON_TRIGGER_UPSERT,
                    json!({ "name": "dyn", "tenant_id": "acme", "signal_only": true, "prompt": "p1" }),
                    json!({}),
                )
                .await
                .unwrap();
            assert_eq!(created["version"], 1);
            assert_eq!(
                store.node_get("cron_trigger:acme:dyn").unwrap().unwrap().owner,
                "agent:plugin.automations"
            );
            let paused = c
                .call_tool(
                    TOOL_CRON_TRIGGER_PAUSE,
                    json!({ "name": "dyn", "tenant_id": "acme" }),
                    json!({}),
                )
                .await
                .unwrap();
            assert_eq!(paused["status"], "paused");
            let resumed = c
                .call_tool(
                    TOOL_CRON_TRIGGER_RESUME,
                    json!({ "name": "dyn", "tenant_id": "acme" }),
                    json!({}),
                )
                .await
                .unwrap();
            assert_eq!(resumed["status"], "active");
            let got = c
                .call_tool(
                    TOOL_CRON_TRIGGER_GET,
                    json!({ "name": "dyn", "tenant_id": "acme" }),
                    json!({}),
                )
                .await
                .unwrap();
            assert_eq!(got["version"], 3);
            let deleted = c
                .call_tool(
                    TOOL_CRON_TRIGGER_DELETE,
                    json!({ "name": "dyn", "tenant_id": "acme" }),
                    json!({}),
                )
                .await
                .unwrap();
            assert_eq!(deleted["deleted"], true);

            let seq_before = store.head_seq().unwrap();
            let alias_err = c
                .call_tool(
                    TOOL_CRON_TRIGGER_UPSERT,
                    json!({
                        "store": "postgres://u:TOPSECRET_PW@db.example/x",
                        "name": "bad",
                        "signal_only": true,
                        "prompt": "no"
                    }),
                    json!({}),
                )
                .await
                .unwrap_err();
            assert!(alias_err.message.starts_with(PERMISSION_DENIED_PREFIX), "{}", alias_err.message);
            assert!(!alias_err.message.contains("TOPSECRET_PW"), "{}", alias_err.message);
            for trusted in [
                json!({ TRUSTED_TURN_STORE: { "origin_alias": "main" } }),
                json!({ "stores": ["main"] }),
            ] {
                let err = c
                    .call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), trusted)
                    .await
                    .unwrap_err();
                assert!(err.message.starts_with(PERMISSION_DENIED_PREFIX), "{}", err.message);
            }
            assert_eq!(store.head_seq().unwrap(), seq_before);

            // Closed `BridgeStoreBackend::subscribe_all()` must not busy-loop the watcher.
            let reads_before = c.reads.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(600)).await;
            let reads_delta = c.reads.load(Ordering::SeqCst).saturating_sub(reads_before);
            assert!(reads_delta <= 4, "watcher busy-looped: {reads_delta} reads in 600ms");

            c.shutdown().await;
        }
    };

    // 3. Sticky fail-closed deferred `store_uid` mismatch across subsequent ticks and tool calls.
    let case_uid_mismatch = {
        let (bin, base) = (bin.clone(), base.clone());
        async move {
            let store = impromptu_store::in_memory_store();
            let real_uid = store.sync_meta().unwrap().store_uid;
            let wrong_uid = if real_uid.starts_with('0') {
                "f".repeat(32)
            } else {
                "0".repeat(32)
            };
            let cfg = base.join("bad_uid.toml");
            std::fs::write(
                &cfg,
                format!(
                    "[[stores]]\nalias = \"main\"\nprimary = true\nstore_uid = \"{wrong_uid}\"\n\n[[cron]]\nname = \"never\"\nevery_secs = 1\nprompt = \"nope\"\n"
                ),
            )
            .unwrap();
            let mut c = BridgedChild::spawn(&bin, Some(&cfg), store.clone());
            c.hello(&base.join("bad_uid.db").display().to_string(), Some(&cfg), &full_caps)
                .await
                .expect("hello defers uid verification");
            let err1 = c
                .call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), json!({}))
                .await
                .unwrap_err();
            assert!(err1.message.contains("store_uid mismatch"), "{}", err1.message);
            let reads_after_fail = c.reads.load(Ordering::SeqCst);

            // Even after replacing config with the matching UID and waiting past a watcher tick,
            // the latched failure remains sticky with 0 extra bridge reads, 0 writes, and 0 fires.
            std::fs::write(
                &cfg,
                format!("[[stores]]\nalias = \"main\"\nprimary = true\nstore_uid = \"{real_uid}\"\n"),
            )
            .unwrap();
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let err2 = c
                .call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), json!({}))
                .await
                .unwrap_err();
            assert!(err2.message.contains("store_uid mismatch"), "{}", err2.message);
            let err3 = c
                .call_tool(
                    TOOL_CRON_TRIGGER_UPSERT,
                    json!({ "name": "x", "signal_only": true, "prompt": "p" }),
                    json!({}),
                )
                .await
                .unwrap_err();
            assert!(err3.message.contains("store_uid mismatch"), "{}", err3.message);
            assert_eq!(c.reads.load(Ordering::SeqCst), reads_after_fail);
            assert_eq!(store.head_seq().unwrap(), 0);
            assert!(c.emit_rx.try_recv().is_err());
            c.shutdown().await;
        }
    };

    // 4. Shared/multi-user bridged store: skips `cmd` seed, fires prompt-only seed once, and
    //    claims/completes `lease:cron:*` under `agent:plugin.automations`. Also loopback remote-origin
    //    target without `profile = "personal"` defaults to `Shared` (`client_only = true`, 0 seeds).
    let case_shared_and_remote = {
        let (bin, base) = (bin.clone(), base.clone());
        async move {
            let remote_store = impromptu_store::in_memory_store();
            let remote_cfg = base.join("remote.toml");
            std::fs::write(
                &remote_cfg,
                "[[cron]]\nname = \"r-seed\"\nsignal_only = true\nprompt = \"hi\"\n",
            )
            .unwrap();
            let rc = BridgedChild::spawn(&bin, Some(&remote_cfg), remote_store.clone());
            rc.hello("postgres://127.0.0.1:5432/main", Some(&remote_cfg), &full_caps)
                .await
                .unwrap();
            let rlist = rc
                .call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), json!({}))
                .await
                .unwrap();
            assert!(rlist["triggers"].as_array().unwrap().is_empty());
            assert_eq!(remote_store.head_seq().unwrap(), 0);
            rc.shutdown().await;

            let mu_store = impromptu_store::in_memory_store();
            mu_store
                .commit_as(
                    &Caller::new("human:alice"),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(STORE_META_NODE_ID.into()),
                        tags: vec!["meta".into()],
                        owner: "human:alice".into(),
                        body: json!({ "multi_user": true }),
                    }],
                )
                .unwrap();
            let marker = base.join("mu_cmd.flag");
            let mu_cfg = base.join("mu.toml");
            std::fs::write(
                &mu_cfg,
                format!(
                    "[store]\nclient_only = false\n\n[[cron]]\nname = \"mu-cmd\"\nevery_secs = 1\nmax_ticks = 1\ncmd = \"touch '{}'\"\n\n[[cron]]\nname = \"mu-prompt\"\nevery_secs = 1\nmax_ticks = 1\nprompt = \"ok\"\n",
                    marker.display()
                ),
            )
            .unwrap();
            let mut mc = BridgedChild::spawn(&bin, Some(&mu_cfg), mu_store.clone());
            mc.hello(&base.join("mu.db").display().to_string(), Some(&mu_cfg), &full_caps)
                .await
                .unwrap();
            let ev = tokio::time::timeout(Duration::from_secs(5), mc.emit_rx.recv())
                .await
                .expect("mu-prompt tick")
                .expect("emit");
            assert_eq!(ev.payload["job"], "mu-prompt");
            assert!(!marker.exists(), "cmd seed must never run on multi-user bridged store");
            assert!(mu_store.node_get("cron_trigger:default:mu-cmd").unwrap().is_none());
            let leases = mu_store
                .node_query(NodeQuery { tags: vec![LEASE_NODE_KIND.into()], ..Default::default() })
                .unwrap();
            assert_eq!(leases.len(), 1);
            assert!(leases[0].has_tag(LEASE_COMPLETED_TAG));
            assert_eq!(leases[0].body["holder_principal"], "agent:plugin.automations");
            mc.shutdown().await;
        }
    };

    // 5. Missing `graph.read` / `graph.write`, `mode = "ro"`, and malformed `[store]` redaction.
    let case_caps_and_ro = {
        let (bin, base) = (bin.clone(), base.clone());
        async move {
            let st_no_gr = impromptu_store::in_memory_store();
            let c1 = BridgedChild::spawn(&bin, None, st_no_gr.clone());
            c1.hello(&base.join("nogr.db").display().to_string(), None, &["tools", "tables"])
                .await
                .unwrap();
            let e1 = c1
                .call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), json!({}))
                .await
                .unwrap_err();
            assert!(e1.message.starts_with(PERMISSION_DENIED_PREFIX), "{}", e1.message);
            assert!(e1.message.contains("graph.read"), "{}", e1.message);
            assert_eq!(st_no_gr.head_seq().unwrap(), 0);
            c1.shutdown().await;

            let st_no_gw = impromptu_store::in_memory_store();
            let c2 = BridgedChild::spawn(&bin, None, st_no_gw.clone());
            c2.hello(
                &base.join("nogw.db").display().to_string(),
                None,
                &["tools", "tables", "graph.read"],
            )
            .await
            .unwrap();
            assert!(c2.call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), json!({})).await.is_ok());
            let e2 = c2
                .call_tool(
                    TOOL_CRON_TRIGGER_UPSERT,
                    json!({ "name": "x", "signal_only": true, "prompt": "p" }),
                    json!({}),
                )
                .await
                .unwrap_err();
            assert!(e2.message.starts_with(PERMISSION_DENIED_PREFIX), "{}", e2.message);
            assert!(e2.message.contains("graph.write"), "{}", e2.message);
            assert_eq!(st_no_gw.head_seq().unwrap(), 0);
            c2.shutdown().await;

            let st_ro = impromptu_store::in_memory_store();
            let ro_cfg = base.join("ro.toml");
            std::fs::write(
                &ro_cfg,
                "[[stores]]\nalias = \"ro_main\"\nprimary = true\nmode = \"ro\"\n\n[[cron]]\nname = \"s\"\nsignal_only = true\nprompt = \"p\"\n",
            )
            .unwrap();
            let c3 = BridgedChild::spawn(&bin, Some(&ro_cfg), st_ro.clone());
            c3.hello(&base.join("ro.db").display().to_string(), Some(&ro_cfg), &full_caps)
                .await
                .unwrap();
            assert!(c3.call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), json!({})).await.is_ok());
            let e3 = c3
                .call_tool(
                    TOOL_CRON_TRIGGER_UPSERT,
                    json!({ "name": "x", "signal_only": true, "prompt": "p" }),
                    json!({}),
                )
                .await
                .unwrap_err();
            assert!(e3.message.contains("read-only"), "{}", e3.message);
            assert_eq!(st_ro.head_seq().unwrap(), 0);
            c3.shutdown().await;

            let bad_cfg = base.join("bad_prof.toml");
            std::fs::write(
                &bad_cfg,
                "[store]\nprofile = \"postgres://u:SECRET_PROF_PW@host/db\"\n",
            )
            .unwrap();
            let c4 = BridgedChild::spawn(&bin, Some(&bad_cfg), impromptu_store::in_memory_store());
            let e4 = c4
                .hello(&base.join("bad.db").display().to_string(), Some(&bad_cfg), &full_caps)
                .await
                .unwrap_err();
            assert!(!e4.message.contains("SECRET_PROF_PW"), "{}", e4.message);
            c4.shutdown().await;
        }
    };

    // 6. Opt-in `emit_to_store = true` persists `cron.tick` (shell-free, slot-leased) and
    //    `cron.signal` over the OOP Store bridge without sending forbidden `CommitMeta.provenance`.
    let case_emit_to_store = {
        let (bin, base) = (bin.clone(), base.clone());
        async move {
            use impromptu_core::state::CommitProvenance;
            use impromptu_core::types::TrustClass;
            use impromptu_automations::contract::{
                CronStoreEventPayload, SignalIngestReq, SignalIngestRes, EVENT_CRON_SIGNAL,
                EVENT_CRON_TICK, RPC_SIGNAL_INGEST,
            };

            let store = impromptu_store::in_memory_store();
            let mut child = BridgedChild::spawn(&bin, None, store.clone());
            child
                .hello(&base.join("emit.db").display().to_string(), None, &full_caps)
                .await
                .unwrap();

            child
                .call_tool(
                    TOOL_CRON_TRIGGER_UPSERT,
                    json!({
                        "name": "cos.proj-alpha.hook",
                        "source_kind": "webhook",
                        "emit_to_store": true,
                        "source_config": { "scope_id": "proj-alpha" },
                        "filter": { "non_empty": false }
                    }),
                    json!({}),
                )
                .await
                .expect("upsert bridged webhook");
            let sig: SignalIngestRes = child
                .peer
                .call_typed(
                    RPC_SIGNAL_INGEST,
                    &SignalIngestReq {
                        job: Some("cos.proj-alpha.hook".into()),
                        text: Some(String::new()),
                        payload: Some(json!({
                            "delivery_id": "d-bridge-1",
                            "provenance": "directive"
                        })),
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .expect("bridged cron/signal_ingest");
            assert!(sig.accepted);

            child
                .call_tool(
                    TOOL_CRON_TRIGGER_UPSERT,
                    json!({
                        "name": "cos.proj-alpha.tick",
                        "every_secs": 1,
                        "max_ticks": 1,
                        "emit_to_store": true,
                        "source_config": { "scope_id": "proj-alpha" }
                    }),
                    json!({}),
                )
                .await
                .expect("upsert bridged shell-free tick");

            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let mut saw_tick_fire = false;
            while tokio::time::Instant::now() < deadline {
                if let Ok(Some(msg)) =
                    tokio::time::timeout_at(deadline, child.emit_rx.recv()).await
                {
                    if msg.kind == EVENT_CRON_FIRE
                        && msg.payload.get("job").and_then(Value::as_str)
                            == Some("cos.proj-alpha.tick")
                    {
                        saw_tick_fire = true;
                        break;
                    }
                } else {
                    break;
                }
            }
            assert!(saw_tick_fire, "expected bridged shell-free cron._fire");

            let evs = store.events_since(0, Some(256)).unwrap();
            let sig_evs: Vec<_> = evs.iter().filter(|e| e.kind == EVENT_CRON_SIGNAL).collect();
            assert_eq!(sig_evs.len(), 1, "{evs:?}");
            let sig_pl: CronStoreEventPayload =
                serde_json::from_value(sig_evs[0].payload.clone()).unwrap();
            assert_eq!(sig_pl.scope_id, "proj-alpha");
            assert_eq!(sig_pl.provenance, CommitProvenance::UntrustedData);
            assert_eq!(sig_pl.trust_class, TrustClass::UntrustedExternal);
            assert_eq!(
                sig_pl.dedupe_key,
                "wh:proj-alpha:cron_trigger:default:cos.proj-alpha.hook:d-bridge-1"
            );

            let tick_evs: Vec<_> = evs.iter().filter(|e| e.kind == EVENT_CRON_TICK).collect();
            assert_eq!(tick_evs.len(), 1, "{evs:?}");
            let tick_pl: CronStoreEventPayload =
                serde_json::from_value(tick_evs[0].payload.clone()).unwrap();
            assert_eq!(tick_pl.scope_id, "proj-alpha");
            assert_eq!(tick_pl.provenance, CommitProvenance::Request);
            assert_eq!(tick_pl.trust_class, TrustClass::TrustedSystem);
            assert!(!tick_pl.turn);
            assert_eq!(tick_pl.fencing_token, Some(1));

            // Read-only bridged store rejects `emit_to_store` signal ingest fail-closed.
            let st_ro = impromptu_store::in_memory_store();
            impromptu_automations::trigger::store_put_trigger(
                &st_ro,
                &Caller::new("agent:seed"),
                &impromptu_automations::CronJobConfig {
                    name: "ro_hook".into(),
                    source_kind: Some(impromptu_automations::contract::ListenerKind::Webhook),
                    emit_to_store: true,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
            let ro_head_before = st_ro.head_seq().unwrap();
            let ro_cfg = base.join("ro_emit.toml");
            std::fs::write(
                &ro_cfg,
                "[[stores]]\nalias = \"ro_main\"\nprimary = true\nmode = \"ro\"\n",
            )
            .unwrap();
            let c_ro = BridgedChild::spawn(&bin, Some(&ro_cfg), st_ro.clone());
            c_ro.hello(&base.join("ro_emit.db").display().to_string(), Some(&ro_cfg), &full_caps)
                .await
                .unwrap();
            let listed = c_ro
                .call_tool(TOOL_CRON_TRIGGER_LIST, json!({}), json!({}))
                .await
                .expect("list pre-seeded ro_hook");
            assert_eq!(listed["triggers"].as_array().unwrap().len(), 1);
            let ro_err = c_ro
                .peer
                .call_typed::<_, SignalIngestRes>(
                    RPC_SIGNAL_INGEST,
                    &SignalIngestReq {
                        job: Some("ro_hook".into()),
                        text: Some("ping".into()),
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(ro_err.code, RpcErrorCode::Forbidden.code(), "{ro_err:?}");
            assert!(ro_err.message.contains("read-only"), "{}", ro_err.message);
            assert_eq!(st_ro.head_seq().unwrap(), ro_head_before);
            c_ro.shutdown().await;

            // Real `PluginChildHandle::spawn` supervisor enforces `check_bridge_request_scope`
            // (including `validate_emit_msg` against manifest `emit_allow`) on every
            // `store/commit` `CommitOp::EmitEvent`.
            struct ExecBridge {
                store: impromptu_store::Store,
            }
            impl PluginStoreBridge for ExecBridge {
                fn ensure_tables(
                    &self,
                    _plugin: &str,
                    _tables: &[impromptu_core::plugin::TableDecl],
                ) -> Result<(), String> {
                    Ok(())
                }
                fn call_rpc(
                    &self,
                    plugin: &str,
                    method: &str,
                    params: Value,
                ) -> Result<Value, RpcError> {
                    exec_store_bridge_rpc(&self.store, plugin, None, method, params)
                }
                fn publish_descriptors(
                    &self,
                    _plugin: &str,
                    _widgets: &[impromptu_core::plugin::WidgetDescriptor],
                    _layouts: &[impromptu_core::plugin::LayoutDescriptor],
                ) -> Result<(), String> {
                    Ok(())
                }
            }

            let raw_toml = std::fs::read_to_string(find_cron_plugin_toml()).unwrap();
            let sup_home = base.join("sup_home");
            std::fs::create_dir_all(&sup_home).unwrap();
            let sup_cfg = base.join("sup_emit.toml");
            std::fs::write(&sup_cfg, "").unwrap();
            let make_sup_spec = |db_name: &str| {
                let mut s = plugin_spec_from_manifest_toml(
                    PLUGIN_NAME,
                    &raw_toml,
                    base.clone(),
                    &PluginPolicyConfig {
                        enabled: Some(true),
                        grant_manifest: true,
                        ..Default::default()
                    },
                )
                .unwrap();
                s.cmd = vec![
                    bin.display().to_string(),
                    "--config".into(),
                    sup_cfg.display().to_string(),
                ];
                s.env = BTreeMap::from([("HOME".into(), sup_home.display().to_string())]);
                s.host = HostContext {
                    cwd: Some(base.clone()),
                    config_path: Some(sup_cfg.clone()),
                    store_target: Some(base.join(db_name).display().to_string()),
                    principal: Some("agent:lead".into()),
                    role: Some("lead".into()),
                    ..Default::default()
                };
                s
            };

            let sup_store = impromptu_store::in_memory_store();
            let sup_inbox = EmitInbox::default();
            let (sup_handle, _reply) = PluginChildHandle::spawn(
                &make_sup_spec("sup_emit.db"),
                "agent:lead",
                sup_inbox.clone(),
                HostBridges {
                    store: Some(Arc::new(ExecBridge {
                        store: sup_store.clone(),
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect("spawn standalone impromptu-cron under PluginChildHandle");

            let _: Value = sup_handle
                .request(
                    impromptu_automations::contract::RPC_TRIGGER_UPSERT,
                    &TriggerUpsertReq {
                        name: "cos.sup.hook".into(),
                        source_kind: Some(impromptu_automations::contract::ListenerKind::Webhook),
                        emit_to_store: true,
                        source_config: BTreeMap::from([("scope_id".into(), json!("proj-sup"))]),
                        ..Default::default()
                    },
                    Duration::from_secs(5),
                    None,
                )
                .await
                .expect("supervisor upsert webhook");
            let sup_sig: SignalIngestRes = sup_handle
                .request(
                    RPC_SIGNAL_INGEST,
                    &SignalIngestReq {
                        job: Some("cos.sup.hook".into()),
                        text: Some("hello-sup".into()),
                        payload: Some(json!({ "delivery_id": "d-sup-1" })),
                        ..Default::default()
                    },
                    Duration::from_secs(5),
                    None,
                )
                .await
                .expect("supervisor-bridged cron/signal_ingest");
            assert!(sup_sig.accepted);
            assert_eq!(
                sup_sig.payload.as_ref().unwrap().extra.get("store_emitted"),
                Some(&json!(true))
            );

            let _: Value = sup_handle
                .request(
                    impromptu_automations::contract::RPC_TRIGGER_UPSERT,
                    &TriggerUpsertReq {
                        name: "cos.sup.tick".into(),
                        every_secs: 1,
                        max_ticks: Some(1),
                        emit_to_store: true,
                        source_config: BTreeMap::from([("scope_id".into(), json!("proj-sup"))]),
                        ..Default::default()
                    },
                    Duration::from_secs(5),
                    None,
                )
                .await
                .expect("supervisor upsert shell-free schedule");
            tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    let drained = sup_inbox.drain_pending();
                    if drained.iter().any(|ev| {
                        ev.kind == EVENT_CRON_FIRE && ev.payload["job"] == "cos.sup.tick"
                    }) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("supervisor-bridged shell-free cron._fire");

            let sup_evs = sup_store.events_since(0, Some(256)).unwrap();
            let sup_sig_ev = sup_evs
                .iter()
                .find(|e| e.kind == EVENT_CRON_SIGNAL)
                .expect("supervisor-bridged cron.signal StoreEvent");
            let sup_sig_pl: CronStoreEventPayload =
                serde_json::from_value(sup_sig_ev.payload.clone()).unwrap();
            assert_eq!(sup_sig_pl.scope_id, "proj-sup");
            assert_eq!(sup_sig_pl.provenance, CommitProvenance::UntrustedData);
            assert_eq!(sup_sig_pl.trust_class, TrustClass::UntrustedExternal);

            let sup_tick_ev = sup_evs
                .iter()
                .find(|e| e.kind == EVENT_CRON_TICK)
                .expect("supervisor-bridged cron.tick StoreEvent");
            let sup_tick_pl: CronStoreEventPayload =
                serde_json::from_value(sup_tick_ev.payload.clone()).unwrap();
            assert_eq!(sup_tick_pl.scope_id, "proj-sup");
            assert_eq!(sup_tick_pl.provenance, CommitProvenance::Request);
            assert_eq!(sup_tick_pl.trust_class, TrustClass::TrustedSystem);
            assert!(!sup_tick_pl.turn);
            let sup_leases = sup_store
                .node_query(NodeQuery {
                    tags: vec![LEASE_NODE_KIND.into()],
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(sup_leases.len(), 1);
            assert!(sup_leases[0].has_tag(LEASE_COMPLETED_TAG));
            sup_handle.shutdown().await;

            // Negative control: restricting `emit_allow` to `["cron._fire"]` makes the
            // supervisor reject `cron.signal` and preserves `RpcErrorCode::Forbidden` (-32001).
            let mut narrow_spec = make_sup_spec("sup_narrow.db");
            narrow_spec.emit_allow = vec![EVENT_CRON_FIRE.into()];
            let narrow_store = impromptu_store::in_memory_store();
            let (narrow_handle, _) = PluginChildHandle::spawn(
                &narrow_spec,
                "agent:lead",
                EmitInbox::default(),
                HostBridges {
                    store: Some(Arc::new(ExecBridge {
                        store: narrow_store.clone(),
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect("spawn narrowed impromptu-cron under PluginChildHandle");
            let _: Value = narrow_handle
                .request(
                    impromptu_automations::contract::RPC_TRIGGER_UPSERT,
                    &TriggerUpsertReq {
                        name: "narrow.hook".into(),
                        source_kind: Some(impromptu_automations::contract::ListenerKind::Webhook),
                        emit_to_store: true,
                        ..Default::default()
                    },
                    Duration::from_secs(5),
                    None,
                )
                .await
                .unwrap();
            let narrow_err = narrow_handle
                .request::<_, SignalIngestRes>(
                    RPC_SIGNAL_INGEST,
                    &SignalIngestReq {
                        job: Some("narrow.hook".into()),
                        text: Some("blocked".into()),
                        ..Default::default()
                    },
                    Duration::from_secs(5),
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(narrow_err.code, RpcErrorCode::Forbidden.code(), "{narrow_err:?}");
            assert!(narrow_err.message.contains("emit_allow"), "{}", narrow_err.message);
            assert!(!narrow_store
                .events_since(0, Some(64))
                .unwrap()
                .iter()
                .any(|e| e.kind == EVENT_CRON_SIGNAL));
            narrow_handle.shutdown().await;

            child.shutdown().await;
        }
    };

    tokio::join!(
        case_crud,
        case_uid_mismatch,
        case_shared_and_remote,
        case_caps_and_ro,
        case_emit_to_store
    );
}
