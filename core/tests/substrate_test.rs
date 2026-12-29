use impromptu_core::child::{
    is_die_with_parent_enabled, parent_pid, run_command_pgid, ChildProcessGroup, CommandRunOutcome,
};
use impromptu_core::contracts::{
    annotate_contract, detect_undeclared_emits_in_callback, ContextContractExt, EntityScope,
    FuncContractExt, PluginContractMeta, PluginGroupKind,
};
use impromptu_core::plugin::{
    format_build_info_json, validate_rpc_version, DefaultRuntimeBridge, RuntimeBridge,
    CORE_PLUGIN_RPC_VERSION,
};
use impromptu_core::redact::{
    is_sensitive_env_var, is_sensitive_key_name, redact_json, redact_secrets, should_scrub_env_var,
    REDACTED,
};
use impromptu_core::rpc::{
    check_schema_compatible, contract_method_spec, validate_json_schema, MethodSpec, SchemaDir,
    RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use impromptu_core::watch::{ConfigWatch, WatchEvent};
use impromptu_core::{Context, Func};
use serde_json::json;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[test]
fn env_scrub_removes_secrets_and_honors_passthrough() {
    assert!(is_sensitive_env_var("OPENAI_API_KEY"));
    assert!(is_sensitive_env_var("MY_SERVICE_TOKEN"));
    assert!(!is_sensitive_env_var("HOME"));

    let pass = vec!["OPENAI_*".to_string(), "CUSTOM_TOKEN".to_string()];
    assert!(!should_scrub_env_var("OPENAI_API_KEY", &pass));
    assert!(!should_scrub_env_var("CUSTOM_TOKEN", &pass));
    assert!(should_scrub_env_var("ANTHROPIC_API_KEY", &pass));
    // Non-passthrough store tokens are always scrubbed.
    assert!(should_scrub_env_var(
        "IMP_STORE_ADMIN_TOKEN",
        &["IMP_STORE_*".to_string()]
    ));
    assert!(should_scrub_env_var("IMP_STORE_AUTH_TOKEN", &["*".to_string()]));
}

#[test]
fn die_with_parent_and_parent_pid_helpers() {
    #[cfg(unix)]
    assert!(parent_pid() > 0);
    // Env check is deterministic when unset or set to "0"/"1".
    let _ = is_die_with_parent_enabled();
}

#[test]
fn child_process_group_drop_kills_process() {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "sleep 30"]);
    let group = ChildProcessGroup::spawn(cmd, true).expect("spawn sleep");
    let pid = group.id();
    assert!(pid > 0);
    drop(group);
    let mut exited = false;
    for _ in 0..40 {
        #[cfg(unix)]
        if nix_dead(pid) {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(exited, "ChildProcessGroup drop should terminate pid {pid}");
}

#[cfg(unix)]
fn nix_dead(pid: u32) -> bool {
    !impromptu_core::child::is_pid_alive(pid as i32)
}

#[tokio::test]
async fn run_command_pgid_handles_exit_timeout_and_cancel() {
    let mut ok_cmd = Command::new("sh");
    ok_cmd.args(["-c", "cat"]);
    match run_command_pgid(ok_cmd, Some(b"hello-core"), Duration::from_secs(2), None)
        .await
        .expect("ok run")
    {
        CommandRunOutcome::Exited { code, stdout, stderr } => {
            assert_eq!(code, 0);
            assert_eq!(stdout, b"hello-core");
            assert!(stderr.is_empty());
        }
        _ => panic!("expected Exited"),
    }

    let mut slow_cmd = Command::new("sh");
    slow_cmd.args(["-c", "sleep 30"]);
    assert!(matches!(
        run_command_pgid(slow_cmd, None, Duration::from_millis(80), None)
            .await
            .expect("timeout run"),
        CommandRunOutcome::TimedOut
    ));

    let cancel = CancellationToken::new();
    let tok = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        tok.cancel();
    });
    let mut cancel_cmd = Command::new("sh");
    cancel_cmd.args(["-c", "sleep 30"]);
    assert!(matches!(
        run_command_pgid(cancel_cmd, None, Duration::from_secs(5), Some(&cancel))
            .await
            .expect("cancel run"),
        CommandRunOutcome::Cancelled
    ));
}

