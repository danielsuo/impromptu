//! Live NDJSON process & `MethodSpec` contract parity tests for `plugins/cron/`.

#[path = "../../../plugins/turn/tests/common/mod.rs"]
mod common;

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    HostContext,
    PluginManifest,
    ShutdownParams,
};
use impromptu_core::rpc::{MethodSpec, RpcPeer, RpcRegistry};
use impromptu_turn::parse_null_default;
use impromptu_turn::schema_for;
use impromptu_cron::contract::{
    cron_host_methods, cron_plugin_methods, cron_rpc_methods, methods, CronJobConfig, HelloParams,
    HelloReply, ToolCallParams, ToolCallResult, ToolsListResult, TriggerListReq, TriggerListRes,
    TriggerUpsertReq, CALLBACK_EVENTS, CONSUMED_EVENTS, EMITTED_EVENTS, EVENT_CRON_FIRE,
    EVENT_CRON_SIGNAL, EVENT_CRON_TICK, EVENT_TURN_START, METHOD_EVENT_EMIT, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST, PLUGIN_NAME, RPC_METHODS_METHOD,
    RPC_VERSION, TOOL_CRON_TRIGGER_DELETE, TOOL_CRON_TRIGGER_GET, TOOL_CRON_TRIGGER_LIST,
    TOOL_CRON_TRIGGER_PAUSE, TOOL_CRON_TRIGGER_RESUME, TOOL_CRON_TRIGGER_UPSERT,
};
use impromptu_cron::{plugin_builder, CronRuntime};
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

fn find_cron_bin() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-cron") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return absolutize(pb);
        }
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-cron");
        if cand.exists() {
            return absolutize(cand);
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
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("impromptu-cron") {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate impromptu-cron binary");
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
                            == Some("cron")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate plugins/cron/plugin.toml");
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
    assert_eq!(cron_rpc_methods().len(), 7);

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
        "auto_title": null
    }))
    .unwrap();
    assert_eq!(upsert_with_nulls.name, "nightly");
    assert_eq!(upsert_with_nulls.every_secs, 0);
    assert!(!upsert_with_nulls.signal_only);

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

    let reg = RpcRegistry::new();
    let peer = Arc::new(RpcPeer::spawn(child_stdout, child_stdin, reg));

    let hello_raw = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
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
                    "auto_title": null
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
