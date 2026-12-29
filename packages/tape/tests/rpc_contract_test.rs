//! Contract tests for `packages/tape/` (`MethodSpec` catalog, `plugin.toml` parity,
//! `TapeHelloConfig` fail-closed validation, schema bounds, and live `impromptu-tape` NDJSON checks).

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    HelloParams,
    HelloReply,
    HostContext,
    PluginPolicyConfig,
    ShutdownParams,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::agent::model::validate_hello_methods;
use impromptu_core::rpc::{
    schema_for, MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
use impromptu_tape::{
    build_tape_plugin, methods, tape_host_methods, tape_plugin_methods, TapeEnvConfig,
    TapeHelloConfig, TapeRewindParams, METHOD_TAPE_REWIND, PLUGIN_NAME, PLUGIN_VERSION,
    RPC_VERSION, TAPE_CONSUMED_EVENTS, TAPE_PLUGIN_TOML,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::BufReader;

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn walk_find(root: &Path, file: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().and_then(|s| s.to_str()) == Some(file) {
                return Some(absolutize(p));
            }
        }
    }
    None
}

fn find_tape_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-tape")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        return absolutize(pb);
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-tape");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = walk_find(Path::new(&srcdir), "impromptu-tape") {
            return found;
        }
    }
    panic!("could not locate compiled `impromptu-tape` binary");
}

