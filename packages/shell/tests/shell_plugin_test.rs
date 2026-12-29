//! Hermetic unit and integration tests for the non-native `shell` plugin (`plugin.toml` +
//! `impromptu-shell` NDJSON binary).

use impromptu_core::agent::{ToolCall, ToolResult};
use impromptu_core::pkg::runtime::parse_config_str;
use impromptu_core::plugin::{
    merge_scoped_plugin_config_stripping_enabled, parse_plugin_manifest_str,
    resolve_spec_group_configs, CallbackMode, Capability, ConfigReloadParams, ConfigReloadResult,
    EmitMsg, EventEnvelope, EventHandleResult, EventParams, HelloParams, HelloReply, OnTimeout,
    PluginSpec, ShutdownParams, StateGetParams, StateGetResult, ToolCallEnvelope, ToolCallResult,
    ToolDecl, ToolsListParams, ToolsListResult, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD,
    METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_STATE_GET, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::tool::{
    allows_tool_patterns, ContextToolExt, DoorClass, FuncToolExt, ToolAuthState, ToolAuthorizer,
    ToolInvocation,
};
use impromptu_core::{
    lock_or_recover, CancellationToken, Context, Event, EventQueue, Func, Output, RefFut, StateFn,
};
use impromptu_shell::{
    builtin_plugin_spec, find_shell_bin, find_shell_plugin_dir, find_shell_plugin_dir_in,
    run_stdio_plugin_with_io, LoopBreaker, Shell, RPC_VERSION,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;

struct ActiveStateGuard(Arc<Mutex<Option<StateFn>>>);

impl Drop for ActiveStateGuard {
    fn drop(&mut self) {
        *lock_or_recover(&self.0) = None;
    }
}

struct OopShellHarness {
    spec: PluginSpec,
    child: tokio::process::Child,
    peer: Arc<RpcPeer>,
    active_state: Arc<Mutex<Option<StateFn>>>,
    tools: Vec<ToolDecl>,
    has_background_source: bool,
}

impl OopShellHarness {
    async fn spawn(spec: PluginSpec) -> Result<Self, String> {
        let active_state: Arc<Mutex<Option<StateFn>>> = Arc::default();
        let mut reg = RpcRegistry::default();
        reg.register_notify(METHOD_EVENT_EMIT, |_msg: EmitMsg| async { Ok(()) })?;
        let state_slot = Arc::clone(&active_state);
        reg.register_rpc(METHOD_STATE_GET, move |req: StateGetParams| {
            let state_slot = Arc::clone(&state_slot);
            async move {
                let reader = lock_or_recover(&state_slot).clone();
                let value = match reader {
                    Some(get) => get(req.key)
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?,
                    None => None,
                };
                Ok(StateGetResult { value })
            }
        })?;

        let (prog, args) = spec.cmd.split_first().ok_or("empty plugin cmd")?;
        let mut cmd = tokio::process::Command::new(prog);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        if !spec.cwd.as_os_str().is_empty() {
            cmd.current_dir(&spec.cwd);
        }
        cmd.envs(&spec.env);
        let mut child = cmd.spawn().map_err(|e| format!("spawn {prog}: {e}"))?;
        let stdin = child.stdin.take().ok_or("missing child stdin")?;
        let stdout = child.stdout.take().ok_or("missing child stdout")?;
        let peer = Arc::new(RpcPeer::spawn(BufReader::new(stdout), stdin, reg));

        let hello: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: RPC_VERSION,
                    config: spec.config.clone(),
                    host: spec.host.clone(),
                    group_configs: spec.group_configs.clone(),
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .map_err(|e| e.message)?;
        let has_background_source = hello.has_background_source;
        let tools = if !hello.tools.is_empty() {
            hello.tools
        } else if spec.allowed.allows(Capability::Tools) {
            let listed: ToolsListResult = peer
                .call_typed(
                    METHOD_TOOLS_LIST,
                    &ToolsListParams::default(),
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .map_err(|e| e.message)?;
            listed.tools
        } else {
            Vec::new()
        };
        Ok(Self {
            spec,
            child,
            peer,
            active_state,
            tools,
            has_background_source,
        })
    }

    fn enter_state(slot: &Arc<Mutex<Option<StateFn>>>, state: Option<StateFn>) -> ActiveStateGuard {
        *lock_or_recover(slot) = state;
        ActiveStateGuard(Arc::clone(slot))
    }

    fn register(&self, ctx: &mut Context) {
        for decl in &self.tools {
            let peer = Arc::clone(&self.peer);
            let state_slot = Arc::clone(&self.active_state);
            let name = decl.name.clone();
            let door = DoorClass::from_slug(decl.effective_door_slug()).unwrap_or_default();
            let schema = json!({
                "name": decl.name,
                "description": decl.description,
                "parameters": decl.parameters,
            });
            ctx.tool(
                Func::tool_with_state(schema, move |inp, state| {
                    let peer = Arc::clone(&peer);
                    let state_slot = Arc::clone(&state_slot);
                    let name = name.clone();
                    async move {
                        let _guard = Self::enter_state(&state_slot, state);
                        let trusted = inp
                            .ctx()
                            .map(|c| (*c.trusted()).clone())
                            .unwrap_or_default();
                        let res: ToolCallResult = peer
                            .call_typed(
                                METHOD_TOOLS_CALL,
                                &ToolCallEnvelope {
                                    name,
                                    args: inp.event.payload,
                                    turn: inp.seq,
                                    trusted,
                                },
                                Some(Duration::from_secs(30)),
                                None,
                            )
                            .await
                            .map_err(|e| e.message)?;
                        let mut out = Output::text(res.text.unwrap_or_default());
                        out.state_patch = res.state_patch;
                        Ok(out)
                    }
                })
                .with_door(door),
            );
        }

        for cb in self
            .spec
            .callbacks
            .iter()
            .filter(|cb| cb.mode != CallbackMode::Observe)
        {
            let peer = Arc::clone(&self.peer);
            let state_slot = Arc::clone(&self.active_state);
            let pat = cb.pattern.clone();
            let on_timeout = cb.on_timeout;
            let fname = format!("oop.{}.on.{pat}", self.spec.name);
            ctx.func(
                Func::on(fname, [pat], move |inp, state| {
                    let peer = Arc::clone(&peer);
                    let state_slot = Arc::clone(&state_slot);
                    async move {
                        let _guard = Self::enter_state(&state_slot, state);
                        let trusted = inp
                            .ctx()
                            .map(|c| (*c.trusted()).clone())
                            .unwrap_or_default();
                        let params = EventParams {
                            kind: inp.event.kind,
                            turn: inp.seq,
                            payload: inp.event.payload,
                            state: None,
                            state_meta: None,
                        };
                        let res: EventHandleResult = match peer
                            .call_typed(
                                METHOD_EVENT_HANDLE,
                                &EventEnvelope::from_parts(&params, trusted),
                                Some(Duration::from_secs(5)),
                                None,
                            )
                            .await
                        {
                            Ok(r) => r,
                            Err(e)
                                if on_timeout == OnTimeout::FailOpen
                                    && e.code == RpcErrorCode::Timeout.code() =>
                            {
                                return Ok(Output::default());
                            }
                            Err(e) => return Err(e.message),
                        };
                        Ok(Output {
                            state_patch: res.state_patch,
                            emit: res
                                .emit
                                .into_iter()
                                .map(|m| Event::new(m.kind, m.payload).with_priority(m.priority))
                                .collect(),
                            ..Default::default()
                        })
                    }
                })
                .with_priority(cb.priority),
            );
        }
    }

    async fn reload_from_config(
        &self,
        cfg_path: &std::path::Path,
        timeout: Duration,
    ) -> Result<ConfigReloadResult, String> {
        let raw = std::fs::read_to_string(cfg_path).map_err(|e| e.to_string())?;
        let root_val = if raw.trim().is_empty() {
            json!({})
        } else {
            parse_config_str(Some("toml"), &raw)?
        };
        let file_root = root_val.as_object();
        let mut merged = file_root
            .and_then(|r| r.get(&self.spec.name))
            .cloned()
            .unwrap_or(Value::Null);
        merge_scoped_plugin_config_stripping_enabled(
            &mut merged,
            file_root,
            self.spec.effective_scope(),
            &self.spec.name,
            self.spec.host.role.as_deref(),
            None,
        );
        let group_configs = resolve_spec_group_configs(
            &self.spec,
            file_root,
            self.spec.host.role.as_deref(),
            None,
            &BTreeMap::new(),
        )?;
        self.peer
            .call_typed(
                METHOD_CONFIG_RELOAD,
                &ConfigReloadParams {
                    config: merged,
                    group_configs,
                },
                Some(timeout),
                None,
            )
            .await
            .map_err(|e| e.message)
    }

    async fn shutdown(mut self) {
        let _ = self
            .peer
            .notify(
                METHOD_PLUGIN_SHUTDOWN,
                serde_json::to_value(ShutdownParams::default()).unwrap(),
            )
            .await;
        let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

async fn invoke_checked_with_hooks(
    ctx: &mut Context,
    id: &str,
    name: &str,
    args: Value,
) -> Result<String, String> {
    if !ctx.has_state() {
        ctx.enable_memory_state();
    }
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let call = ToolCall {
        id: id.into(),
        name: name.into(),
        args: args.clone(),
        signature: None,
    };
    if let Err((_, reason)) = ctx
        .dispatch_event(Event::new("tool.call", json!(&call)), 0, &q, &stop)
        .await
    {
        return Err(reason);
    }
    let out = ctx
        .invoke_tools_checked(
            vec![ToolInvocation {
                id: id.into(),
                name: name.into(),
                args,
            }],
            0,
            &q,
            &stop,
        )
        .await
        .expect("not preempted")
        .remove(0)
        .output;
    let done_pl = json!({
        "ok": out.is_ok(),
        "call": call,
        "result": ToolResult {
            id: id.into(),
            name: name.into(),
            output: out.clone(),
            parts: Vec::new(),
        },
    });
    let _ = ctx
        .dispatch_event(Event::new("tool.done", done_pl), 0, &q, &stop)
        .await;
    while let Some(ev) = q.try_pop() {
        let _ = ctx.dispatch_event(ev, 0, &q, &stop).await;
    }
    out
}

async fn run_scripted_turn(
    ctx: &mut Context,
    steps: &[(&str, &str, Value)],
    end_text: &str,
) -> Result<(String, Vec<Result<String, String>>), String> {
    if !ctx.has_state() {
        ctx.enable_memory_state();
    }
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    ctx.dispatch_event(Event::new("turn.start", json!({})), 0, &q, &stop)
        .await
        .map_err(|(_, e)| e)?;
    let mut outputs = Vec::new();
    let mut abort_err: Option<String> = None;
    for (id, name, args) in steps {
        if let Err((_, reason)) = ctx
            .dispatch_event(Event::new("step.start", json!({})), 0, &q, &stop)
            .await
        {
            abort_err = Some(format!("step aborted: {reason}"));
            break;
        }
        outputs.push(invoke_checked_with_hooks(ctx, id, name, args.clone()).await);
    }
    if abort_err.is_none() {
        if let Err((_, reason)) = ctx
            .dispatch_event(Event::new("step.start", json!({})), 0, &q, &stop)
            .await
        {
            abort_err = Some(format!("step aborted: {reason}"));
        }
    }
    let done_pl = match &abort_err {
        Some(err) => json!({"error": err}),
        None => json!({}),
    };
    let _ = ctx
        .dispatch_event(Event::new("turn.done", done_pl), 0, &q, &stop)
        .await;
    match abort_err {
        Some(err) => Err(err),
        None => Ok((end_text.to_string(), outputs)),
    }
}

struct AllowGlobAuthorizer(Vec<String>);

impl ToolAuthorizer for AllowGlobAuthorizer {
    fn filter_tool_names(
        &self,
        _state: &ToolAuthState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        Some(
            doors
                .keys()
                .filter(|n| allows_tool_patterns(&self.0, n))
                .cloned()
                .collect(),
        )
    }

    fn check_call<'a>(
        &'a self,
        _state: &'a ToolAuthState,
        call: &'a ToolInvocation,
        _door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        let allowed = allows_tool_patterns(&self.0, &call.name);
        let name = call.name.clone();
        Box::pin(async move {
            if allowed {
                Ok(())
            } else {
                Err(format!("tool '{name}' blocked by allowlist policy"))
            }
        })
    }
}

#[tokio::test] // allow_core_test
async fn shell_plugin_toml_loads_and_executes_shell_over_ndjson() {
    let dir = find_shell_plugin_dir().expect("packages/shell/plugin.toml should exist");
    let bin = find_shell_bin().expect("impromptu-shell binary should exist");
    let raw_manifest = std::fs::read_to_string(dir.join("plugin.toml")).unwrap();
    let (mut spec, enabled) =
        parse_plugin_manifest_str("shell", &dir, &raw_manifest, None).unwrap();
    assert!(enabled, "shell plugin.toml spec should be enabled by default");
    spec.cmd = vec![bin.display().to_string()];

    let tmp = tempfile::tempdir().unwrap();
    for (k, v) in Shell::in_dir(tmp.path()).to_env() {
        spec.env.insert(k, v);
    }
    spec.allowed = impromptu_core::plugin::CapabilitySet::from_strings([
        "tools",
        "events.blocking",
        "events.emit",
    ])
    .unwrap();

    let oop = OopShellHarness::spawn(spec).await.unwrap();
    let mut ctx = Context::new();
    oop.register(&mut ctx);
    let (end, res) = run_scripted_turn(
        &mut ctx,
        &[("t1", "run_shell_command", json!({"command": "printf ok-sh"}))],
        "all-done",
    )
    .await
    .unwrap();
    assert_eq!(end, "all-done");
    assert_eq!(res.len(), 1);
    assert!(res[0].as_deref().unwrap().contains("ok-sh"));
    oop.shutdown().await;
}

#[tokio::test] // allow_core_test
async fn shell_plugin_loop_breaker_escalation_and_core_policy_over_ndjson() {
    let tmp = tempfile::tempdir().unwrap();
    let policy: Arc<dyn ToolAuthorizer> = Arc::new(AllowGlobAuthorizer(vec!["get_*".into()]));
    let lb = LoopBreaker::default()
        .max_streak(2)
        .emit_target("test://alerts")
        .agent_id("worker-ndjson");
    let spec = builtin_plugin_spec(&Shell::in_dir(tmp.path()), &lb, None, None)
        .expect("impromptu-shell binary should exist");
    let oop = OopShellHarness::spawn(spec).await.unwrap();

    let mut ctx1 = Context::new();
    ctx1.extensions.insert(policy);
    oop.register(&mut ctx1);
    let denied = invoke_checked_with_hooks(
        &mut ctx1,
        "c1",
        "run_shell_command",
        json!({"command": "echo hi"}),
    )
    .await;
    assert!(denied.unwrap_err().contains("blocked by"));
    oop.shutdown().await;

    let spec2 = builtin_plugin_spec(&Shell::default(), &lb, None, None).unwrap();
    let oop2 = OopShellHarness::spawn(spec2).await.unwrap();
    let seen_ev = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_cb = seen_ev.clone();
    let aborts = Arc::new(Mutex::new(Vec::<String>::new()));
    let aborts_cb = aborts.clone();
    let mut ctx2 = Context::new();
    oop2.register(&mut ctx2);
    ctx2.on("esc", ["loop_breaker.escalate"], move |inp, _| {
        let s = seen_cb.clone();
        async move {
            s.lock().unwrap().push(inp.event.payload);
            Ok(Output::default())
        }
    });
    ctx2.on("td", ["turn.done"], move |inp, _| {
        let a = aborts_cb.clone();
        async move {
            if let Some(err) = inp.event.payload["error"].as_str() {
                a.lock().unwrap().push(err.to_string());
            }
            Ok(Output::default())
        }
    });
    let spawn_err = run_scripted_turn(
        &mut ctx2,
        &[
            ("f", "run_shell_command", json!({"command": "exit 7"})),
            ("f", "run_shell_command", json!({"command": "exit 7"})),
        ],
        "unreachable",
    )
    .await
    .unwrap_err();
    assert!(
        spawn_err.contains("failed 2 consecutive times"),
        "{spawn_err}"
    );
    {
        let ab = aborts.lock().unwrap();
        assert_eq!(ab.len(), 1);
        assert!(ab[0].contains("failed 2 consecutive times"), "{ab:?}");
        let evs = seen_ev.lock().unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0]["target"], "test://alerts");
        assert_eq!(evs[0]["agent"], "worker-ndjson");
    }
    oop2.shutdown().await;
}

#[tokio::test] // allow_core_test
async fn shell_ndjson_hello_register_and_shutdown_in_memory() {
    let (in_tx, in_rx) = tokio::io::duplex(4096);
    let (out_tx, out_rx) = tokio::io::duplex(4096);
    let server = tokio::spawn(async move { run_stdio_plugin_with_io(None, in_rx, out_tx).await });

    let peer = RpcPeer::spawn(BufReader::new(out_rx), in_tx, RpcRegistry::new());
    let reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: Vec::new(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reg.name.as_deref(), Some("shell"));

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "test".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    server.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn shell_plugin_honors_imp_shell_timeout_secs() {
    let mut spec = builtin_plugin_spec(&Shell::default(), &LoopBreaker::default(), None, None)
        .expect("impromptu-shell binary should exist");
    spec.env.insert("IMP_SHELL_TIMEOUT_SECS".into(), "1".into());
    let oop = OopShellHarness::spawn(spec).await.unwrap();
    let mut ctx = Context::new();
    oop.register(&mut ctx);
    let out = invoke_checked_with_hooks(
        &mut ctx,
        "t1",
        "run_shell_command",
        json!({"command": "sleep 3"}),
    )
    .await
    .unwrap();
    assert!(
        out.contains("timed out after 1s"),
        "expected 1s timeout, got: {out}"
    );
    oop.shutdown().await;
}

#[tokio::test] // allow_core_test
async fn shell_plugin_subagent_skips_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("source_ran");
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[[sources]]\nkind = \"sub_src\"\nstream = \"touch {}\"\n",
            marker.display()
        ),
    )
    .unwrap();
    let mut spec = builtin_plugin_spec(
        &Shell::default(),
        &LoopBreaker::default(),
        Some(&cfg),
        None,
    )
    .expect("impromptu-shell binary should exist");
    spec.env.insert("IMP_SHELL_SUBAGENT".into(), "1".into());
    let oop = OopShellHarness::spawn(spec).await.unwrap();
    assert!(
        !oop.has_background_source,
        "subagent must not report background sources"
    );
    let mut ctx = Context::new();
    oop.register(&mut ctx);
    let (end, _) = run_scripted_turn(&mut ctx, &[], "done").await.unwrap();
    assert_eq!(end, "done");
    oop.shutdown().await;
    assert!(!marker.exists(), "subagent must not spawn [[sources]]");
}

