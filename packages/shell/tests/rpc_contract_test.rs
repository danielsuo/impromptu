//! Contract tests for `packages/shell/` (`MethodSpec` catalog, `plugin.toml` parity,
//! `Value::Null` defaulting, schema bounds, and live `impromptu-shell` NDJSON wire checks).

use impromptu_core::agent::ToolCall;
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_core_hello_methods,
    validate_hello_surface_methods,
    EventHandleResult,
    EventParams,
    HelloParams,
    HelloReply,
    OnTimeout,
    PluginManifest,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolCallResult,
    ToolsListParams,
    ToolsListResult,
    METHOD_CONFIG_RELOAD,
    METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    schema_for, MethodSpec, RpcPeer, RpcRegistry, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use impromptu_shell::{
    find_shell_bin, methods, plugin_builder, shell_host_methods, shell_plugin_methods, BashArgs,
    DryRunArgs, DryRunRefusal, ShellPluginConfig, EVENT_LOOP_BREAKER_ESCALATE, EVENT_STEP_START,
    EVENT_TOOL_CALL, EVENT_TOOL_DONE, EVENT_TURN_DONE, EVENT_TURN_START, PLUGIN_NAME,
    PLUGIN_VERSION, RPC_VERSION, SHELL_CONSUMED_EVENTS, SHELL_EMITTED_EVENTS, SHELL_PLUGIN_TOML,
    SHELL_TOOL_NAMES, TOOL_RUN_SHELL_COMMAND, TOOL_SHELL_DRY_RUN,
};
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

fn resolve_shell_bin() -> PathBuf {
    if let Some(pb) = option_env!("CARGO_BIN_EXE_impromptu-shell")
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        return absolutize(pb);
    }
    if let Some(pb) = find_shell_bin().filter(|p| p.exists()) {
        return absolutize(pb);
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
        if let Some(found) = walk_find(Path::new(&srcdir), "impromptu-shell") {
            return found;
        }
    }
    panic!("could not locate compiled `impromptu-shell` binary");
}

fn specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs
        .into_iter()
        .map(|spec| (spec.method.clone(), spec))
        .collect()
}