#[test]
fn redact_helpers_scrub_secrets_and_json() {
    let raw = "Authorization: Bearer super_secret_token_12345";
    let cleaned = redact_secrets(raw);
    assert!(cleaned.contains(REDACTED));
    assert!(!cleaned.contains("super_secret_token_12345"));
    assert!(is_sensitive_key_name("api_key"));
    let v = redact_json(&json!({"api_key": "sk-1234567890abcdef", "safe": "ok"}));
    assert_eq!(v["api_key"], REDACTED);
    assert_eq!(v["safe"], "ok");
}

#[test]
fn config_watch_reloads_and_retains_last_good_on_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cfg.txt");
    std::fs::write(&path, "ok1").expect("write");
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let ev_cb = events.clone();
    let watch = ConfigWatch::from_file(path.clone(), "init".to_string(), |p| {
        let s = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
        if s.starts_with("bad") {
            return Err("parse error".into());
        }
        Ok(s)
    })
    .with_debounce(Duration::ZERO)
    .with_on_event(move |ev| match ev {
        WatchEvent::Reloaded(v) => ev_cb.lock().unwrap().push(format!("reloaded:{v}")),
        WatchEvent::Error(e) => ev_cb.lock().unwrap().push(format!("error:{e}")),
        WatchEvent::Missing => ev_cb.lock().unwrap().push("missing".into()),
    });

    assert_eq!(watch.get().as_str(), "ok1");
    std::thread::sleep(Duration::from_millis(15));
    std::fs::write(&path, "bad-data").expect("write bad");
    assert_eq!(watch.refresh_now().as_str(), "ok1");
    std::thread::sleep(Duration::from_millis(15));
    std::fs::write(&path, "ok2").expect("write ok2");
    assert_eq!(watch.refresh_now().as_str(), "ok2");
    let seen = events.lock().unwrap().clone();
    assert!(seen.iter().any(|s| s == "error:parse error"));
    assert!(seen.iter().any(|s| s == "reloaded:ok2"));
}

#[test]
fn rpc_schema_and_contract_helpers_work_without_domain_types() {
    let methods_spec = contract_method_spec(RPC_METHODS_METHOD).expect("rpc/methods");
    assert!(!methods_spec.is_notify());
    let cancel_spec = contract_method_spec(RPC_CANCEL_METHOD).expect("rpc/cancel");
    assert!(cancel_spec.is_notify());

    let spec = MethodSpec::rpc::<serde_json::Value, serde_json::Value>("demo/ping");
    assert!(spec.validate().is_ok());
    assert!(validate_json_schema(&json!({"type": "object", "required": ["x"]}), &json!({"x": 1})).is_ok());
    assert!(validate_json_schema(&json!({"type": "object", "required": ["x"]}), &json!({})).is_err());
    assert!(check_schema_compatible(
        "root",
        &json!({"type": "object", "required": ["a"]}),
        &json!({"type": "object", "required": ["a", "b"]}),
        SchemaDir::Input,
    )
    .is_err());
}