fn by_method(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn assert_specs_eq(label: &str, left: Vec<MethodSpec>, right: Vec<MethodSpec>) {
    let lm = by_method(left);
    let rm = by_method(right);
    let lk: BTreeSet<&String> = lm.keys().collect();
    let rk: BTreeSet<&String> = rm.keys().collect();
    assert_eq!(lk, rk, "{label}: method keys differ");
    for (k, lv) in &lm {
        assert_eq!(Some(lv), rm.get(k), "{label}: MethodSpec differs for `{k}`");
    }
}

fn parse_toml_consumes(toml_src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut in_consumes = false;
    for line in toml_src.lines() {
        let t = line.trim();
        if t.starts_with("consumes = [") {
            in_consumes = true;
            continue;
        }
        if in_consumes {
            if t.starts_with(']') {
                break;
            }
            let item = t.trim_end_matches(',').trim().trim_matches('"');
            if !item.is_empty() {
                out.insert(item.to_string());
            }
        }
    }
    out
}

#[test]
fn tape_method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = tape_plugin_methods();
    let host_methods = tape_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(host_methods.is_empty());
    assert_eq!(by_method(all_methods.clone()), by_method(plugin_methods.clone()));
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods("tape", &plugin_methods).unwrap();
    validate_hello_surface_methods("tape", false, true, true, false, &plugin_methods).unwrap();

    // Full MethodSpec equality against `build_tape_plugin(...).method_specs()`.
    let builder_methods = build_tape_plugin(Arc::default(), TapeEnvConfig::default())
        .method_specs()
        .unwrap();
    assert_specs_eq("builder vs contract", builder_methods, plugin_methods.clone());

    // Check `tape/rewind` exposes typed `TapeRewindResult` schema & `steps >= 1` bound.
    let map = by_method(plugin_methods);
    let rewind_spec = &map[METHOD_TAPE_REWIND];
    let rewind_out = rewind_spec.output_schema.as_ref().unwrap();
    let rewind_in = &rewind_spec.input_schema;
    assert!(
        rewind_out["properties"]["rewound_turns"].is_object(),
        "expected typed TapeRewindResult output_schema, got {rewind_out}"
    );
    assert_eq!(rewind_in["properties"]["steps"]["minimum"].as_u64(), Some(1));


    // Check `plugin.toml` `consumes`, `[[callbacks]]`, `emit_allow`, and `tools` parity.
    let (manifest, _) = parse_plugin_manifest_str(
        "tape",
        &std::env::temp_dir(),
        TAPE_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert!(manifest.tools.is_empty());
    assert!(manifest.emit_allow.is_empty());
    let expected_consumed: BTreeSet<String> =
        TAPE_CONSUMED_EVENTS.iter().map(|s| (*s).into()).collect();
    let cb_patterns: BTreeSet<String> = manifest
        .callbacks
        .iter()
        .map(|c| c.pattern.clone())
        .collect();
    assert_eq!(parse_toml_consumes(TAPE_PLUGIN_TOML), expected_consumed);
    assert_eq!(cb_patterns, expected_consumed);

    // Check `TapeHelloConfig` defaults Value::Null and rejects invalid config fail-closed.
    assert_eq!(
        TapeHelloConfig::from_plugin_value(&Value::Null).unwrap(),
        TapeHelloConfig::default()
    );
    assert!(TapeHelloConfig::from_plugin_value(&json!({"retenton_days": 7})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!({"retention_days": 0})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!({"max_files": 0})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!({"mode": "invalid"})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!({"prune": "not-a-bool"})).is_err());
    assert!(TapeHelloConfig::from_plugin_value(&json!("bad-root-type")).is_err());

    // `apply_hello_checked` must be atomic (no host field mutation when `config` fails validation).
    let mut env_cfg = TapeEnvConfig::default();
    assert!(env_cfg
        .apply_hello_checked(&HelloParams {
            rpc_version: RPC_VERSION,
            host: HostContext {
                state_dir: Some(PathBuf::from("/tmp/should-not-persist")),
                principal: Some("attacker".into()),
                ..Default::default()
            },
            config: json!({"retenton_days": 7}),
            ..Default::default()
        })
        .is_err());
    assert_eq!(env_cfg.state_dir, None);
    assert_eq!(env_cfg.principal, None);
    let _ = schema_for::<TapeRewindParams>();
}

#[tokio::test]
async fn tape_live_binary_ndjson_hello_rpc_methods_and_fail_closed_config() {
    let bin = find_tape_bin();
    let dir = TempDir::new().unwrap();
    let tape_path = dir.path().join("contract.tape.jsonl");

    // 1. Spawn a fresh binary to verify fail-closed `plugin/hello` on out-of-range & unknown keys.
    for bad_cfg in [json!({"retention_days": 0}), json!({"retenton_days": 7})] {
        let mut bad_child = tokio::process::Command::new(&bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn impromptu-tape binary");
        let bad_peer = RpcPeer::spawn(
            BufReader::new(bad_child.stdout.take().unwrap()),
            bad_child.stdin.take().unwrap(),
            RpcRegistry::new(),
        );
        let bad_err = bad_peer
            .call_typed::<_, HelloReply>(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "w-bad".into(),
                    config: bad_cfg,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(bad_err.code, RpcErrorCode::InvalidParams.code());
        bad_peer.close();
        drop(bad_peer);
        let _ = tokio::time::timeout(Duration::from_secs(5), bad_child.wait()).await;
    }

    // 2. Spawn main binary with `config: Value::Null` and verify full contract parity.
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-tape binary");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "w-contract".into(),
                host: HostContext {
                    state_dir: Some(dir.path().to_path_buf()),
                    ..Default::default()
                },
                config: json!({"tape_path": tape_path.to_string_lossy()}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    // `HelloReply.{name, version, rpc_version}` and `events` must match `plugin.toml` parity.
    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        TAPE_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert_eq!(hello.name.as_deref(), Some(manifest.name.as_str()));
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.version.as_deref(), manifest.version.as_deref());
    assert_eq!(hello.version.as_deref(), Some(PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, manifest.rpc_version);
    assert_eq!(hello.rpc_version, RPC_VERSION);
    validate_hello_methods("tape", &hello.methods).unwrap();
    let expected_cb: BTreeMap<String, _> = manifest
        .callbacks
        .iter()
        .map(|c| (c.pattern.clone(), (c.mode, c.state, c.priority, c.non_lossy)))
        .collect();
    let hello_cb: BTreeMap<String, _> = hello
        .events
        .iter()
        .map(|c| (c.pattern.clone(), (c.mode, c.state, c.priority, c.non_lossy)))
        .collect();
    assert_eq!(hello_cb, expected_cb);

    // Full `MethodSpec` equality across `HelloReply.methods`, live `rpc/methods`, and `tape_plugin_methods()`.
    let rpc_methods: Vec<MethodSpec> = peer
        .call_typed(RPC_METHODS_METHOD, &Value::Null, None, None)
        .await
        .unwrap();
    let contract = tape_plugin_methods();
    assert_specs_eq("hello vs contract", hello.methods.clone(), contract.clone());
    assert_specs_eq("rpc/methods vs contract", rpc_methods, contract);

    // Fail-closed `tape/rewind` validation when `steps == 0` or unknown key `step` is passed.
    let rewind_err = peer
        .call_typed::<_, Value>(
            METHOD_TAPE_REWIND,
            &TapeRewindParams {
                tape_path: Some(tape_path.to_string_lossy().into_owned()),
                steps: Some(0),
                node_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(rewind_err.code, RpcErrorCode::InvalidParams.code());

    let typo_err = peer
        .call_typed::<_, Value>(
            METHOD_TAPE_REWIND,
            &json!({"tape_path": tape_path.to_string_lossy(), "step": 1}),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(typo_err.code, RpcErrorCode::InvalidParams.code());

    // Clean `plugin/shutdown` exits 0.
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "rpc_contract_test".into(),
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
        .unwrap()
        .unwrap();
    assert!(status.success(), "impromptu-tape exited with {status}");
}