#[test]
fn shell_method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = shell_plugin_methods();
    let host_methods = shell_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(!host_methods.is_empty());
    assert!(all_methods.len() >= plugin_methods.len());
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_core_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &plugin_methods)
        .unwrap();

    let expected_plugin_names: BTreeSet<&str> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_EVENT_HANDLE,
        METHOD_CONFIG_RELOAD,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .collect();
    let actual_plugin_names: BTreeSet<&str> =
        plugin_methods.iter().map(|m| m.method.as_str()).collect();
    assert_eq!(actual_plugin_names, expected_plugin_names);
    let actual_host_names: Vec<&str> = host_methods.iter().map(|m| m.method.as_str()).collect();
    assert_eq!(actual_host_names, vec![METHOD_EVENT_EMIT]);

    let builder_methods = plugin_builder(None).method_specs().unwrap();
    assert_eq!(
        specs_by_name(builder_methods),
        specs_by_name(plugin_methods)
    );

    // Check `plugin.toml` consumes, emits, emit_allow, callbacks, and tool catalog parity.
    let raw_manifest: PluginManifest = parse_toml_str(SHELL_PLUGIN_TOML).unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        SHELL_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert_eq!(manifest.name, PLUGIN_NAME);
    assert_eq!(manifest.version.as_deref(), Some(PLUGIN_VERSION));

    let expected_consumed: BTreeSet<&str> = SHELL_CONSUMED_EVENTS.iter().copied().collect();
    let toml_consumes: BTreeSet<&str> = raw_manifest.consumes.iter().map(String::as_str).collect();
    let toml_callbacks: BTreeSet<&str> = manifest
        .callbacks
        .iter()
        .map(|c| c.pattern.as_str())
        .collect();
    assert_eq!(toml_consumes, expected_consumed);
    assert_eq!(toml_callbacks, expected_consumed);
    for cb in &manifest.callbacks {
        let expected = if cb.pattern == EVENT_TOOL_CALL {
            OnTimeout::FailClosed
        } else {
            OnTimeout::FailOpen
        };
        assert_eq!(
            cb.on_timeout, expected,
            "unexpected on_timeout for callback '{}'",
            cb.pattern
        );
    }

    let expected_emitted: BTreeSet<&str> = SHELL_EMITTED_EVENTS.iter().copied().collect();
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
    assert!(expected_emitted.contains(EVENT_LOOP_BREAKER_ESCALATE));

    let toml_tool_names: BTreeSet<&str> = manifest.tools.iter().map(|t| t.name.as_str()).collect();
    let const_tool_names: BTreeSet<&str> = SHELL_TOOL_NAMES.iter().copied().collect();
    assert_eq!(toml_tool_names, const_tool_names);

    // Verify `ShellPluginConfig` schema bounds and `Value::Null` defaulting.
    assert_eq!(
        ShellPluginConfig::from_plugin_value(&Value::Null).unwrap(),
        ShellPluginConfig::default()
    );
    assert!(ShellPluginConfig::from_plugin_value(&json!({"timeout_secs": 0})).is_err());
    assert!(ShellPluginConfig::from_plugin_value(&json!({"bashrc": "  "})).is_err());
    assert!(ShellPluginConfig::from_plugin_value(&json!("not-an-object")).is_err());

    let bash_schema = schema_for::<BashArgs>();
    assert_eq!(bash_schema["properties"]["command"]["minLength"], 1);
    assert_eq!(bash_schema["properties"]["timeout_seconds"]["minimum"], 1);
    let dry_schema = schema_for::<DryRunArgs>();
    assert_eq!(dry_schema["properties"]["command"]["minLength"], 1);
}