#[test]
fn contracts_and_plugin_substrate_work_in_core() {
    let mut ctx = Context::new();
    ctx.declare_plugin_contract(
        PluginContractMeta::new("demo", EntityScope::Agent)
            .kind(PluginGroupKind::Capability)
            .emits(&["demo.ok"]),
    );
    let func = annotate_contract(
        Func::on("demo.run", ["demo.go"], |_, _| async { Ok(Default::default()) }),
        "demo handler",
        &["demo.ok"],
        &[],
        &[],
        &[],
    )
    .with_meta_field("plugin", json!("demo"))
    .with_meta_field("tool_schema", json!({"name": "demo.run"}));
    assert!(func.func_contract(EntityScope::Agent).is_tool);
    ctx.func(func);

    let warnings = detect_undeclared_emits_in_callback(
        &ctx,
        &json!({
            "input": {"name": "demo.run", "event": {"kind": "demo.go"}},
            "output": {"Ok": {"emit": [{"kind": "demo.surprise"}]}}
        }),
    );
    assert_eq!(warnings.len(), 1);

    assert!(validate_rpc_version("demo", CORE_PLUGIN_RPC_VERSION).is_ok());
    assert!(validate_rpc_version("demo", 99).is_err());
    let bridge = DefaultRuntimeBridge;
    assert!(!bridge.is_subagent(&ctx));
    assert_eq!(bridge.spawn_id(&ctx), None);
    let info = format_build_info_json("imp", "0.4.0", Some("r123456"), Some("abc"), None);
    assert_eq!(info["build_rev"], "r123456");
}

#[test]
fn core_config_and_plugin_substrate_edge_cases() {
    use impromptu_core::config::{
        fold_lex_path, is_loopback_addr, is_loopback_host, try_load_config_section,
        write_file_atomic,
    };
    use impromptu_core::plugin::lifecycle::{
        ConfigReloadParams, GroupConfigEntry, PLUGIN_POLICY_KEYS, RESERVED_PLUGINS_TABLE_KEYS,
    };
    use impromptu_core::plugin::peer::parse_config_cli_arg;
    use impromptu_core::plugin::protocol::{
        resolve_tool_ui_renderer, CallbackMode, Capability, CapabilitySet,
    };
    use impromptu_core::plugin::validate::{
        is_reserved_core_table, is_safe_iframe_url, validate_plugin_name,
    };
    use std::collections::BTreeMap;
    use std::path::Path;

    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    write_file_atomic(&cfg, b"[turn]\nmax_steps = 7\n").unwrap();
    let turn: serde_json::Value = try_load_config_section(&cfg, "turn").unwrap();
    assert_eq!(turn["max_steps"], 7);
    let missing: serde_json::Value = try_load_config_section(&cfg, "absent").unwrap();
    assert!(missing.is_null());

    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    assert!(fold_lex_path(Path::new("../escape"), Some(&root)).is_err());
    assert!(fold_lex_path(Path::new("nested/ok.txt"), Some(&root)).is_ok());
    assert!(is_loopback_host("localhost"));
    assert!(is_loopback_addr("127.0.0.1:7700"));
    assert!(!is_loopback_host("example.com"));

    let caps = CapabilitySet::from_strings(["tools", "events.observe", "emit"]).unwrap();
    assert!(caps.allows(Capability::EventsEmit));
    assert_eq!(CallbackMode::Observe.required_capability(), Capability::EventsObserve);
    let mut map = BTreeMap::new();
    map.insert("a", "b");
    map.insert("b", "a");
    assert_eq!(resolve_tool_ui_renderer("x", Some("a"), |k| map.get(k).copied()), None);
    assert_eq!(
        resolve_tool_ui_renderer("mcp__srv__run_shell_command", None, |_| None).as_deref(),
        Some("bash")
    );

    assert!(PLUGIN_POLICY_KEYS.contains(&"cmd"));
    assert!(RESERVED_PLUGINS_TABLE_KEYS.contains(&"disabled"));
    let reload = ConfigReloadParams {
        config: json!({}),
        group_configs: BTreeMap::from([("g".into(), GroupConfigEntry::disabled())]),
    };
    assert!(!reload.group_enabled("g", true));
    assert!(reload.group_enabled("other", true));

    assert!(is_reserved_core_table("sqlite_master"));
    assert!(is_safe_iframe_url("https://example.com/a"));
    assert!(!is_safe_iframe_url("//evil.example"));
    assert!(validate_plugin_name("local").is_err());
    assert_eq!(validate_plugin_name("demo_1").unwrap(), "demo_1");

    assert_eq!(
        parse_config_cli_arg(["bin", "--config=/tmp/c.toml"].into_iter().map(String::from)),
        Some(Path::new("/tmp/c.toml").to_path_buf())
    );
    assert_eq!(
        parse_config_cli_arg(["bin", "--config", "/tmp/d.toml"].into_iter().map(String::from)),
        Some(Path::new("/tmp/d.toml").to_path_buf())
    );
}