#[test]
fn shell_builtin_plugin_spec_ignores_unrelated_cwd_plugin_toml_and_sets_emit_allow() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("plugin.toml"),
        "name = \"other\"\nversion = \"0.1.0\"\ncmd = [\"other\"]\nemits = [\"other.ev\"]\n",
    )
    .unwrap();
    if let Some(found) = find_shell_plugin_dir_in(None, Some(tmp.path())) {
        assert_ne!(
            found,
            tmp.path(),
            "must not match unrelated bare cwd/plugin.toml"
        );
        assert!(found.join("plugin.toml").is_file());
    }
    let spec = builtin_plugin_spec(&Shell::default(), &LoopBreaker::default(), None, None)
        .expect("impromptu-shell binary should exist");
    assert_eq!(spec.emit_allow, vec!["loop_breaker.escalate".to_string()]);
    assert_ne!(spec.root_dir.as_os_str(), ".");
}

#[tokio::test]
async fn shell_plugin_exposes_dry_run_tool_and_enforces_workspace_jail_over_ndjson() {
    use impromptu_shell::{DryRunRefusal, SandboxConfig};

    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("cfg.toml");
    std::fs::write(&cfg, "[tools]\nworkspace_jail = true\n").unwrap();

    let jailed = Shell::in_dir(tmp.path())
        .with_workspace_jail(true)
        .with_sandbox(SandboxConfig {
            max_open_files: Some(256),
            ..Default::default()
        });
    let spec = builtin_plugin_spec(&jailed, &LoopBreaker::default(), Some(&cfg), None)
        .expect("impromptu-shell binary should exist");
    let oop = OopShellHarness::spawn(spec).await.unwrap();
    let mut ctx = Context::new();
    oop.register(&mut ctx);
    let (end, res) = run_scripted_turn(
        &mut ctx,
        &[
            (
                "c1",
                "shell_dry_run",
                json!({"command": "cat ../../../etc/passwd"}),
            ),
            (
                "c2",
                "run_shell_command",
                json!({"command": "cat ../../../etc/passwd"}),
            ),
        ],
        "done",
    )
    .await
    .unwrap();
    assert_eq!(end, "done");

    let dry_text = res[0].as_deref().expect("shell_dry_run ok");
    let refusal: DryRunRefusal = serde_json::from_str(dry_text).expect("DryRunRefusal JSON");
    assert!(refusal.refused);
    assert!(refusal.checks.contains(&"workspace_jail".to_string()));

    let err_msg = res[1]
        .as_ref()
        .expect_err("run_shell_command must refuse traversal");
    assert!(
        err_msg.contains("workspace jail violation"),
        "err={err_msg}"
    );
    oop.shutdown().await;
}