#[tokio::test]
async fn shell_live_binary_ndjson_hello_rpc_methods_tools_bounds_and_null_defaulting() {
    let bin = resolve_shell_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-shell binary");

    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());

    // 1. `plugin/hello` with `config: Value::Null` must default cleanly and match callbacks/methods.
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "rpc-contract-test".into(),
                runtime_id: 1,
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
    validate_core_hello_methods(PLUGIN_NAME, &hello.methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &hello.methods)
        .unwrap();

    let hello_cb_patterns: BTreeSet<&str> =
        hello.events.iter().map(|c| c.pattern.as_str()).collect();
    let expected_cb_patterns: BTreeSet<&str> = SHELL_CONSUMED_EVENTS.iter().copied().collect();
    assert_eq!(hello_cb_patterns, expected_cb_patterns);
    for cb in &hello.events {
        let expected = if cb.pattern == EVENT_TOOL_CALL {
            OnTimeout::FailClosed
        } else {
            OnTimeout::FailOpen
        };
        assert_eq!(
            cb.on_timeout, expected,
            "live hello on_timeout mismatch for '{}'",
            cb.pattern
        );
    }

    // 2. `rpc/methods` (called with `Value::Null`) must match full `MethodSpec` entries across
    //    `HelloReply.methods`, `PluginBuilder::method_specs()`, and `shell_plugin_methods()`.
    let rpc_methods: Vec<MethodSpec> = peer
        .call_typed(RPC_METHODS_METHOD, &Value::Null, None, None)
        .await
        .unwrap();
    let hello_specs = specs_by_name(hello.methods.clone());
    let rpc_specs = specs_by_name(rpc_methods);
    let builder_specs = specs_by_name(plugin_builder(None).method_specs().unwrap());
    let contract_specs = specs_by_name(shell_plugin_methods());
    assert_eq!(hello_specs, contract_specs);
    assert_eq!(rpc_specs, contract_specs);
    assert_eq!(builder_specs, contract_specs);

    // 3. `tools/list` must match `plugin.toml` catalog, doors, timeouts,
    //    descriptions, and positive schema bounds (`minLength >= 1`, `minimum >= 1`).
    //    (`ToolsListParams` in `core::plugin` is an empty object `{}`; `Value::Null` fails closed.)
    let tools_list_null_err = peer
        .call_typed::<_, ToolsListResult>(METHOD_TOOLS_LIST, &Value::Null, None, None)
        .await
        .unwrap_err();
    assert!(!tools_list_null_err.message.is_empty());
    let listed: ToolsListResult = peer
        .call_typed(METHOD_TOOLS_LIST, &ToolsListParams::default(), None, None)
        .await
        .unwrap();
    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        SHELL_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    assert_eq!(listed.tools.len(), manifest.tools.len());
    for mt in &manifest.tools {
        let lt = listed
            .tools
            .iter()
            .find(|d| d.name == mt.name)
            .unwrap_or_else(|| panic!("missing tool {} from live tools/list", mt.name));
        assert_eq!(lt.description, mt.description, "description mismatch for {}", mt.name);
        assert_eq!(lt.door, mt.door, "door mismatch for {}", mt.name);
        assert_eq!(lt.timeout_ms, mt.timeout_ms, "timeout_ms mismatch for {}", mt.name);
        assert_eq!(lt.parameters, mt.parameters, "schema mismatch for {}", mt.name);
        assert!(
            lt.parameters["properties"]["command"]["minLength"]
                .as_u64()
                .unwrap_or(0)
                >= 1
        );
    }
    let bash_decl = listed
        .tools
        .iter()
        .find(|t| t.name == TOOL_RUN_SHELL_COMMAND)
        .unwrap();
    assert_eq!(
        bash_decl.parameters["properties"]["timeout_seconds"]["minimum"],
        1
    );

    // 4. `tools/call` happy path + `Value::Null` / boundary validation fail-closed checks.
    let dry_ok: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_SHELL_DRY_RUN.into(),
                args: json!({"command": "echo hi"}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let refusal: DryRunRefusal =
        serde_json::from_str(dry_ok.text.as_deref().unwrap()).expect("DryRunRefusal JSON");
    assert!(!refusal.refused);

    for (tool, bad_args) in [
        (TOOL_RUN_SHELL_COMMAND, Value::Null),
        (TOOL_RUN_SHELL_COMMAND, json!({"command": ""})),
        (
            TOOL_RUN_SHELL_COMMAND,
            json!({"command": "echo hi", "timeout_seconds": 0}),
        ),
        (TOOL_SHELL_DRY_RUN, Value::Null),
        (TOOL_SHELL_DRY_RUN, json!({"command": "   "})),
    ] {
        let err = peer
            .call_typed::<_, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &ToolCallParams {
                    name: tool.into(),
                    args: bad_args,
                    turn: 1,
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(!err.message.is_empty());
    }

    // 5. `event/handle` covers consumed lifecycle events cleanly.
    for (idx, kind) in [
        EVENT_TURN_START,
        EVENT_STEP_START,
        EVENT_TOOL_CALL,
        EVENT_TOOL_DONE,
        EVENT_TURN_DONE,
    ]
    .into_iter()
    .enumerate()
    {
        let payload = match kind {
            EVENT_TOOL_CALL => serde_json::to_value(ToolCall {
                id: "tc1".into(),
                name: TOOL_RUN_SHELL_COMMAND.into(),
                args: json!({"command": "echo ok"}),
                ..Default::default()
            })
            .unwrap(),
            _ => Value::Null,
        };
        let ev_res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: kind.into(),
                    turn: idx as u64 + 1,
                    payload,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(!ev_res.compact);
    }

    // 6. Clean `plugin/shutdown` exits 0.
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
    assert!(status.success(), "impromptu-shell exited with {status}");
}

#[tokio::test]
async fn shell_live_binary_ndjson_hello_rejects_invalid_config() {
    let bin = resolve_shell_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-shell binary");

    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());

    let err = peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "bad-cfg".into(),
                runtime_id: 1,
                config: json!({"timeout_secs": 0 }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("timeout_secs"), "err={}", err.message);

    peer.close();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

#[tokio::test]
async fn shell_live_binary_event_handle_stays_responsive_during_long_command_and_reaps_pgid() {
    use impromptu_core::rpc::RpcErrorCode;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let pid_file = std::env::temp_dir().join(format!(
        "imp-shell-pgid-{}-{nonce}.pid",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&pid_file);

    let bin = resolve_shell_bin();
    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-shell binary");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "concurrent-test".into(),
                runtime_id: 1,
                config: Value::Null,
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("hello");

    let cmd = format!(
        "sleep 60 & echo $! > '{}'; wait",
        pid_file.display()
    );
    let peer_cmd = peer.clone();
    let inflight = tokio::spawn(async move {
        peer_cmd
            .call_typed::<ToolCallParams, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &ToolCallParams {
                    name: TOOL_RUN_SHELL_COMMAND.into(),
                    args: json!({"command": cmd, "timeout_seconds": 1}),
                    turn: 1,
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
    });

    let start = Instant::now();
    let grandchild_pid: u32 = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                break pid;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "grandchild pid file was not written"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    // While `run_shell_command` is actively executing in the `current_thread` OOP binary,
    // `event/handle` hooks must complete promptly and `SafeShell` must remain fail-closed.
    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_STEP_START.into(),
                turn: 1,
                payload: json!({"turn": 1, "step": 2}),
                state: None,
                state_meta: None,
            },
            Some(Duration::from_millis(500)),
            None,
        )
        .await
        .expect("step.start must not block behind running run_shell_command");

    let cred_err = peer
        .call_typed::<EventParams, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TOOL_CALL.into(),
                turn: 1,
                payload: json!(ToolCall {
                    id: "c-cred".into(),
                    name: TOOL_RUN_SHELL_COMMAND.into(),
                    args: json!({"command": "cat .env"}),
                    signature: None,
                }),
                state: None,
                state_meta: None,
            },
            Some(Duration::from_millis(500)),
            None,
        )
        .await
        .expect_err("credential guard must remain fail-closed during running command");
    assert_eq!(cred_err.error_code(), Some(RpcErrorCode::Forbidden), "err={cred_err:?}");

    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TURN_DONE.into(),
                turn: 1,
                payload: json!({"turn": 1, "status": "ok"}),
                state: None,
                state_meta: None,
            },
            Some(Duration::from_millis(500)),
            None,
        )
        .await
        .expect("turn.done must not block behind running run_shell_command");

    let res = inflight
        .await
        .expect("join inflight")
        .expect("command timeout must return recoverable ToolCallResult, not -32003");
    let text = res.text.unwrap_or_default();
    assert!(text.contains("Command timed out after 1s."), "text={text}");
    assert!(text.contains("124"), "expected exit code 124 in {text}");

    #[cfg(target_os = "linux")]
    {
        let proc_stat = PathBuf::from(format!("/proc/{grandchild_pid}/stat"));
        let reap_start = Instant::now();
        while let Ok(stat) = std::fs::read_to_string(&proc_stat) {
            // In PID-namespace sandboxes without a subreaper, a killed grandchild transitions to
            // `Z` (zombie) until PID 1 reaps it; it must never stay running/sleeping.
            let is_zombie = stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'));
            if is_zombie {
                break;
            }
            assert!(
                reap_start.elapsed() < Duration::from_secs(2),
                "orphaned grandchild pid {grandchild_pid} still alive: {stat}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let _ = grandchild_pid;
    let _ = std::fs::remove_file(&pid_file);

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "concurrent_test".into(),
        })
        .expect("shutdown params"),
    )
    .await
    .expect("shutdown");
    tokio::time::sleep(Duration::from_millis(25)).await;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("child exit timeout")
        .expect("child wait");
    assert!(status.success(), "impromptu-shell exited with {status}");
}