#[test]
fn core_wire_types_door_emit_parts_and_results_round_trip() {
    use impromptu_core::plugin::lifecycle::{
        EventHandleResult, ToolCallResult,
    };
    use impromptu_core::plugin::protocol::{EmitMsg, ToolDecl};
    use impromptu_core::rpc::schema_for;
    use impromptu_core::Event;
    use std::collections::BTreeMap;

    // ToolDecl.door: omitted when None, accepts valid slugs, rejects invalid slugs,
    // and generates the draft-07 nullable enum schema matching DoorClass.
    let none_decl: ToolDecl = serde_json::from_value(json!({
        "name": "ping",
        "description": "d",
        "parameters": { "type": "object" },
    }))
    .unwrap();
    assert_eq!(none_decl.door, None);
    let none_json = serde_json::to_value(&none_decl).unwrap();
    assert!(none_json.get("door").is_none());

    for slug in ["read", "two_way", "one_way"] {
        let d: ToolDecl = serde_json::from_value(json!({
            "name": "ping",
            "description": "d",
            "parameters": { "type": "object" },
            "door": slug,
        }))
        .unwrap();
        assert_eq!(d.door.as_deref(), Some(slug));
        assert_eq!(serde_json::to_value(&d).unwrap()["door"], slug);
    }
    assert!(serde_json::from_value::<ToolDecl>(json!({
        "name": "ping",
        "description": "d",
        "parameters": { "type": "object" },
        "door": "bogus",
    }))
    .is_err());

    let schema = schema_for::<ToolDecl>();
    let door_schema = &schema["properties"]["door"];
    assert_eq!(
        door_schema,
        &json!({
            "anyOf": [
                { "type": "string", "enum": ["read", "two_way", "one_way"] },
                { "type": "null" }
            ]
        })
    );

    // EmitMsg.parts <-> Event lossless round-trip (empty meta collapses back to Null).
    let parts = vec![json!({"type": "image", "data": "abc"})];
    let msg = EmitMsg {
        kind: "media.ready".into(),
        payload: json!({"ok": true}),
        parts: parts.clone(),
        priority: 3,
        targets: vec![],
    };
    let ev = msg.clone().into_event().unwrap();
    assert_eq!(ev.meta["parts"], json!(parts));
    let round_tripped = EmitMsg::from(ev.clone());
    assert_eq!(round_tripped, msg);
    let plain_ev = Event::new("plain", json!({"x": 1}));
    assert_eq!(EmitMsg::from(plain_ev).parts, Vec::<serde_json::Value>::new());

    // EventHandleResult / ToolCallResult JSON round-trip.
    let ehr = EventHandleResult {
        next: Some(json!({"step": 2})),
        patch: Some(json!({"a": 1})),
        state: Some(json!({"s": "ok"})),
        state_patch: BTreeMap::from([("demo.k".into(), Some(json!(42))), ("demo.del".into(), None)]),
        emit: vec![msg],
        ..Default::default()
    };
    let ehr_rt: EventHandleResult =
        serde_json::from_value(serde_json::to_value(&ehr).unwrap()).unwrap();
    assert_eq!(ehr_rt, ehr);

    let tcr = ToolCallResult {
        text: Some("done".into()),
        parts,
        state_patch: BTreeMap::from([("demo.v".into(), Some(json!("hi")))]),
    };
    let tcr_rt: ToolCallResult =
        serde_json::from_value(serde_json::to_value(&tcr).unwrap()).unwrap();
    assert_eq!(tcr_rt, tcr);
}