#[tokio::test]
async fn oop_shell_multi_group_toggles_safe_shell_sandbox_prefixes_and_loop_breaker_live() {
    use impromptu_shell::{probe_sandbox_capabilities, DryRunRefusal, SandboxConfig};

    async fn call(ctx: &mut Context, name: &str, args: Value) -> Result<String, String> {
        invoke_checked_with_hooks(ctx, "c", name, args).await
    }

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join(".env"), "SHELL_OOP_SECRET=42\n").unwrap();
    std::fs::write(tmp.path().join("outside.txt"), "shell-outside-ok\n").unwrap();

    let cfg = tmp.path().join("config.toml");
    std::fs::write(&cfg, "[plugins.safe_shell]\ndeny_prefixes = [\"rm\"]\n").unwrap();

    let has_prlimit = probe_sandbox_capabilities().prlimit_ok;
    let mut shell = Shell::in_dir(&ws).with_workspace_jail(true);
    if has_prlimit {
        shell = shell.with_sandbox(SandboxConfig {
            network_namespace: false,
            max_open_files: Some(128),
            strict: true,
            ..Default::default()
        });
    }
    let lb = LoopBreaker::default().max_streak(2);
    let mut spec = impromptu_shell::builtin_plugin_spec(&shell, &lb, Some(&cfg), None)
        .expect("impromptu-shell spec");
    spec.cwd = ws.clone();
    let oop = OopShellHarness::spawn(spec).await.expect("prepare shell");
    let mut ctx = Context::new();
    ctx.enable_memory_state();
    oop.register(&mut ctx);

    // 1. Default-on SafeShell: blocks creds, workspace-jail escape, deny_prefixes, and enforces ShellSandbox.
    assert!(call(&mut ctx, "run_shell_command", json!({"command": "cat .env"})).await.is_err());
    assert!(
        call(&mut ctx, "run_shell_command", json!({"command": "cat ../outside.txt"}))
            .await
            .is_err()
    );
    let deny_err = call(&mut ctx, "run_shell_command", json!({"command": "rm -f nope.txt"}))
        .await
        .unwrap_err();
    assert!(deny_err.contains("deny_prefixes"), "got: {deny_err}");
    if has_prlimit {
        let ulim = call(&mut ctx, "run_shell_command", json!({"command": "ulimit -n"}))
            .await
            .expect("ulimit under sandbox");
        assert!(ulim.contains("128"), "expected sandboxed RLIMIT_NOFILE=128, got: {ulim}");
    }

    // 2. Live config/reload with `safe_shell = false` drops kill/cred/jail/prefix checks AND ShellSandbox wrapper.
    std::fs::write(
        &cfg,
        "[plugins.safe_shell]\nenabled = false\n[plugins.loop_breaker]\nenabled = false\n",
    )
    .unwrap();
    let rep = oop
        .reload_from_config(&cfg, Duration::from_secs(5))
        .await
        .expect("reload safe_shell=false");
    assert_eq!(rep.active_groups, vec!["shell"]);

    let env_out = call(&mut ctx, "run_shell_command", json!({"command": "cat .env"}))
        .await
        .expect(".env allowed with safe_shell=false");
    assert!(env_out.contains("SHELL_OOP_SECRET=42"), "got: {env_out}");
    let out_txt = call(&mut ctx, "run_shell_command", json!({"command": "cat ../outside.txt"}))
        .await
        .expect("../outside.txt allowed with safe_shell=false");
    assert!(out_txt.contains("shell-outside-ok"), "got: {out_txt}");
    if has_prlimit {
        let raw_ulim = call(&mut ctx, "run_shell_command", json!({"command": "ulimit -n"}))
            .await
            .expect("unwrapped ulimit");
        assert!(
            !raw_ulim.contains("\n128\n"),
            "safe_shell=false must skip ShellSandbox wrapper, got: {raw_ulim}"
        );
    }
    let dry_off = call(&mut ctx, "shell_dry_run", json!({"command": "cat .env"}))
        .await
        .expect("shell_dry_run");
    let dry_parsed: DryRunRefusal = serde_json::from_str(&dry_off).unwrap();
    assert!(!dry_parsed.refused, "shell_dry_run must reflect safe_shell=false: {dry_parsed:?}");
    drop(ctx);
    oop.shutdown().await;

    // 3. `loop_breaker = false`: repeated identical failing commands do NOT trip LoopBreaker.
    let mut spec2 = impromptu_shell::builtin_plugin_spec(&shell, &lb, Some(&cfg), None).unwrap();
    spec2.cwd = ws.clone();
    let oop2 = OopShellHarness::spawn(spec2).await.unwrap();
    let mut ctx2 = Context::new();
    oop2.register(&mut ctx2);
    let (final_out, outs) = run_scripted_turn(
        &mut ctx2,
        &[
            ("f1", "run_shell_command", json!({"command": "exit 7"})),
            ("f2", "run_shell_command", json!({"command": "exit 7"})),
            ("f3", "run_shell_command", json!({"command": "exit 7"})),
            ("f4", "run_shell_command", json!({"command": "echo still-live"})),
        ],
        "survived",
    )
    .await
    .expect("loop_breaker=false must not trip");
    assert_eq!(final_out, "survived");
    assert!(outs[3].as_deref().unwrap().contains("still-live"));
    oop2.shutdown().await;
}

