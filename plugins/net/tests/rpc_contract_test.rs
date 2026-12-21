//! Live NDJSON binary & `MethodSpec` contract parity tests for `plugins/net/`.

use impromptu_core::plugin::{parse_plugin_manifest_str, PluginManifest, ShutdownParams};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_turn::schema_for;
use impromptu_net::contract::{
    methods, net_host_methods, net_plugin_methods, net_rpc_methods, parse_null_default,
    HelloParams, HelloReply, NetEmitParams, NetHeartbeatParams, NetPluginConfig, NetProbeParams,
    NetReconcileParams, NetWorkspaceLockParams, NetWorkspaceUnlockParams, DECLARED_SOURCES,
    EMITTED_EVENTS, EVENT_EXTERNAL, HOST_CAPABILITIES, METHOD_EVENT_EMIT, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, PLUGIN_NAME, RPC_METHODS_METHOD, RPC_NET_EMIT,
    RPC_NET_PLACEMENT_SNAPSHOT, RPC_NET_PLACE_EMIT, RPC_NET_PROBE, RPC_NET_SERVE, RPC_NET_WATCHDOG,
    RPC_VERSION, SOURCE_LISTENER,
};
use impromptu_net::{plugin_builder, PlacementSnapshot, WatchdogSnapshot};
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

fn find_net_bin() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-net") {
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
        let cand = dir.join("impromptu-net");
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
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("impromptu-net") {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate impromptu-net binary");
}

fn find_net_plugin_toml() -> PathBuf {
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
                            == Some("net")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate plugins/net/plugin.toml");
}

#[test]
fn contract_catalog_config_bounds_and_plugin_toml_parity() {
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

    let plugin_side = net_plugin_methods();
    let host_side = net_host_methods();
    assert_eq!(all.len(), plugin_side.len() + host_side.len());
    assert_eq!(net_rpc_methods().len(), 12);
    assert_eq!(host_side.len(), 1);
    assert_eq!(host_side[0].method, METHOD_EVENT_EMIT);
    assert_eq!(HOST_CAPABILITIES, &["events.blocking", "events.emit"]);

    let builder_specs = plugin_builder()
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
        "net::contract::net_plugin_methods() drifted from PluginBuilder::method_specs()"
    );
    for (name, cspec) in &by_name_contract {
        assert_eq!(
            Some(cspec),
            by_name_builder.get(name),
            "MethodSpec '{name}' mismatch between contract.rs and PluginBuilder"
        );
    }

    // Verify positive (>= 1) & minLength (1) bounds in schemas.
    let cfg_schema = schema_for::<NetPluginConfig>();
    for field in [
        "timeout_secs",
        "stall_threshold_ms",
        "reconcile_interval_ms",
        "fallback_cache_cap",
    ] {
        assert_eq!(
            cfg_schema["properties"][field]["minimum"].as_u64(),
            Some(1),
            "NetPluginConfig.{field} expected minimum: 1 in {cfg_schema}"
        );
    }
    for field in [
        "unix_listen",
        "http_listen",
        "bearer_token",
        "outbound_bearer_token",
    ] {
        assert_eq!(
            cfg_schema["properties"][field]["minLength"].as_u64(),
            Some(1),
            "NetPluginConfig.{field} expected minLength: 1 in {cfg_schema}"
        );
    }
    let emit_schema = schema_for::<NetEmitParams>();
    assert_eq!(
        emit_schema["properties"]["target"]["minLength"].as_u64(),
        Some(1)
    );
    assert_eq!(
        emit_schema["properties"]["kind"]["minLength"].as_u64(),
        Some(1)
    );
    assert_eq!(
        emit_schema["properties"]["timeout_secs"]["minimum"].as_u64(),
        Some(1)
    );
    assert_eq!(emit_schema["required"], json!(["target", "kind"]));

    let probe_schema = schema_for::<NetProbeParams>();
    assert_eq!(probe_schema["required"], json!(["url"]));

    let rec_schema = schema_for::<NetReconcileParams>();
    assert_eq!(
        rec_schema["properties"]["source_id"]["minLength"].as_u64(),
        Some(1)
    );
    assert_eq!(rec_schema["required"], json!(["source_id"]));

    let hb_schema = schema_for::<NetHeartbeatParams>();
    assert_eq!(hb_schema["required"], json!(["source_id"]));

    let lock_schema = schema_for::<NetWorkspaceLockParams>();
    assert_eq!(
        lock_schema["required"],
        json!(["host_id", "workspace_path", "holder_id"])
    );
    let unlock_schema = schema_for::<NetWorkspaceUnlockParams>();
    assert_eq!(
        unlock_schema["required"],
        json!(["host_id", "workspace_path", "holder_id"])
    );
    assert!(parse_null_default::<NetPluginConfig>(json!({ "http_listn": "127.0.0.1:0" })).is_err());

    // Verify Value::Null config defaulting and fail-closed validation.
    assert_eq!(
        parse_null_default::<NetPluginConfig>(Value::Null).unwrap(),
        NetPluginConfig::default()
    );
    let with_nulls: NetPluginConfig = parse_null_default(json!({
        "emit_tool": null,
        "timeout_secs": 15,
    }))
    .unwrap();
    assert!(!with_nulls.emit_tool);
    assert_eq!(with_nulls.timeout_secs, Some(15));
    assert!(with_nulls.validate().is_ok());
    assert!(NetPluginConfig {
        timeout_secs: Some(0),
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(NetPluginConfig {
        http_listen: Some("   ".into()),
        ..Default::default()
    }
    .validate()
    .is_err());

    // Verify plugin.toml emits / emit_allow / [[sources]] / [capabilities] parity.
    let raw = std::fs::read_to_string(find_net_plugin_toml()).unwrap();
    let manifest: PluginManifest = toml::from_str(&raw).unwrap();
    assert_eq!(manifest.emits, EMITTED_EVENTS);
    assert_eq!(manifest.capabilities.emit_allow, EMITTED_EVENTS);
    let raw_toml: toml::Value = toml::from_str(&raw).unwrap();
    let src_names: Vec<&str> = raw_toml["sources"]
        .as_array()
        .expect("plugin.toml missing [[sources]]")
        .iter()
        .map(|s| s["name"].as_str().expect("source entry missing name"))
        .collect();
    assert_eq!(src_names, DECLARED_SOURCES);
    assert_eq!(manifest.capabilities.allow, HOST_CAPABILITIES);
    assert_eq!(EVENT_EXTERNAL, "external");
    assert_eq!(SOURCE_LISTENER, "listener");

    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        find_net_plugin_toml().parent().unwrap(),
        &raw,
        None,
    )
    .unwrap();
    assert_eq!(spec.name, PLUGIN_NAME);
}

