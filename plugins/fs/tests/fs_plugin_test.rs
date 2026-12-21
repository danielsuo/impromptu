//! Hermetic integration tests for the out-of-process `fs` plugin (`plugin.toml` +
//! `impromptu-fs` NDJSON binary).

use impromptu_turn::ContextTurnExt;
#[path = "../../../plugins/turn/tests/common/mod.rs"]
mod common;

use common::*;
use impromptu_core::plugin::PluginSpec;
use impromptu_turn::plugin::ExecPlugins;
use impromptu_core::{Context, Event, Output};
use impromptu_fs::{builtin_plugin_spec, Fs, EVENT_FS_CHANGED};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("c1", "edit_file", json!({"file_path": "panes/card.txt", "mode": "create", "new_string": "alpha\nbeta\n"})),
        ]),
        reply_calls(vec![
            tc("c2", "read_file", json!({"file_path": "panes/card.txt"})),
            tc("c3", "glob", json!({"pattern": "**/*.txt"})),
            tc("c4", "grep", json!({"pattern": "beta"})),
            tc("c5", "fs_watch", json!({"path": "panes", "recursive": true, "label": "panes"})),
        ]),
        reply_calls(vec![tc("c6", "fs_list_watches", json!({}))]),
        reply_text("done"),
    ]));

    let spec = fs_spec(&Fs::in_dir(tmp.path()), Some(&cfg));
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.unwrap();

    let seen_changes: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen_cb = seen_changes.clone();
    let mut ctx = Context::with_model(model).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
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
            sink.push(Event::new("external", json!({"source": "test", "text": "edit and watch"})));
            tokio::time::sleep(Duration::from_millis(250)).await;
            std::fs::write(dir.join("live.tmux"), "split-h\n").unwrap();
            tokio::time::sleep(Duration::from_millis(350)).await;
            sink.push(Event::new("shutdown", Value::Null));
        }
    });

    let _ = ctx.run().await.unwrap();
    let __msgs = ctx.turn_state().messages;
    let out_by_id: std::collections::BTreeMap<&str, &str> = __msgs
        .iter()
        .flat_map(|m| m.results.iter())
        .map(|r| (r.id.as_str(), r.output.as_deref().unwrap_or_else(|e| panic!("tool {} failed: {e}", r.name))))
        .collect();
    assert!(out_by_id["c1"].contains("Created panes/card.txt"), "out_by_id={out_by_id:?}");
    assert!(out_by_id["c2"].contains("beta"));
    assert!(out_by_id["c3"].contains("panes/card.txt"));
    assert!(out_by_id["c4"].contains("panes/card.txt:2:beta"));
    assert!(out_by_id["c5"].contains("\"ok\": true"));
    let list_json: Value = serde_json::from_str(out_by_id["c6"]).unwrap();
    assert_eq!(list_json["count"], 1);

    let changes = seen_changes.lock().unwrap();
    assert!(
        changes.iter().any(|p| p["paths"].as_array().is_some_and(|arr| {
            arr.iter().any(|x| x.as_str().is_some_and(|s| s.ends_with("live.tmux")))
        })),
        "expected fs.changed event from OOP impromptu-fs, got: {:?}",
        *changes
    );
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
    use impromptu_turn::plugin::ToolCallResult;
    use impromptu_store::rpc::{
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
    use impromptu_core::plugin::{
        apply_host_and_config,
        parse_plugin_manifest_str,
        HostContext,
        PluginPolicyConfig,
    };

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
    .expect("parse plugins/fs/plugin.toml");
    assert!(enabled);
    let bin = impromptu_fs::find_fs_bin()
        .or_else(|| option_env!("CARGO_BIN_EXE_impromptu-fs").map(std::path::PathBuf::from))
        .expect("impromptu-fs binary should be available in test runtime");
    spec.cmd = vec![bin.display().to_string()];

    let mut specs = vec![spec];
    let host = HostContext {
        cwd: Some(workspace_dir.path().to_path_buf()),
        ..Default::default()
    };
    apply_host_and_config(&mut specs, &host, &Default::default());

    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![
            tc("g1", "glob", json!({"pattern": "**/*.rs"})),
            tc("r1", "read_file", json!({"file_path": "src/lib.rs"})),
            tc("s1", "grep", json!({"pattern": "hello", "path": "src"})),
        ]),
        reply_text("done"),
    ]));

    let mut oop = ExecPlugins::from_specs(specs);
    oop.prepare().await.unwrap();

    let mut ctx = Context::with_model(model).with(|c| {
        oop.register(c);
        impromptu_turn::Turn::default().register(c);
    });
    ctx.source(|sink, _| async move {
        sink.push(Event::new("external", json!({"source": "test", "text": "read relative"})));
        tokio::time::sleep(Duration::from_millis(200)).await;
        sink.push(Event::new("shutdown", Value::Null));
    });

    let _ = ctx.run().await.unwrap();
    let __msgs = ctx.turn_state().messages;
    let out_by_id: std::collections::BTreeMap<&str, &str> = __msgs
        .iter()
        .flat_map(|m| m.results.iter())
        .map(|r| {
            (
                r.id.as_str(),
                r.output.as_deref().unwrap_or_else(|e| panic!("tool {} failed: {e}", r.name)),
            )
        })
        .collect();
    assert!(out_by_id["g1"].contains("src/lib.rs"), "glob output: {}", out_by_id["g1"]);
    assert!(out_by_id["r1"].contains("pub fn hello()"), "read_file output: {}", out_by_id["r1"]);
    assert!(out_by_id["s1"].contains("lib.rs:1:pub fn hello"), "grep output: {}", out_by_id["s1"]);
}