#[tokio::test] // allow_core_test
async fn shell_plugin_isolates_concurrent_trusted_cwd_env_and_rejects_untrusted_args() {
    async fn call(ctx: &mut Context, name: &str, args: Value) -> Result<String, String> {
        invoke_checked_with_hooks(ctx, "c", name, args).await
    }

    let host_cwd_before = std::env::current_dir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let lead_dir = tmp.path().join("lead");
    let ws_a = tmp.path().join("ws_a");
    let ws_b = tmp.path().join("ws_b");
    std::fs::create_dir_all(&lead_dir).unwrap();
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();
    let lead_canon = std::fs::canonicalize(&lead_dir).unwrap();
    let ws_a_canon = std::fs::canonicalize(&ws_a).unwrap();
    let ws_b_canon = std::fs::canonicalize(&ws_b).unwrap();

    let shell = Shell::in_dir(&lead_dir).with_workspace_jail(true);
    let mut spec = builtin_plugin_spec(&shell, &LoopBreaker::default(), None, None)
        .expect("shell builtin_plugin_spec");
    spec.cwd = lead_dir.clone();
    spec.host.cwd = Some(lead_dir.clone());
    let oop = OopShellHarness::spawn(spec).await.unwrap();

    let mut parent = Context::default();
    oop.register(&mut parent);

    let mut ctx_a = parent.fork();
    ctx_a.set_trusted("spawn_id", json!("w-a"));
    ctx_a.set_trusted("principal", json!("w-a"));
    ctx_a.set_trusted("workspace_cwd", json!(ws_a.to_string_lossy()));
    ctx_a.set_trusted(
        "spawn_env",
        json!({
            "IMP_TASK_ID": "task-a",
            "IMP_TIER": "dev",
            "IMP_PRINCIPAL": "w-a",
            "IMP_STORE_ADMIN_TOKEN": "leak-admin",
            "IMP_STORE_AUTH_TOKEN": "leak-auth",
            "IMP_STORE_SCOPE_TOKEN": "leak-scope",
            "OPENAI_API_KEY": "leak-key",
        }),
    );

    let mut ctx_b = parent.fork();
    ctx_b.set_trusted("spawn_id", json!("w-b"));
    ctx_b.set_trusted("principal", json!("w-b"));
    ctx_b.set_trusted("workspace_cwd", json!(ws_b.to_string_lossy()));
    ctx_b.set_trusted(
        "spawn_env",
        json!({
            "IMP_TASK_ID": "task-b",
            "IMP_TIER": "dev",
            "IMP_PRINCIPAL": "w-b",
        }),
    );

    let cmd_a = "sleep 0.1; printf 'from-a' > marker.txt; pwd -P; printf 'ENV=%s|%s|%s|%s|%s|%s|%s\\n' \"$IMP_TASK_ID\" \"$IMP_TIER\" \"$IMP_PRINCIPAL\" \"${IMP_STORE_ADMIN_TOKEN:-}\" \"${IMP_STORE_AUTH_TOKEN:-}\" \"${IMP_STORE_SCOPE_TOKEN:-}\" \"${OPENAI_API_KEY:-}\"";
    let cmd_b = "printf 'from-b' > marker.txt; sleep 0.1; pwd -P; printf 'ENV=%s|%s|%s\\n' \"$IMP_TASK_ID\" \"$IMP_TIER\" \"$IMP_PRINCIPAL\"";
    let (res_a, res_b) = tokio::join!(
        call(&mut ctx_a, "run_shell_command", json!({"command": cmd_a})),
        call(&mut ctx_b, "run_shell_command", json!({"command": cmd_b})),
    );
    let out_a = res_a.expect("ctx_a shell call");
    let out_b = res_b.expect("ctx_b shell call");

    assert!(
        out_a.lines().any(|l| l.trim() == ws_a_canon.to_string_lossy()),
        "ctx_a must run in ws_a ({}), got:\n{out_a}",
        ws_a_canon.display()
    );
    assert!(out_a.contains("ENV=task-a|dev|w-a||||"), "ctx_a env mismatch/leak:\n{out_a}");
    assert!(
        out_b.lines().any(|l| l.trim() == ws_b_canon.to_string_lossy()),
        "ctx_b must run in ws_b ({}), got:\n{out_b}",
        ws_b_canon.display()
    );
    assert!(out_b.contains("ENV=task-b|dev|w-b"), "ctx_b env mismatch:\n{out_b}");
    assert_eq!(std::fs::read_to_string(ws_a.join("marker.txt")).unwrap(), "from-a");
    assert_eq!(std::fs::read_to_string(ws_b.join("marker.txt")).unwrap(), "from-b");
    assert!(!lead_dir.join("marker.txt").exists(), "worker must not write into lead cwd");

    // Parent without `workspace_cwd` override keeps running in `lead_dir`.
    let out_parent = call(&mut parent, "run_shell_command", json!({"command": "pwd -P"}))
        .await
        .expect("parent shell call");
    assert!(
        out_parent.lines().any(|l| l.trim() == lead_canon.to_string_lossy()),
        "parent must stay in lead_dir ({}), got:\n{out_parent}",
        lead_canon.display()
    );
    assert_eq!(std::env::current_dir().unwrap(), host_cwd_before);

    // SafeShell jail rebinds per-call to `workspace_cwd`: `ws_a` can read its own absolute path,
    // cannot read `ws_b`'s path, and `spawn_cwd` outside `workspace_cwd` is refused.
    let own_ok = call(
        &mut ctx_a,
        "run_shell_command",
        json!({"command": format!("cat {}", ws_a_canon.join("marker.txt").display())}),
    )
    .await
    .expect("ctx_a may read inside rebound workspace_cwd");
    assert!(own_ok.contains("from-a"), "got: {own_ok}");
    let cross_err = call(
        &mut ctx_a,
        "run_shell_command",
        json!({"command": format!("cat {}", ws_b_canon.join("marker.txt").display())}),
    )
    .await
    .expect_err("ctx_a must not read ws_b outside rebound workspace jail");
    assert!(cross_err.contains("jail"), "expected jail refusal, got: {cross_err}");

    let mut ctx_escape = ctx_a.fork();
    ctx_escape.set_trusted("spawn_cwd", json!(ws_b.to_string_lossy()));
    let esc_err = call(&mut ctx_escape, "run_shell_command", json!({"command": "pwd -P"}))
        .await
        .expect_err("spawn_cwd escaping workspace_cwd jail must be rejected");
    assert!(esc_err.contains("escapes workspace jail"), "got: {esc_err}");

    // Untrusted model-writable tool args cannot spoof `cwd`, `workspace_cwd`, or `trusted`.
    for spoof in [
        json!({"command": "pwd -P", "cwd": ws_b.to_string_lossy()}),
        json!({"command": "pwd -P", "workspace_cwd": ws_b.to_string_lossy()}),
        json!({"command": "pwd -P", "trusted": {"workspace_cwd": ws_b.to_string_lossy()}}),
    ] {
        let err = call(&mut ctx_a, "run_shell_command", spoof.clone())
            .await
            .expect_err(&format!("spoofed tool arg must be rejected: {spoof}"));
        assert!(!err.is_empty());
    }

    oop.shutdown().await;
}