#[tokio::test]
async fn live_ndjson_net_binary_matches_contract_and_validates_config() {
    let bin = find_net_bin();

    // Case 1: Invalid plugin/hello config fails closed with -32602 (InvalidParams).
    for bad_cfg in [
        json!({ "timeout_secs": 0 }),
        json!({ "timeout_secs": "not-an-int" }),
        json!({ "http_listen": "  " }),
        json!({ "http_listn": "127.0.0.1:0" }),
    ] {
        let mut child = Command::new(&bin)
            .arg("--defer-listen")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn impromptu-net");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());
        let err = peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    config: bad_cfg.clone(),
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err("invalid config must fail closed");
        assert_eq!(
            err.code,
            RpcErrorCode::InvalidParams.code(),
            "expected -32602 for {bad_cfg}: {err:?}"
        );
        peer.close();
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    // Case 2: Null config + valid config succeed; hello == rpc/methods == net_plugin_methods().
    let mut child = Command::new(&bin)
        .arg("--defer-listen")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-net");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = Arc::new(RpcPeer::spawn(stdout, stdin, RpcRegistry::new()));

    let hello_raw = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                config: Value::Null,
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("plugin/hello(null)");
    let hello: HelloReply = serde_json::from_value(hello_raw).unwrap();
    assert_eq!(hello.config_schema, Some(schema_for::<NetPluginConfig>()));

    let rpc_methods_raw = peer
        .call(
            RPC_METHODS_METHOD,
            Value::Null,
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("rpc/methods");
    let rpc_methods: Vec<MethodSpec> = serde_json::from_value(rpc_methods_raw).unwrap();

    let sort_specs = |mut v: Vec<MethodSpec>| -> Vec<MethodSpec> {
        v.sort_by(|a, b| a.method.cmp(&b.method));
        v
    };
    assert_eq!(
        sort_specs(hello.methods.clone()),
        sort_specs(rpc_methods),
        "plugin/hello.methods drifted from rpc/methods"
    );
    assert_eq!(
        sort_specs(hello.methods),
        sort_specs(net_plugin_methods()),
        "live plugin/hello.methods drifted from net::contract::net_plugin_methods()"
    );

    // Re-hello with valid partial config + explicit null bool default.
    let ok_hello_raw = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                config: json!({
                    "emit_tool": null,
                    "timeout_secs": 15,
                    "stall_threshold_ms": 5000 }),
                    ..Default::default()
                })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("plugin/hello(valid partial)");
    let ok_hello: HelloReply = serde_json::from_value(ok_hello_raw).unwrap();
    assert_eq!(ok_hello.name.as_deref(), Some(PLUGIN_NAME));

    // Verify net/watchdog & net/placement_snapshot accept both {} and Value::Null.
    for param in [json!({}), Value::Null] {
        let wd_raw = peer
            .call(
                RPC_NET_WATCHDOG,
                param.clone(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("net/watchdog");
        let _wd: WatchdogSnapshot = serde_json::from_value(wd_raw).unwrap();

        let pl_raw = peer
            .call(
                RPC_NET_PLACEMENT_SNAPSHOT,
                param,
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("net/placement_snapshot");
        let _pl: PlacementSnapshot = serde_json::from_value(pl_raw).unwrap();
    }

    // Verify net/serve, net/emit, net/place_emit, and net/probe fail closed with -32602 on violated bounds.
    for (method, bad_params) in [
        (RPC_NET_SERVE, json!({ "bearer_token": "  " })),
        (RPC_NET_SERVE, json!({ "http_listen": "" })),
        (
            RPC_NET_EMIT,
            json!({ "target": "unix:///tmp/a", "kind": "external", "timeout_secs": 0 }),
        ),
        (RPC_NET_EMIT, json!({ "target": "", "kind": "external" })),
        (
            RPC_NET_EMIT,
            json!({ "target": "unix:///tmp/a", "kind": "  " }),
        ),
        (
            RPC_NET_EMIT,
            json!({ "target": "unix:///tmp/a", "kind": "external", "bearer_token": "" }),
        ),
        (
            RPC_NET_PLACE_EMIT,
            json!({ "kind": "   ", "dry_run": false }),
        ),
        (RPC_NET_PROBE, json!({ "url": "   " })),
    ] {
        let err = peer
            .call(
                method,
                bad_params.clone(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err("expected -32602 on violated schema bound");
        assert_eq!(
            err.code,
            RpcErrorCode::InvalidParams.code(),
            "expected -32602 for {method} {bad_params}: {err:?}"
        );
    }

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
    assert!(status.success(), "impromptu-net exit: {status}");
}
