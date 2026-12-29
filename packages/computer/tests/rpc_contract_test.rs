//! Manifest, config-schema parity, Gemini-safe tool schema, duplex RPC, and
//! standalone `impromptu-computer` OOP `core::rpc` + `ExecPlugins` tests.

mod common;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use common::FakeBackendFactory;
use impromptu_computer::{
    computer_host_methods, computer_plugin_methods, count_computer_inline_frames,
    find_forbidden_schema_keywords, methods, plugin_builder, run_plugin_io_with_factory,
    CompactParams, CompactResult, ComputerConfig, ComputerHostConfig, ComputerPolicyConfig,
    ALL_TOOL_NAMES, COMPUTER_PLUGIN_TOML, GROUP_COMPUTER, GROUP_COMPUTER_HOST,
    GROUP_COMPUTER_POLICY, METHOD_COMPUTER_CONTROL, METHOD_COMPUTER_HOST_STOP,
    METHOD_COMPUTER_SESSIONS, METHOD_COMPUTER_SETUP_PROBE, METHOD_CONTEXT_COMPACT,
    NETWORK_BLOCKED_PREFIX, PLUGIN_NAME, POLICY_BLOCKED_PREFIX, RPC_VERSION,
    TOOL_COMPUTER_HOST_OPEN,
};
use impromptu_core::agent::{Message, Part, ToolCall, ToolResult};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_core_hello_methods, validate_hello_surface_methods,
    ConfigReloadResult, EventHandleResult, EventParams, PluginPolicyConfig, StateMeta,
    ToolCallResult, METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