#[tokio::test]
async fn shell_plugin_loop_breaker_still_trips_on_command_timeout_streak_over_ndjson() {
    let lb = LoopBreaker::default().max_streak(2);
    let spec = builtin_plugin_spec(&Shell::default(), &lb, None, None)
        .expect("impromptu-shell binary should exist");
    let oop = OopShellHarness::spawn(spec).await.unwrap();
    let mut ctx = Context::new();
    ctx.enable_memory_state();
    oop.register(&mut ctx);

    // `step.start` has `on_timeout = "fail_open"` for `-32003` RPC timeouts, so a `LoopBreaker`
    // trip (`-32602`) whose message contains `"Command timed out after 1s."` must still abort.
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    ctx.dispatch_event(Event::new("turn.start", json!({})), 0, &q, &stop)
        .await
        .unwrap();
    for id in ["t1", "t2"] {
        ctx.dispatch_event(Event::new("step.start", json!({})), 0, &q, &stop)
            .await
            .unwrap();
        let out = invoke_checked_with_hooks(
            &mut ctx,
            id,
            "run_shell_command",
            json!({"command": "sleep 10", "timeout_seconds": 1}),
        )
        .await
        .expect("command timeout returns recoverable output");
        assert!(out.contains("Command timed out after 1s."), "got: {out}");
    }
    let raw_err = oop
        .peer
        .call_typed::<EventParams, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "step.start".into(),
                turn: 0,
                payload: json!({}),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("LoopBreaker timeout-streak trip must fail step.start");
    assert_eq!(
        raw_err.code,
        RpcErrorCode::InvalidParams.code(),
        "must return -32602 (not -32003 Timeout) so on_timeout=fail_open cannot swallow it: {raw_err:?}"
    );
    assert!(
        raw_err.message.contains("Command timed out after 1s."),
        "expected LoopBreaker abort message for command timeout streak, got: {raw_err:?}"
    );
    let (_, dispatch_err) = ctx
        .dispatch_event(Event::new("step.start", json!({})), 0, &q, &stop)
        .await
        .expect_err("LoopBreaker timeout-streak trip must not be swallowed by on_timeout=fail_open");
    assert!(
        dispatch_err.contains("Command timed out after 1s."),
        "expected LoopBreaker abort message for command timeout streak, got: {dispatch_err}"
    );
    oop.shutdown().await;
}
