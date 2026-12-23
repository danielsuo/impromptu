//! Contract tests for `plugins/codemode/` (`MethodSpec` catalog, `plugin.toml` parity,
//! strict config resolution/layering, opt-in defaults, and live `impromptu-codemode` NDJSON wire).

use impromptu_codemode::{
    builtin_plugin_spec, codemode_host_methods, codemode_plugin_methods, methods, plugin_builder,
    resolve_codemode_config, CodeModeConfig, ToolExecuteResult, CODEMODE_PLUGIN_TOML,
    CODEMODE_TOOL_NAMES, PLUGIN_NAME, RPC_VERSION, TOOL_EXECUTE, TOOL_SEARCH,
};
use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    Capability,
    ConfigReloadParams,
    ConfigReloadResult,
    GroupConfigEntry,
    HelloParams,
    HelloReply,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolsListParams,
    ToolsListResult,
    METHOD_CONFIG_RELOAD,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::{validate_hello_methods, ToolCallResult};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_turn::DoorClass;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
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

fn find_codemode_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-codemode")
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
        let cand = dir.join("impromptu-codemode");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = walk_find(Path::new(&srcdir), "impromptu-codemode") {
            return found;
        }
    }
    panic!("could not locate compiled `impromptu-codemode` binary");
}

fn spawn_peer(bin: &Path) -> (tokio::process::Child, RpcPeer) {
    let mut child = tokio::process::Command::new(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-codemode binary");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());
    (child, peer)
}

#[test]
fn codemode_method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = codemode_plugin_methods();
    let host_methods = codemode_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(!host_methods.is_empty());
    assert!(all_methods.len() >= plugin_methods.len());
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, false, false, false, &plugin_methods)
        .unwrap();

    let builder_methods = plugin_builder(None).unwrap().method_specs().unwrap();
    let expected: BTreeSet<String> = plugin_methods.iter().map(|m| m.method.clone()).collect();
    let actual: BTreeSet<String> = builder_methods.iter().map(|m| m.method.clone()).collect();
    assert_eq!(actual, expected);

    let dir = std::env::temp_dir();
    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &dir,
        CODEMODE_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(
        spec.default_enabled,
        Some(true),
        "codemode must be default-enabled for lazy tool discovery"
    );
    assert!(spec.allowed.allows(Capability::Tools));
    assert!(spec.allowed.allows(Capability::ToolsInvoke));
    assert!(
        spec.callbacks.is_empty(),
        "plugin.toml callbacks must be empty"
    );
    assert!(
        spec.emit_allow.is_empty(),
        "plugin.toml emit_allow must be empty"
    );

    let toml_names: BTreeSet<&str> = spec.tools.iter().map(|t| t.name.as_str()).collect();
    let const_names: BTreeSet<&str> = CODEMODE_TOOL_NAMES.iter().copied().collect();
    assert_eq!(toml_names, const_names);

    let doors: BTreeMap<&str, Option<DoorClass>> = spec
        .tools
        .iter()
        .map(|t| (t.name.as_str(), t.door.as_deref().map(|s| DoorClass::from_slug(s).unwrap())))
        .collect();
    assert_eq!(doors.get(TOOL_SEARCH), Some(&Some(DoorClass::Read)));
    assert_eq!(doors.get(TOOL_EXECUTE), Some(&Some(DoorClass::TwoWay)));

    // Config schema keys in plugin.toml must match serialized CodeModeConfig fields.
    let default_cfg_json = serde_json::to_value(CodeModeConfig::default()).unwrap();
    let cfg_keys: BTreeSet<&str> = default_cfg_json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let schema = spec
        .config_schema
        .as_ref()
        .expect("plugin.toml declares config_schema");
    let schema_keys: BTreeSet<&str> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(schema_keys, cfg_keys);

    // Enabled by default (`default_enabled = true`) when binary is discoverable; explicit
    // `[plugins.codemode] enabled = false` disables it.
    if impromptu_codemode::find_codemode_bin().is_some() {
        assert!(builtin_plugin_spec(None).is_some());
    }
    let tmp = tempfile::tempdir().unwrap();
    let cfg_off = tmp.path().join("off.toml");
    std::fs::write(&cfg_off, "[plugins.codemode]\nenabled = false\n").unwrap();
    assert!(builtin_plugin_spec(Some(&cfg_off)).is_none());
}