#[tokio::test]
async fn core_plugin_builder_and_child_handle_end_to_end_inproc() {
    use impromptu_core::plugin::builder::{PluginBuilder, PluginEmitter};
    use impromptu_core::plugin::inproc::{register_builtin_plugin, BuiltinEntry};
    use impromptu_core::plugin::lifecycle::{
        ConfigReloadParams, ConfigReloadResult, EventHandleResult, StateGetParams,
        StateGetResult, ToolCallResult,
    };
    use impromptu_core::plugin::manifest::PluginSpec;
    use impromptu_core::plugin::protocol::{
        CallbackDecl, CallbackMode, Capability, CapabilitySet, EmitMsg, ToolDecl,
    };
    use impromptu_core::plugin::supervisor::{
        build_core_host_registry, register_core_event_emit, EmitInbox, PluginChildHandle,
    };
    use impromptu_core::rpc::{RpcErrorCode, RpcRegistry};
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    register_builtin_plugin(BuiltinEntry {
        name: "core_e2e_demo".into(),
        default_bins: vec!["core-e2e-demo".into()],
        manifest_toml: None,
        factory: Arc::new(|_launch, reader, writer| {
            Box::pin(async move {
                let mut builder = PluginBuilder::new("core_e2e_demo")
                    .version("0.1.0")
                    .tool_decl(ToolDecl {
                        name: "echo_state".into(),
                        description: "reads own/foreign state and emits multimodal event".into(),
                        parameters: json!({"type": "object"}),
                        door: Some("read".into()),
                        ..Default::default()
                    })
                    .callback(CallbackDecl {
                        pattern: "demo.tick".into(),
                        mode: CallbackMode::Blocking,
                        priority: 0,
                        timeout_ms: None,
                        ..Default::default()
                    });
                let slot = builder.slot().clone();
                let emitter = PluginEmitter(slot.clone());
                builder = builder
                    .on_tool_call(move |env, _cancel| {
                        let slot = slot.clone();
                        let emitter = emitter.clone();
                        async move {
                            let peer = slot.wait().await.expect("peer wired");
                            let own: StateGetResult = peer
                                .call_typed(
                                    "state/get",
                                    &StateGetParams { key: "core_e2e_demo.val".into() },
                                    Some(Duration::from_secs(2)),
                                    None,
                                )
                                .await?;
                            let foreign = peer
                                .call_typed::<_, StateGetResult>(
                                    "state/get",
                                    &StateGetParams { key: "other.secret".into() },
                                    Some(Duration::from_secs(2)),
                                    None,
                                )
                                .await;
                            assert_eq!(
                                foreign.unwrap_err().error_code(),
                                Some(RpcErrorCode::Forbidden)
                            );
                            emitter
                                .emit(EmitMsg {
                                    kind: "demo.emitted".into(),
                                    payload: json!({"from": env.name}),
                                    parts: vec![json!({"type": "text", "text": "part1"})],
                                    priority: 2,
                                    targets: vec![],
                                })
                                .await
                                .map_err(|e| {
                                    impromptu_core::rpc::RpcError::new(
                                        RpcErrorCode::InternalError,
                                        e,
                                    )
                                })?;
                            Ok(ToolCallResult {
                                text: Some(format!("{}", own.value.unwrap_or(json!(null)))),
                                parts: vec![],
                                state_patch: BTreeMap::new(),
                            })
                        }
                    })
                    .on_event_handle_with_trusted(|params, trusted| async move {
                        assert_eq!(trusted.get("caller"), Some(&json!("core-test")));
                        Ok(EventHandleResult {
                            state_patch: BTreeMap::from([(
                                "core_e2e_demo.last".into(),
                                Some(params.payload),
                            )]),
                            ..Default::default()
                        })
                    })
                    .on_config_reload(|params| async move {
                        Ok(ConfigReloadResult {
                            ok: true,
                            active_groups: params.group_configs.keys().cloned().collect(),
                            ..Default::default()
                        })
                    })
                    .rpc_stream_method("demo/stream", |p: serde_json::Value, sink, _cancel| async move {
                        sink.send(json!({"seq": 1, "n": p["n"]})).await?;
                        sink.send(json!({"seq": 2, "n": p["n"]})).await?;
                        Ok(json!({"done": true}))
                    });
                builder.serve_io(reader, writer).await
            })
        }),
    });

    let spec = PluginSpec {
        name: "core_e2e_demo".into(),
        cmd: vec!["core-e2e-demo".into()],
        allowed: CapabilitySet::from_strings(["tools", "events.blocking", "events.emit"]).unwrap(),
        emit_allow: vec!["demo.emitted".into()],
        ..Default::default()
    };
    assert!(spec.allowed.allows(Capability::EventsEmit));

    let inbox = EmitInbox::default();
    let inbox_reg = inbox.clone();
    let (handle, hello) = PluginChildHandle::spawn_with_registry(&spec, "test-agent", move |s, slot| {
        let mut reg: RpcRegistry = build_core_host_registry(s, None, slot, None)?;
        register_core_event_emit(&mut reg, s, inbox_reg, None)?;
        Ok(reg)
    })
    .await
    .unwrap();
    let hello = hello.expect("hello reply");
    assert_eq!(hello.name.as_deref(), Some("core_e2e_demo"));
    assert!(hello.methods.iter().any(|m| m.method == "tools/call"));

    let _guard = handle.enter_state(
        Some(Arc::new(|key| {
            Box::pin(async move {
                Ok(match key.as_str() {
                    "core_e2e_demo.val" => Some(json!(99)),
                    "other.secret" => Some(json!("nope")),
                    _ => None,
                })
            })
        })),
        false,
    );

    let tool_res = handle
        .request_tool_call("echo_state", json!({}), 1, Duration::from_secs(3), None)
        .await
        .unwrap();
    assert_eq!(tool_res.text.as_deref(), Some("99"));

    // Verify multimodal parts survived register_core_event_emit -> EmitInbox.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let emitted = loop {
        let drained = inbox.drain_pending();
        if let Some(ev) = drained.into_iter().find(|e| e.kind == "demo.emitted") {
            break ev;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for demo.emitted");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(emitted.meta["parts"], json!([{"type": "text", "text": "part1"}]));
    assert_eq!(emitted.priority, 2);

    // event/handle with trusted metadata passed through EventParams -> handler.
    let raw_ev: EventHandleResult = handle
        .request(
            "event/handle",
            &json!({"kind": "demo.tick", "turn": 2, "payload": {"v": 8}, "trusted": {"caller": "core-test"}}),
            Duration::from_secs(3),
            None,
        )
        .await
        .unwrap();
    assert_eq!(raw_ev.state_patch.get("core_e2e_demo.last"), Some(&Some(json!({"v": 8}))));

    // config/reload.
    let reload = handle
        .request_config_reload(
            ConfigReloadParams { config: json!({"note": "reloaded"}), group_configs: BTreeMap::new() },
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert!(reload.ok);

    // request_stream.
    let mut chunks = Vec::new();
    let stream_res: serde_json::Value = handle
        .request_stream(
            "demo/stream",
            &json!({"n": 5}),
            Duration::from_secs(3),
            None,
            |c: serde_json::Value| {
                chunks.push(c);
            },
        )
        .await
        .unwrap();
    assert_eq!(stream_res, json!({"done": true}));
    assert_eq!(chunks, vec![json!({"seq": 1, "n": 5}), json!({"seq": 2, "n": 5})]);

    handle.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "current_thread")]
async fn spawn_with_registry_does_not_block_current_thread_executor() {
    use impromptu_core::plugin::{build_core_host_registry, PluginChildHandle, PluginSpec};
    use std::io::{Read, Write};
    use std::os::unix::process::CommandExt;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ReleaseGuard(std::io::PipeWriter);
    impl Drop for ReleaseGuard {
        fn drop(&mut self) {
            let _ = self.0.write(b"1");
        }
    }

    // Hold the shared Linux `imp-child-spawner` thread inside a forked child's
    // pre-exec hook (simulating a slow cold-inode `execve`) and confirm that
    // `spawn_with_registry` yields so sibling tasks on a `current_thread`
    // runtime (such as an already-spawned plugin's `plugin/hello` RPC writer
    // and reader) still make progress instead of timing out.
    let (mut entered_rx, mut entered_tx) = std::io::pipe().expect("entered pipe");
    let (mut release_rx, release_tx) = std::io::pipe().expect("release pipe");
    let mut watchdog_tx = release_tx.try_clone().expect("clone release pipe");
    let release_guard = ReleaseGuard(release_tx);

    let blocker_done = Arc::new(AtomicBool::new(false));
    let blocker_done_bg = Arc::clone(&blocker_done);
    let blocker = std::thread::spawn(move || {
        let mut cmd = Command::new("/bin/true");
        // SAFETY: `PipeWriter::write` and `PipeReader::read` perform raw
        // async-signal-safe `write`/`read` syscalls on already-open O_CLOEXEC
        // pipe fds with a stack buffer, without allocating or taking locks.
        unsafe {
            cmd.pre_exec(move || {
                let _ = entered_tx.write(b"1");
                let mut buf = [0u8; 1];
                let _ = release_rx.read(&mut buf);
                Ok(())
            });
        }
        let res = ChildProcessGroup::spawn(cmd, true);
        blocker_done_bg.store(true, Ordering::Release);
        res
    });

    let mut byte = [0u8; 1];
    entered_rx.read_exact(&mut byte).expect("blocker entered pre_exec");

    // Start the watchdog only after `blocker` enters `pre_exec` so queueing
    // behind another test's `fork`/`execve` under heavy load cannot trip it.
    let (stop_wd_tx, stop_wd_rx) = std::sync::mpsc::channel::<()>();
    let watchdog_fired = Arc::new(AtomicBool::new(false));
    let watchdog_fired_bg = Arc::clone(&watchdog_fired);
    let watchdog = std::thread::spawn(move || {
        if stop_wd_rx.recv_timeout(Duration::from_secs(10)).is_err() {
            watchdog_fired_bg.store(true, Ordering::Release);
            let _ = watchdog_tx.write(b"1");
        }
    });

    let spec = PluginSpec {
        name: "blocked_sibling".into(),
        cmd: vec!["/bin/sh".into(), "-c".into(), "exec cat >/dev/null".into()],
        handshake: Some(false),
        ..Default::default()
    };
    let plugin_polled = Arc::new(AtomicBool::new(false));
    let plugin_polled_t = Arc::clone(&plugin_polled);
    let plugin_task = tokio::spawn(async move {
        plugin_polled_t.store(true, Ordering::Release);
        PluginChildHandle::spawn_with_registry(&spec, "test-agent", |s, slot| {
            build_core_host_registry(s, None, slot, None)
        })
        .await
    });

    // Queue a sibling task behind `plugin_task` on the single-threaded runtime.
    let sibling_ran_while_blocked = tokio::spawn({
        let blocker_done = Arc::clone(&blocker_done);
        let plugin_polled = Arc::clone(&plugin_polled);
        async move {
            while !plugin_polled.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
            !blocker_done.load(Ordering::Acquire)
        }
    })
    .await
    .expect("sibling task joined");

    let plugin_still_pending = !plugin_task.is_finished();
    let _ = stop_wd_tx.send(());
    drop(release_guard);
    let _ = watchdog.join();
    let _blocker_group = blocker.join().expect("blocker thread joined").expect("blocker spawned");

    assert!(
        !watchdog_fired.load(Ordering::Acquire),
        "spawn_with_registry blocked the current_thread executor until watchdog fired"
    );
    assert!(
        sibling_ran_while_blocked && plugin_still_pending,
        "sibling task must run on current_thread while spawn_with_registry awaits execve"
    );

    let (handle, hello) = plugin_task.await.expect("plugin task joined").expect("plugin spawned");
    assert!(hello.is_none());
    handle.shutdown().await;
}