fn runfile_path(rel: &str) -> Option<PathBuf> {
    let srcdir = PathBuf::from(std::env::var_os("TEST_SRCDIR")?);
    if let Some(ws) = std::env::var_os("TEST_WORKSPACE") {
        let p = srcdir.join(ws).join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    let direct = srcdir.join(rel);
    direct.is_file().then_some(direct)
}

fn find_oop_bin() -> PathBuf {
    if let Some(bin) = option_env!("CARGO_BIN_EXE_impromptu-computer") {
        let p = PathBuf::from(bin);
        if p.is_file() {
            return p.canonicalize().unwrap_or(p);
        }
    }
    if let Some(rel) = option_env!("IMP_COMPUTER_BIN_REL") {
        if let Some(p) = runfile_path(rel) {
            return p.canonicalize().unwrap_or(p);
        }
    }
    panic!("cannot locate compiled impromptu-computer binary");
}

fn specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn assert_config_schema_matches(schema: &Value, default_val: &Value, expected_section: &str) {
    assert_eq!(schema["x-section"], json!(expected_section));
    assert_eq!(schema["additionalProperties"], json!(false));
    let props = schema["properties"].as_object().unwrap();
    let def_obj = default_val.as_object().unwrap();
    let prop_keys: BTreeSet<&String> = props.keys().collect();
    let def_keys: BTreeSet<&String> = def_obj.keys().collect();
    assert_eq!(
        prop_keys, def_keys,
        "config_schema key drift for {expected_section}"
    );
    for (k, v) in def_obj {
        if !v.is_null() {
            assert_eq!(
                props[k].get("default"),
                Some(v),
                "default drift for {expected_section}.{k}"
            );
        }
    }
}

#[test]
fn manifest_methods_config_parity_and_gemini_safe_schemas() {
    let plugin_methods = computer_plugin_methods();
    assert!(computer_host_methods().is_empty());
    for spec in &methods() {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_core_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &plugin_methods)
        .unwrap();

    let builder = plugin_builder();
    assert_eq!(
        specs_by_name(builder.method_specs().unwrap()),
        specs_by_name(plugin_methods.clone())
    );
    let by_name = specs_by_name(plugin_methods);
    for m in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_EVENT_HANDLE,
        RPC_METHODS_METHOD,
        METHOD_CONTEXT_COMPACT,
        METHOD_COMPUTER_SESSIONS,
        METHOD_COMPUTER_CONTROL,
        METHOD_COMPUTER_HOST_STOP,
        METHOD_COMPUTER_SETUP_PROBE,
    ] {
        assert!(by_name.contains_key(m), "missing method {m}");
    }

    // Parse plugin.toml strictly and verify external-only + default_enabled = false.
    let tmp = tempfile::tempdir().unwrap();
    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        tmp.path(),
        COMPUTER_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse packages/computer/plugin.toml");
    assert_eq!(spec.name, "computer");
    assert_eq!(spec.rpc_version, 1);
    assert_eq!(spec.handshake, Some(true));
    assert_eq!(spec.default_enabled, Some(false));
    assert_eq!(spec.cmd, vec!["impromptu-computer"]);
    assert_eq!(spec.contracts.get("computer_use"), Some(&1));
    assert_eq!(spec.groups.len(), 3);
    assert_eq!(spec.groups[0].name, GROUP_COMPUTER);
    assert_eq!(spec.groups[0].default_enabled, Some(false));
    assert_eq!(spec.groups[1].name, GROUP_COMPUTER_POLICY);
    assert_eq!(spec.groups[1].default_enabled, Some(false));
    assert_eq!(spec.groups[1].requires, vec![GROUP_COMPUTER.to_string()]);
    assert_eq!(spec.groups[2].name, GROUP_COMPUTER_HOST);
    assert_eq!(spec.groups[2].default_enabled, Some(false));
    assert_eq!(
        spec.groups[2].requires,
        vec![GROUP_COMPUTER.to_string(), GROUP_COMPUTER_POLICY.to_string()]
    );
    assert_eq!(
        spec.groups[2].tools,
        vec![TOOL_COMPUTER_HOST_OPEN.to_string()]
    );
    assert!(!impromptu_core::plugin::manifest::is_spec_enabled_in_config(
        &spec, None, None, None
    ));
    let setup = spec.setup.as_ref().expect("computer [setup] declared");
    assert!(!setup.require_any_binary);
    assert!(setup
        .requires_binaries
        .iter()
        .all(|b| b.optional && b.any_of.is_none()));
    let setup_auth = setup.auth.as_ref().expect("computer [setup.auth] declared");
    assert_eq!(
        setup_auth.probe_rpc.as_deref(),
        Some(METHOD_COMPUTER_SETUP_PROBE)
    );
    assert_eq!(setup_auth.ok_json_path.as_deref(), Some("ready"));

    let raw_toml: Value = parse_toml_str(COMPUTER_PLUGIN_TOML).unwrap();
    assert_eq!(raw_toml["distribution"], json!("external-only"));
    assert_eq!(raw_toml["default_enabled"], json!(false));

    // Config schema 1:1 parity with Rust defaults and serde_json("{}").
    assert_eq!(
        serde_json::from_str::<ComputerConfig>("{}").unwrap(),
        ComputerConfig::default()
    );
    assert_eq!(
        serde_json::from_str::<ComputerPolicyConfig>("{}").unwrap(),
        ComputerPolicyConfig::default()
    );
    assert_eq!(
        serde_json::from_str::<ComputerHostConfig>("{}").unwrap(),
        ComputerHostConfig::default()
    );
    assert_config_schema_matches(
        spec.groups[0].config_schema.as_ref().unwrap(),
        &serde_json::to_value(ComputerConfig::default()).unwrap(),
        "plugins.computer",
    );
    assert_config_schema_matches(
        spec.groups[1].config_schema.as_ref().unwrap(),
        &serde_json::to_value(ComputerPolicyConfig::default()).unwrap(),
        "plugins.computer_policy",
    );
    assert_config_schema_matches(
        spec.groups[2].config_schema.as_ref().unwrap(),
        &serde_json::to_value(ComputerHostConfig::default()).unwrap(),
        "plugins.computer_host",
    );
    let _ = schemars::schema_for!(ComputerConfig);
    let _ = schemars::schema_for!(ComputerPolicyConfig);
    let _ = schemars::schema_for!(ComputerHostConfig);

    // Every runtime and manifest tool schema matches and is Gemini/OpenAPI 3.0 safe.
    let runtime_tools = builder.tool_decls();
    let rt_names: BTreeSet<&str> = runtime_tools.iter().map(|t| t.name.as_str()).collect();
    let expected_names: BTreeSet<&str> = ALL_TOOL_NAMES.iter().copied().collect();
    let manifest_names: BTreeSet<&str> = spec.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(rt_names, expected_names);
    assert_eq!(manifest_names, expected_names);
    let host_open = runtime_tools
        .iter()
        .find(|t| t.name == TOOL_COMPUTER_HOST_OPEN)
        .unwrap();
    assert_eq!(host_open.door.as_deref(), Some("one_way"));

    for rt in &runtime_tools {
        let hits = find_forbidden_schema_keywords(&rt.parameters);
        assert!(
            hits.is_empty(),
            "runtime tool '{}' has forbidden schema keywords: {hits:?}\n{}",
            rt.name,
            rt.parameters
        );
        let mt = spec.tools.iter().find(|t| t.name == rt.name).unwrap();
        assert_eq!(rt.door, mt.door, "door drift for {}", rt.name);
        let mhits = find_forbidden_schema_keywords(&mt.parameters);
        assert!(
            mhits.is_empty(),
            "manifest tool '{}' has forbidden schema keywords: {mhits:?}",
            mt.name
        );
        let rt_props: BTreeSet<&String> = rt.parameters["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        let mt_props: BTreeSet<&String> = mt.parameters["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(rt_props, mt_props, "property drift for {}", rt.name);
    }
}

#[tokio::test]
async fn duplex_rpc_tools_inline_parts_hot_reload_control_and_shutdown() {
    let factory = Arc::new(FakeBackendFactory::default());
    let (cli_io, srv_io) = tokio::io::duplex(256 * 1024);
    let (srv_r, srv_w) = tokio::io::split(srv_io);
    let (cli_r, cli_w) = tokio::io::split(cli_io);
    let fac_c = Arc::clone(&factory);
    let srv = tokio::spawn(async move {
        run_plugin_io_with_factory(srv_r, srv_w, &BTreeMap::new(), fac_c, None).await
    });
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(cli_r),
        cli_w,
        RpcRegistry::default(),
    );

    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-1",
                "host": { "principal": "agent:worker-1" },
                "group_configs": {
                    "computer": { "enabled": true, "config": { "viewport_width": 640, "viewport_height": 480 } },
                    "computer_policy": { "enabled": true, "config": { "allow_hosts": ["127.0.0.1:4200"] } }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello["name"], json!("computer"));
    assert_eq!(hello["tools"].as_array().unwrap().len(), 6);
    assert_eq!(hello["events"].as_array().unwrap().len(), 3);

    // Open session, navigate to allowlisted host, capture inline PNG screenshot.
    let open_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({
                "name": "computer_session",
                "args": { "action": "open", "url": "http://127.0.0.1:4200/home" },
                "turn": 1
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let open_v: Value = serde_json::from_str(open_res.text.as_deref().unwrap()).unwrap();
    let sid = open_v["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(open_v["untrusted"], true);
    assert_eq!(
        open_res.state_patch.get("computer.taint_pending"),
        Some(&Some(json!(true)))
    );

    let shot: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({
                "name": "computer_screenshot",
                "args": { "session_id": sid },
                "turn": 1
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(shot.parts.len(), 1);
    let shot_part: Part = serde_json::from_value(shot.parts[0].clone()).unwrap();
    assert!(matches!(
        &shot_part,
        Part::InlineData { mime_type, data_base64 } if mime_type == "image/png" && !data_base64.is_empty()
    ));

    // Snapshot is wrapped in nonced untrusted-content delimiters.
    let snap: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({ "name": "computer_snapshot", "args": { "session_id": sid }, "turn": 1 }),
            None,
            None,
        )
        .await
        .unwrap();
    let snap_text = snap.text.unwrap();
    assert!(snap_text.contains("<untrusted_computer nonce=\""));
    assert!(snap_text.contains("@e1 button"));

    // Blocking tool.call rejects file:// and unapproved host with Forbidden.
    let file_err = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "tool.call",
                "turn": 1,
                "payload": {
                    "id": "t1",
                    "name": "computer_navigate",
                    "args": { "action": "goto", "url": "file:///etc/passwd" }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(file_err.code, RpcErrorCode::Forbidden.code());
    assert!(file_err.message.starts_with(POLICY_BLOCKED_PREFIX));

    let net_err = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "tool.call",
                "turn": 1,
                "payload": {
                    "id": "t2",
                    "name": "computer_navigate",
                    "args": { "action": "goto", "url": "https://unapproved.example/" }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(net_err.code, RpcErrorCode::Forbidden.code());
    assert!(net_err.message.starts_with(NETWORK_BLOCKED_PREFIX));

    // Hot config/reload propagates allow_downloads to live backend.
    let reloaded: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &json!({
                "group_configs": {
                    "computer": { "enabled": true, "config": {} },
                    "computer_policy": { "enabled": true, "config": { "allow_hosts": ["127.0.0.1:4200"], "allow_downloads": true } }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(reloaded.ok);
    assert_eq!(
        factory.all()[0].state.lock().unwrap().downloads_allowed,
        vec![true]
    );

    // Control RPC: takeover blocks agent resume (Forbidden), allows human resume.
    let _: Value = peer
        .call(
            METHOD_COMPUTER_CONTROL,
            json!({ "session_id": sid, "action": "takeover", "reason": "2FA", "actor": "human:owner" }),
            None,
            None,
        )
        .await
        .unwrap();
    let bad_resume = peer
        .call(
            METHOD_COMPUTER_CONTROL,
            json!({ "session_id": sid, "action": "resume", "actor": "agent:worker-1" }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_resume.code, RpcErrorCode::Forbidden.code());
    let resumed: Value = peer
        .call(
            METHOD_COMPUTER_CONTROL,
            json!({ "session_id": sid, "action": "resume", "actor": "human:owner" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(resumed["state"], json!("active"));

    let listed: Value = peer
        .call(METHOD_COMPUTER_SESSIONS, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 1);

    // Disabling computer_policy without allow_without_policy fails closed with
    // E_POLICY_DISABLED on active ops while keeping list/status/close available.
    let _: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &json!({
                "group_configs": {
                    "computer": { "enabled": true, "config": {} },
                    "computer_policy": { "enabled": false, "config": {} }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let pol_off_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "computer_screenshot", "args": { "session_id": sid }, "turn": 2 }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(pol_off_err.message.contains("E_POLICY_DISABLED"), "{}", pol_off_err.message);
    let _: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({ "name": "computer_session", "args": { "action": "list" }, "turn": 2 }),
            None,
            None,
        )
        .await
        .unwrap();

    // plugin/shutdown closes all open sessions cleanly.
    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), srv)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(factory.all()[0].is_closed());
}

#[tokio::test]
async fn standalone_oop_binary_exec_plugins_taint_and_rolling_pruning() {
    let bin = find_oop_bin();
    let tmp = tempfile::tempdir().unwrap();

    // Quick --build-info smoke check.
    let info = tokio::process::Command::new(&bin)
        .arg("--build-info")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .unwrap();
    assert!(info.status.success());

    // Spawn the real compiled binary over stdio NDJSON `core::rpc` so
    // `StateView::Meta` -> `compact: true` -> `context/compact` runs end-to-end.
    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        tmp.path(),
        COMPUTER_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            enabled: Some(true),
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(spec.name, PLUGIN_NAME);

    let mut child = tokio::process::Command::new(&bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::default(),
    );
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "oop-test",
                "host": { "state_dir": tmp.path().to_string_lossy() },
                "group_configs": {
                    GROUP_COMPUTER: { "enabled": true, "config": {} },
                    GROUP_COMPUTER_POLICY: {
                        "enabled": true,
                        "config": { "keep_last_screenshots": 3 }
                    }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello["name"], json!(PLUGIN_NAME));

    // Seed a user-uploaded image that must survive all pruning passes.
    let mut user = Message::user("watch");
    user.parts.push(Part::InlineData {
        mime_type: "image/png".into(),
        data_base64: B64.encode(b"keep-user-img"),
    });
    let mut msgs = vec![user];
    let mut tainted = false;

    // Simulate a 6-step capture loop through real OOP `tool.done` + `step.start`
    // (`StateView::Meta`) -> `context/compact` escalation.
    for step in 1..=6u64 {
        let id = format!("call-{step}");
        let call = ToolCall {
            id: id.clone(),
            name: "computer_screenshot".into(),
            args: json!({}),
            signature: None,
        };
        let result = ToolResult {
            id: id.clone(),
            name: "computer_screenshot".into(),
            output: Ok(json!({
                "frame_id": format!("cs-1:f{step}"),
                "sha256": format!("{step:064x}"),
                "untrusted": true,
            })
            .to_string()),
            parts: vec![Part::InlineData {
                mime_type: "image/png".into(),
                data_base64: B64.encode(format!("oop-frame-{step}")),
            }],
        };
        msgs.push(Message {
            role: "model".into(),
            calls: vec![call.clone()],
            ..Default::default()
        });
        msgs.push(Message {
            role: "tool".into(),
            results: vec![result.clone()],
            ..Default::default()
        });

        let done_res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "tool.done".into(),
                    turn: 1,
                    payload: json!({
                        "turn": 1,
                        "step": step,
                        "ok": true,
                        "call": call,
                        "result": result,
                    }),
                    state: None,
                    state_meta: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        if done_res
            .patch
            .as_ref()
            .and_then(|p| p.get("tainted"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            tainted = true;
        }
        assert!(tainted, "turn must be tainted after step {step}");

        let meta_state = json!({
            "turns": 1,
            "shutting_down": false,
            "plugin_state": {},
        });
        let step_res: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "step.start".into(),
                    turn: 1,
                    payload: json!({ "turn": 1, "step": step + 1 }),
                    state: Some(meta_state.clone()),
                    state_meta: Some(StateMeta {
                        turns: 1,
                        step: step + 1,
                        message_count: msgs.len(),
                        ..Default::default()
                    }),
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            step_res.compact,
            step > 3,
            "step {step} must escalate via compact=true iff frames > 3"
        );
        if step_res.compact {
            let compacted: CompactResult = peer
                .call_typed(
                    METHOD_CONTEXT_COMPACT,
                    &CompactParams {
                        messages: msgs.clone(),
                        kind: Some("step.start".into()),
                        payload: Some(json!({ "turn": 1, "step": step + 1 })),
                        state: Some(meta_state),
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .await
                .unwrap();
            let patch = compacted
                .patch
                .expect("context/compact must always return patch: Some(...)");
            assert_eq!(patch.tainted, Some(true));
            if let Some(replaced) = patch.replace_messages {
                msgs = replaced;
            }
        }
        let remaining = count_computer_inline_frames(&msgs);
        assert_eq!(
            remaining,
            (step as usize).min(3),
            "after step {step}, expected <= 3 inline computer frames"
        );
    }

    let final_msgs = msgs;
    assert_eq!(final_msgs.len(), 13);
    assert!(matches!(final_msgs[0].parts[0], Part::InlineData { .. }));
    for step in 1..=3usize {
        assert!(matches!(
            final_msgs[step * 2].results[0].parts[0],
            Part::Text { .. }
        ));
    }
    for step in 4..=6usize {
        match &final_msgs[step * 2].results[0].parts[0] {
            Part::InlineData { data_base64, .. } => {
                assert_eq!(
                    B64.decode(data_base64).unwrap(),
                    format!("oop-frame-{step}").as_bytes()
                );
            }
            other => panic!("expected inline frame {step}, got {other:?}"),
        }
    }

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        json!({"reason": "rpc_contract_test done"}),
    )
    .await
    .unwrap();
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .expect("OOP binary exited promptly on plugin/shutdown")
        .unwrap();
    assert!(status.success(), "unexpected exit status: {status}");
}