#[test]
fn codemode_config_resolution_layering_and_strict_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing.toml");
    let (en, cfg) =
        resolve_codemode_config(Some(&missing), &Value::Null, &BTreeMap::new()).unwrap();
    assert!(en);
    assert_eq!(cfg, CodeModeConfig::default());

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[codemode]\nenabled = true\nmax_calls = 10\ntimeout_ms = 2500\n",
    )
    .unwrap();
    let mut groups = BTreeMap::new();
    groups.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"max_output_bytes": 1024}),
        },
    );
    let (en, merged) =
        resolve_codemode_config(Some(&cfg_path), &json!({"max_calls": 5}), &groups).unwrap();
    assert!(en);
    assert_eq!(merged.timeout_ms, 2500);
    assert_eq!(merged.max_calls, 5);
    assert_eq!(merged.max_output_bytes, 1024);

    // Unknown fields and out-of-range limits fail loudly.
    for bad in [
        json!({"unknown_key": 1}),
        json!({"max_calls": 0}),
        json!({"max_calls": 101}),
        json!({"max_searches": 0}),
        json!({"timeout_ms": 0}),
        json!({"timeout_ms": 60_001}),
        json!({"max_output_bytes": 128}),
        json!({"max_memory_bytes": 1024}),
        json!({"max_stack_size": 8}),
        json!({"max_recursion_depth": 0}),
        json!({"max_loop_iterations": 0}),
        json!({"max_code_bytes": 0}),
        json!({"enabled": "yes"}),
        json!("not-an-object"),
    ] {
        assert!(
            resolve_codemode_config(None, &bad, &BTreeMap::new()).is_err(),
            "expected config rejection for {bad}"
        );
    }

    // Disabled group short-circuits cleanly without validating unused fields.
    let mut disabled = BTreeMap::new();
    disabled.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: false,
            config: json!({"max_calls": 0}),
        },
    );
    let (en, _) = resolve_codemode_config(None, &Value::Null, &disabled).unwrap();
    assert!(!en);
}

#[tokio::test]
async fn codemode_live_binary_ndjson_hello_rpc_methods_tools_and_config_reload() {
    let bin = find_codemode_bin();
    let (mut child, peer) = spawn_peer(&bin);

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                config: Value::Null,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.rpc_version, RPC_VERSION);
    assert!(hello.events.is_empty());
    validate_hello_methods(PLUGIN_NAME, &hello.methods).unwrap();

    let rpc_methods: Vec<MethodSpec> = peer
        .call_typed(RPC_METHODS_METHOD, &Value::Null, None, None)
        .await
        .unwrap();
    let hello_names: BTreeSet<String> = hello.methods.iter().map(|m| m.method.clone()).collect();
    let rpc_names: BTreeSet<String> = rpc_methods.iter().map(|m| m.method.clone()).collect();
    let contract_names: BTreeSet<String> = codemode_plugin_methods()
        .into_iter()
        .map(|m| m.method)
        .collect();
    assert_eq!(hello_names, contract_names);
    assert_eq!(rpc_names, contract_names);

    let listed: ToolsListResult = peer
        .call_typed(METHOD_TOOLS_LIST, &ToolsListParams::default(), None, None)
        .await
        .unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        CODEMODE_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(listed.tools.len(), manifest.tools.len());
    for t in &manifest.tools {
        let decl = listed
            .tools
            .iter()
            .find(|d| d.name == t.name)
            .unwrap_or_else(|| panic!("missing tool {} from live tools/list", t.name));
        assert_eq!(decl.door, t.door, "door mismatch for {}", t.name);
    }

    // Disable via config/reload -> tools cleared and execution rejected.
    let mut off_groups = BTreeMap::new();
    off_groups.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: false,
            config: Value::Null,
        },
    );
    let reload_off: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: off_groups,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(reload_off.ok);
    assert!(reload_off.active_groups.is_empty());
    assert!(reload_off.tools.is_empty());

    let disabled_call: Result<ToolCallResult, _> = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_EXECUTE.into(),
                args: json!({"code": "1 + 2"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await;
    assert!(
        disabled_call.is_err(),
        "expected tool_execute to fail while disabled, got {disabled_call:?}"
    );

    // Invalid reload fails with InvalidParams and leaves plugin intact.
    let bad_reload: Result<ConfigReloadResult, _> = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: json!({"max_calls": 0}),
                group_configs: BTreeMap::new(),
            },
            None,
            None,
        )
        .await;
    assert_eq!(
        bad_reload.unwrap_err().code,
        RpcErrorCode::InvalidParams.code()
    );

    // Re-enable via config/reload and run a pure JS snippet over NDJSON.
    let mut on_groups = BTreeMap::new();
    on_groups.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"max_calls": 2}),
        },
    );
    let reload_on: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                config: Value::Null,
                group_configs: on_groups,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reload_on.active_groups, vec![PLUGIN_NAME.to_string()]);
    assert_eq!(reload_on.tools.len(), 2);

    let exec_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_EXECUTE.into(),
                args: json!({"code": "const xs = [1, 2, 3]; return xs.reduce((a, b) => a + b, 0);"}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let parsed: ToolExecuteResult =
        serde_json::from_str(exec_res.text.as_deref().expect("tool_execute text")).unwrap();
    assert!(parsed.ok);
    assert_eq!(parsed.result, Some(json!(6)));
    assert_eq!(parsed.calls, 0);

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
    assert!(status.success(), "expected clean exit, got {status}");
}

#[tokio::test]
async fn codemode_live_binary_hello_honors_disabled_group_and_rejects_invalid_config() {
    let bin = find_codemode_bin();

    let (mut child, peer) = spawn_peer(&bin);
    let mut off = BTreeMap::new();
    off.insert(
        PLUGIN_NAME.to_string(),
        GroupConfigEntry {
            enabled: false,
            config: Value::Null,
        },
    );
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                config: Value::Null,
                group_configs: off,
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(hello.tools.is_empty());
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
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;

    let (mut child2, peer2) = spawn_peer(&bin);
    let err = peer2
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                config: json!({"bogus_field": 123}),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::InvalidParams.code());
    drop(peer2);
    let _ = child2.kill().await;
}
