//! Hermetic integration tests for the out-of-process `fs` plugin (`plugin.toml` +
//! `impromptu-fs` NDJSON binary).

use impromptu_core::pkg::runtime::parse_config_str;
use impromptu_core::plugin::{
    merge_scoped_plugin_config_stripping_enabled, resolve_spec_group_configs, CallbackMode,
    Capability, ConfigReloadParams, ConfigReloadResult, EmitMsg, EventHandleResult, EventParams,
    HelloParams, HelloReply, PluginSpec, ShutdownParams, StateGetParams, StateGetResult,
    ToolCallParams, ToolCallResult, ToolDecl, ToolsListParams, ToolsListResult,
    METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, METHOD_STATE_GET, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::tool::{ContextToolExt, DoorClass, FuncToolExt, ToolInvocation};
use impromptu_core::{
    lock_or_recover, CancellationToken, Context, Event, EventQueue, Func, Output, StateFn,
};
use impromptu_fs::{builtin_plugin_spec, Fs, EVENT_FS_CHANGED, RPC_VERSION};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct ActiveStateGuard(Arc<Mutex<Option<StateFn>>>);

impl Drop for ActiveStateGuard {
    fn drop(&mut self) {
        *lock_or_recover(&self.0) = None;
    }
}

struct OopFsHarness {
    spec: PluginSpec,
    child: tokio::process::Child,
    peer: Arc<RpcPeer>,
    active_state: Arc<Mutex<Option<StateFn>>>,
    emit_rx: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<EmitMsg>>>,
    tools: Vec<ToolDecl>,
}

impl OopFsHarness {
    async fn spawn(spec: PluginSpec) -> Result<Self, String> {
        let active_state: Arc<Mutex<Option<StateFn>>> = Arc::default();
        let (emit_tx, emit_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();

        let mut reg = RpcRegistry::default();
        reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let tx = emit_tx.clone();
            async move {
                let _ = tx.send(msg);
                Ok(())
            }
        })?;
        let state_slot = Arc::clone(&active_state);
        reg.register_rpc(METHOD_STATE_GET, move |req: StateGetParams| {
            let state_slot = Arc::clone(&state_slot);
            async move {
                let reader = lock_or_recover(&state_slot).clone();
                let value = match reader {
                    Some(get) => get(req.key).await.map_err(|e| {
                        impromptu_core::rpc::RpcError::new(
                            impromptu_core::rpc::RpcErrorCode::InternalError,
                            e,
                        )
                    })?,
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
        let peer = Arc::new(RpcPeer::spawn(
            tokio::io::BufReader::new(stdout),
            stdin,
            reg,
        ));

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
            emit_rx: Mutex::new(Some(emit_rx)),
            tools,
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
                        let res: ToolCallResult = peer
                            .call_typed(
                                METHOD_TOOLS_CALL,
                                &ToolCallParams {
                                    name,
                                    args: inp.event.payload,
                                    turn: inp.seq,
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
            let fname = format!("oop.{}.on.{pat}", self.spec.name);
            ctx.func(
                Func::on(fname, [pat], move |inp, state| {
                    let peer = Arc::clone(&peer);
                    let state_slot = Arc::clone(&state_slot);
                    async move {
                        let _guard = Self::enter_state(&state_slot, state);
                        let res: EventHandleResult = peer
                            .call_typed(
                                METHOD_EVENT_HANDLE,
                                &EventParams {
                                    kind: inp.event.kind,
                                    turn: inp.seq,
                                    payload: inp.event.payload,
                                    state: None,
                                    state_meta: None,
                                },
                                Some(Duration::from_secs(5)),
                                None,
                            )
                            .await
                            .map_err(|e| e.message)?;
                        Ok(Output {
                            state_patch: res.state_patch,
                            ..Default::default()
                        })
                    }
                })
                .with_priority(cb.priority),
            );
        }

        let emit_rx = Arc::new(Mutex::new(lock_or_recover(&self.emit_rx).take()));
        ctx.source(move |sink, stop| {
            let rx_opt = lock_or_recover(&emit_rx).take();
            async move {
                let Some(mut rx) = rx_opt else { return };
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        msg = rx.recv() => {
                            let Some(msg) = msg else { break };
                            sink.push(Event::new(msg.kind, msg.payload));
                        }
                    }
                }
            }
        });
    }

    async fn reload_from_config(
        &self,
        cfg_path: &std::path::Path,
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
                Some(Duration::from_secs(5)),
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
    name: &str,
    args: Value,
) -> Result<String, String> {
    if !ctx.has_state() {
        ctx.enable_memory_state();
    }
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let call_pl = json!({ "id": "c", "name": name, "args": args });
    if let Err((_, reason)) = ctx
        .dispatch_event(Event::new("tool.call", call_pl.clone()), 0, &q, &stop)
        .await
    {
        return Err(reason);
    }
    let out = ctx
        .invoke_tools_checked(
            vec![ToolInvocation { id: "c".into(), name: name.into(), args }],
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
        "call": call_pl,
        "result": { "id": "c", "name": name, "output": &out },
    });
    let _ = ctx
        .dispatch_event(Event::new("tool.done", done_pl), 0, &q, &stop)
        .await;
    out
}

fn fs_spec(fs_tools: &Fs, cfg_path: Option<&std::path::Path>) -> PluginSpec {
    builtin_plugin_spec(fs_tools, cfg_path)
        .expect("impromptu-fs binary should be available in test runtime")
}

#[tokio::test]
async fn fs_plugin_executes_fs_tools_and_emits_fs_changed_over_exec_plugins() {
    let tmp = tempfile::tempdir().unwrap();
    let watch_dir = tmp.path().join("panes");
    std::fs::create_dir_all(&watch_dir).unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(&cfg, "[fs]\nhot_reload = false\ndebounce_ms = 50\n").unwrap();

    let spec = fs_spec(&Fs::in_dir(tmp.path()), Some(&cfg));
    let oop = OopFsHarness::spawn(spec).await.unwrap();

    let seen_changes: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen_cb = seen_changes.clone();
    let mut ctx = Context::new();
    ctx.enable_memory_state();
    oop.register(&mut ctx);

    let c1 = invoke_checked_with_hooks(
        &mut ctx,
        "edit_file",
        json!({"file_path": "panes/card.txt", "mode": "create", "new_string": "alpha\nbeta\n"}),
    )
    .await
    .expect("c1 edit_file");
    let c2 = invoke_checked_with_hooks(&mut ctx, "read_file", json!({"file_path": "panes/card.txt"}))
        .await
        .expect("c2 read_file");
    let c3 = invoke_checked_with_hooks(&mut ctx, "glob", json!({"pattern": "**/*.txt"}))
        .await
        .expect("c3 glob");
    let c4 = invoke_checked_with_hooks(&mut ctx, "grep", json!({"pattern": "beta"}))
        .await
        .expect("c4 grep");
    let c5 = invoke_checked_with_hooks(
        &mut ctx,
        "fs_watch",
        json!({"path": "panes", "recursive": true, "label": "panes"}),
    )
    .await
    .expect("c5 fs_watch");
    let c6 = invoke_checked_with_hooks(&mut ctx, "fs_list_watches", json!({}))
        .await
        .expect("c6 fs_list_watches");

    assert!(c1.contains("Created panes/card.txt"), "c1={c1}");
    assert!(c2.contains("beta"));
    assert!(c3.contains("panes/card.txt"));
    assert!(c4.contains("panes/card.txt:2:beta"));
    assert!(c5.contains("\"ok\": true"));
    let list_json: Value = serde_json::from_str(&c6).unwrap();
    assert_eq!(list_json["count"], 1);

    ctx.on("fs_cb", [EVENT_FS_CHANGED], move |inp, _| {
        let s = seen_cb.clone();
        async move {
            s.lock().unwrap().push(inp.event.payload);
            Ok(Output::default())
        }
    });
    let watch_dir_bg = watch_dir.clone();
    ctx.source(move |sink, _| {
        let dir = watch_dir_bg.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            std::fs::write(dir.join("live.tmux"), "split-h\n").unwrap();
            tokio::time::sleep(Duration::from_millis(350)).await;
            sink.push(Event::new("shutdown", Value::Null));
        }
    });

    let _ = ctx.run().await.unwrap();

    {
        let changes = seen_changes.lock().unwrap();
        assert!(
            changes.iter().any(|p| p["paths"].as_array().is_some_and(|arr| {
                arr.iter().any(|x| x.as_str().is_some_and(|s| s.ends_with("live.tmux")))
            })),
            "expected fs.changed event from OOP impromptu-fs, got: {:?}",
            *changes
        );
    }
    oop.shutdown().await;
}

#[tokio::test]
async fn fs_plugin_syncs_watched_paths_table_and_emits_fs_changed_over_stdio_rpc() {
    use impromptu_core::plugin::{
        EmitMsg,
        ToolCallParams,
        METHOD_EVENT_EMIT,
        METHOD_PLUGIN_HELLO,
        METHOD_TOOLS_CALL,
    };
    use impromptu_fs::contract::{
        StoreTableDeleteParams, StoreTablePutParams, METHOD_STORE_TABLE_DELETE,
        METHOD_STORE_TABLE_PUT,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_fs::{run_stdio_plugin_with_io, TABLE_WATCHED_PATHS};

    let tmp = tempfile::tempdir().unwrap();
    let watched = tmp.path().join("cfg");
    std::fs::create_dir_all(&watched).unwrap();
    let (c_r, s_w) = tokio::io::duplex(64 * 1024);
    let (s_r, c_w) = tokio::io::duplex(64 * 1024);

    let put_rows: Arc<Mutex<Vec<StoreTablePutParams>>> = Arc::default();
    let del_rows: Arc<Mutex<Vec<StoreTableDeleteParams>>> = Arc::default();
    let emitted: Arc<Mutex<Vec<EmitMsg>>> = Arc::default();
    let (puts_h, dels_h, em_h) = (put_rows.clone(), del_rows.clone(), emitted.clone());

    let mut reg = RpcRegistry::default();
    reg.register_rpc(METHOD_STORE_TABLE_PUT, move |req: StoreTablePutParams| {
        let p = puts_h.clone();
        async move {
            p.lock().unwrap().push(req);
            Ok(json!({ "ok": true }))
        }
    })
    .unwrap();
    reg.register_rpc(METHOD_STORE_TABLE_DELETE, move |req: StoreTableDeleteParams| {
        let d = dels_h.clone();
        async move {
            d.lock().unwrap().push(req);
            Ok(json!({ "ok": true }))
        }
    })
    .unwrap();
    reg.register_notify(METHOD_EVENT_EMIT, move |req: EmitMsg| {
        let e = em_h.clone();
        async move {
            e.lock().unwrap().push(req);
            Ok(())
        }
    })
    .unwrap();

    let host_peer = RpcPeer::spawn(tokio::io::BufReader::new(c_r), c_w, reg);
    let plugin_task = tokio::spawn(async move { run_stdio_plugin_with_io(None, s_r, s_w).await });
    let _: Value = host_peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &json!({"rpc_version": 1}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    let w_res: ToolCallResult = host_peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "fs_watch".into(),
                args: json!({"path": watched.to_string_lossy(), "recursive": false, "label": "cfg"}),
                turn: 1,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(w_res.text.as_deref().unwrap_or("").contains("\"ok\": true"));

    for _ in 0..20 {
        if !put_rows.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        put_rows
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.table == TABLE_WATCHED_PATHS && r.row["label"] == "cfg"),
        "expected store/table_put for watched_paths, got: {:?}",
        *put_rows.lock().unwrap()
    );

    std::fs::write(watched.join("a.toml"), "x = 1\n").unwrap();
    for _ in 0..30 {
        if emitted.lock().unwrap().iter().any(|e| e.kind == EVENT_FS_CHANGED) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(
        emitted.lock().unwrap().iter().any(|e| e.kind == EVENT_FS_CHANGED),
        "expected fs.changed event/emit over RPC"
    );

    let uw_res: ToolCallResult = host_peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "fs_unwatch".into(),
                args: json!({"path": watched.to_string_lossy()}),
                turn: 2,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(uw_res.text.as_deref().unwrap_or("").contains("\"removed\": true"));
    for _ in 0..20 {
        if !del_rows.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        del_rows.lock().unwrap().iter().any(|r| r.table == TABLE_WATCHED_PATHS),
        "expected store/table_delete for watched_paths"
    );

    host_peer.close();
    drop(host_peer);
    let _ = tokio::time::timeout(Duration::from_secs(2), plugin_task).await;
}

#[tokio::test]
async fn manifest_loaded_fs_plugin_resolves_relative_paths_against_host_cwd_not_manifest_dir() {
    use impromptu_core::plugin::{parse_plugin_manifest_str, HostContext, PluginPolicyConfig};

    let manifest_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let src_dir = workspace_dir.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(src_dir.join("lib.rs"), "pub fn hello() -> i32 { 42 }\n").unwrap();

    // Parse plugin.toml the same way manifest-loaded hosts (`imp` / `ExecPlugins`) do:
    // `spec.cwd` defaults to `manifest_dir` (e.g. `$XDG_STATE_HOME/impromptu/builtin_plugins/fs`),
    // and no `IMP_FS_ROOT` env var is injected. Relative paths only work if `handshake = true`
    // delivers `host.cwd = workspace_dir` to `FsRuntime::on_hello`.
    let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    let (mut spec, enabled) = parse_plugin_manifest_str(
        "fs",
        manifest_dir.path(),
        include_str!("../plugin.toml"),
        Some(&policy),
    )
    .expect("parse packages/fs/plugin.toml");
    assert!(enabled);
    let bin = impromptu_fs::find_fs_bin()
        .or_else(|| option_env!("CARGO_BIN_EXE_impromptu-fs").map(std::path::PathBuf::from))
        .expect("impromptu-fs binary should be available in test runtime");
    spec.cmd = vec![bin.display().to_string()];

    spec.host = HostContext {
        cwd: Some(workspace_dir.path().to_path_buf()),
        ..Default::default()
    };
    spec.group_configs =
        resolve_spec_group_configs(&spec, None, None, None, &BTreeMap::new()).unwrap();

    let oop = OopFsHarness::spawn(spec).await.unwrap();

    let mut ctx = Context::new();
    ctx.enable_memory_state();
    oop.register(&mut ctx);

    let g1 = invoke_checked_with_hooks(&mut ctx, "glob", json!({"pattern": "**/*.rs"}))
        .await
        .expect("glob");
    let r1 = invoke_checked_with_hooks(&mut ctx, "read_file", json!({"file_path": "src/lib.rs"}))
        .await
        .expect("read_file");
    let s1 = invoke_checked_with_hooks(
        &mut ctx,
        "grep",
        json!({"pattern": "hello", "path": "src"}),
    )
    .await
    .expect("grep");
    assert!(g1.contains("src/lib.rs"), "glob output: {g1}");
    assert!(r1.contains("pub fn hello()"), "read_file output: {r1}");
    assert!(s1.contains("lib.rs:1:pub fn hello"), "grep output: {s1}");
    oop.shutdown().await;
}

#[tokio::test]
async fn oop_fs_multi_group_toggles_safe_fs_live_reload_read_before_edit_and_policy_only_mode() {
    async fn call(ctx: &mut Context, name: &str, args: Value) -> Result<String, String> {
        invoke_checked_with_hooks(ctx, name, args).await
    }

    let tmp = tempfile::tempdir().unwrap();
    let jail = tmp.path().join("ws");
    std::fs::create_dir_all(&jail).unwrap();
    std::fs::write(jail.join("ok.txt"), "v0\n").unwrap();
    std::fs::write(jail.join(".env"), "TOKEN=oop-secret\n").unwrap();
    std::fs::write(tmp.path().join("outside.txt"), "outside-oop\n").unwrap();

    // 1. Default config (`fs` + `safe_fs` both default-on): jail + credential denylist enforced.
    let cfg = tmp.path().join("config.toml");
    std::fs::write(&cfg, "").unwrap();
    let fs = Fs::in_dir(&jail);
    let mut spec = builtin_plugin_spec(&fs, Some(&cfg)).expect("impromptu-fs spec");
    spec.cwd = jail.clone();
    let oop = OopFsHarness::spawn(spec).await.expect("prepare fs");
    let mut ctx = Context::new();
    ctx.enable_memory_state();
    oop.register(&mut ctx);

    assert!(call(&mut ctx, "read_file", json!({"file_path": "../outside.txt"})).await.is_err());
    assert!(call(&mut ctx, "read_file", json!({"file_path": ".env"})).await.is_err());
    assert!(
        call(&mut ctx, "edit_file", json!({"file_path": "ok.txt", "old_string": "v0", "new_string": "v1"}))
            .await
            .is_ok()
    );

    // 2. Live config/reload disabling `[safe_fs]` permits unjailed + `.env` reads without restart.
    std::fs::write(&cfg, "[safe_fs]\nenabled = false\n").unwrap();
    let rep = oop.reload_from_config(&cfg).await.expect("reload safe_fs=false");
    assert_eq!(rep.active_groups, vec!["fs"]);
    assert!(
        call(&mut ctx, "read_file", json!({"file_path": "../outside.txt"}))
            .await
            .expect("unjailed read")
            .contains("outside-oop")
    );
    assert!(
        call(&mut ctx, "read_file", json!({"file_path": ".env"}))
            .await
            .expect("cred read with safe_fs disabled")
            .contains("TOKEN=oop-secret")
    );

    // 3. Live config/reload re-enabling `[safe_fs]` with `require_read_before_edit = true`.
    std::fs::write(&cfg, "[safe_fs]\nenabled = true\nrequire_read_before_edit = true\n").unwrap();
    let rep2 = oop.reload_from_config(&cfg).await.expect("reload safe_fs=true+rbe");
    assert_eq!(rep2.active_groups, vec!["fs", "safe_fs"]);
    assert!(call(&mut ctx, "read_file", json!({"file_path": "../outside.txt"})).await.is_err());
    let unread_err = call(
        &mut ctx,
        "edit_file",
        json!({"file_path": "ok.txt", "old_string": "v1", "new_string": "v2"}),
    )
    .await
    .unwrap_err();
    assert!(unread_err.contains("read_file must be called before editing"), "got: {unread_err}");
    assert!(call(&mut ctx, "read_file", json!({"file_path": "ok.txt"})).await.unwrap().contains("v1"));
    call(
        &mut ctx,
        "edit_file",
        json!({"file_path": "ok.txt", "old_string": "v1", "new_string": "v2"}),
    )
    .await
    .expect("edit after read must succeed");
    assert_eq!(std::fs::read_to_string(jail.join("ok.txt")).unwrap(), "v2\n");
    drop(ctx);
    oop.shutdown().await;

    // 4. `[fs] enabled = false` + `[safe_fs] enabled = true`: 0 OOP tools, policy still enforces on inline `Fs`.
    let cfg2 = tmp.path().join("policy_only.toml");
    std::fs::write(&cfg2, "[fs]\nenabled = false\n[safe_fs]\nenabled = true\n").unwrap();
    let mut spec2 = builtin_plugin_spec(&fs, Some(&cfg2)).expect("policy-only spec");
    spec2.cwd = jail.clone();
    let oop2 = OopFsHarness::spawn(spec2).await.expect("prepare policy-only fs");
    let mut ctx2 = Context::new();
    ctx2.enable_memory_state();
    oop2.register(&mut ctx2);
    assert!(
        !ctx2.funcs.iter().any(|f| f.name == "read_file"),
        "fs=false must register 0 OOP fs tools"
    );
    fs.register(&mut ctx2);
    assert!(call(&mut ctx2, "read_file", json!({"file_path": "../outside.txt"})).await.is_err());
    assert!(call(&mut ctx2, "read_file", json!({"file_path": "ok.txt"})).await.unwrap().contains("v2"));
    drop(ctx2);
    oop2.shutdown().await;

    // 5. `[fs] enabled = false` + `[safe_fs] enabled = false`: plugin binary is not spawned at all.
    let cfg3 = tmp.path().join("all_off.toml");
    std::fs::write(&cfg3, "[fs]\nenabled = false\n[safe_fs]\nenabled = false\n").unwrap();
    assert!(builtin_plugin_spec(&fs, Some(&cfg3)).is_none());
}