#[tokio::test]
async fn oop_fs_multi_group_toggles_safe_fs_live_reload_read_before_edit_and_policy_only_mode() {
    use impromptu_core::{CancellationToken, EventQueue};
    use impromptu_turn::{ContextToolExt, ToolCall};
    use std::collections::BTreeMap;

    async fn call(ctx: &mut Context, name: &str, args: Value) -> Result<String, String> {
        let q = EventQueue::default();
        let stop = CancellationToken::new();
        ctx.invoke_tools_checked(
            vec![ToolCall { id: "c".into(), name: name.into(), args, signature: None }],
            0,
            0,
            &q,
            &stop,
        )
        .await
        .expect("not preempted")
        .remove(0)
        .output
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
    let mut oop = ExecPlugins::from_specs(vec![spec]);
    oop.prepare().await.expect("prepare fs");
    let reloader = oop.reload_handle();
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
    let empty_pcfg = BTreeMap::new();
    let empty_gov = BTreeMap::new();
    let rep = reloader
        .reload_from_config(Some(&cfg), &empty_pcfg, &empty_gov, Duration::from_secs(5))
        .await
        .expect("reload safe_fs=false");
    assert_eq!(rep.len(), 1);
    assert_eq!(rep[0].0, "fs");
    assert_eq!(rep[0].1.active_groups, vec!["fs"]);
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
    let rep2 = reloader
        .reload_from_config(Some(&cfg), &empty_pcfg, &empty_gov, Duration::from_secs(5))
        .await
        .expect("reload safe_fs=true+rbe");
    assert_eq!(rep2[0].1.active_groups, vec!["fs", "safe_fs"]);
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

    // 4. `[fs] enabled = false` + `[safe_fs] enabled = true`: 0 OOP tools, policy still enforces on inline `Fs`.
    let cfg2 = tmp.path().join("policy_only.toml");
    std::fs::write(&cfg2, "[fs]\nenabled = false\n[safe_fs]\nenabled = true\n").unwrap();
    let mut spec2 = builtin_plugin_spec(&fs, Some(&cfg2)).expect("policy-only spec");
    spec2.cwd = jail.clone();
    let mut oop2 = ExecPlugins::from_specs(vec![spec2]);
    oop2.prepare().await.expect("prepare policy-only fs");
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

    // 5. `[fs] enabled = false` + `[safe_fs] enabled = false`: plugin binary is not spawned at all.
    let cfg3 = tmp.path().join("all_off.toml");
    std::fs::write(&cfg3, "[fs]\nenabled = false\n[safe_fs]\nenabled = false\n").unwrap();
    assert!(builtin_plugin_spec(&fs, Some(&cfg3)).is_none());
}
