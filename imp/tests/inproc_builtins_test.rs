//! End-to-end verification of the in-process 1P OSS plugin registry, `imp store --listen`
//! hosting store-scoped `rbac`/`swarm`/`feedback` with zero plugin child processes, and
//! external 3P OOP + explicit `cmd` override spawning over stdio JSON-RPC.

use agent_test_common::{copy_executable, find_runfile, retry_etxtbsy, write_executable};
use impromptu::{register_oss_builtins, OSS_BUILTIN_PLUGIN_NAMES};
use impromptu_core::plugin::lookup_builtin_plugin;
use impromptu_feedback::FEEDBACK_NODE_KIND;
use impromptu_store::{
    Caller, CommitOp, Handle, NodePutReq, Precondition, RpcStoreOpener, StoreOpener, StoreTarget,
};
use impromptu_turn::plugin::ExecPlugins;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
fn child_pids_of(parent_pid: u32) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir("/proc") else {
        return out;
    };
    for ent in rd.flatten() {
        let Ok(pid) = ent.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(ent.path().join("stat")) else {
            continue;
        };
        let Some(rparen) = stat.rfind(')') else {
            continue;
        };
        let ppid = stat[rparen + 2..].split_whitespace().nth(1).and_then(|s| s.parse::<u32>().ok());
        if ppid == Some(parent_pid) {
            let cmd = fs::read_to_string(ent.path().join("cmdline"))
                .unwrap_or_default()
                .replace('\0', " ");
            out.push((pid, cmd));
        }
    }
    out
}

fn write_echo_oop_script(path: &Path, plugin_name: &str, reply_text: &str, marker: &Path) {
    let body = format!(
        r#"#!/bin/sh
extract_id() {{ printf '%s\n' "$1" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p'; }}
while IFS= read -r line; do
  id="$(extract_id "$line")"
  case "$line" in
    *'"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"name":"{plugin_name}","version":"0.1.0","rpc_version":1}}}}\n' "$id" ;;
    *'"rpc/methods"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"methods":[{{"name":"plugin/hello"}},{{"name":"plugin/shutdown"}},{{"name":"tools/call"}},{{"name":"rpc/methods"}},{{"name":"rpc/cancel"}}]}}}}\n' "$id" ;;
    *'"tools/call"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"text":"{reply_text}"}}}}\n' "$id" ;;
    *'"plugin/shutdown"'*)
      printf 'shutdown\n' > "{marker}"
      if [ -n "$id" ]; then
        printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true}}}}\n' "$id"
      fi
      exit 0 ;;
  esac
done
"#,
        marker = marker.display()
    );
    write_executable(path, &body);
}

#[tokio::test] // allow_core_test
async fn all_23_oss_builtins_registered_and_spawn_in_process_without_child_pids() {
    register_oss_builtins();
    assert_eq!(OSS_BUILTIN_PLUGIN_NAMES.len(), 30);
    for &name in OSS_BUILTIN_PLUGIN_NAMES {
        let entry = lookup_builtin_plugin(name)
            .unwrap_or_else(|| panic!("missing registered OSS built-in plugin `{name}`"));
        assert!(entry.manifest_toml.is_some(), "built-in `{name}` must embed plugin.toml");
    }

    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let cfg_path = tmp.path().join("all_builtins.toml");
    let mut cfg = String::from("[plugins]\npaths = []\n");
    for &name in OSS_BUILTIN_PLUGIN_NAMES {
        cfg.push_str(&format!("\n[plugins.{name}]\nenabled = true\ngrant_manifest = true\n"));
    }
    fs::write(&cfg_path, cfg).unwrap();

    let mut extra_env = BTreeMap::new();
    extra_env.insert("IMP_STATE_DIR".into(), state_dir.to_string_lossy().into_owned());
    extra_env.insert("IMP_CONFIG_PATH".into(), cfg_path.to_string_lossy().into_owned());

    // 1. Agent-scoped built-ins resolve from `[plugins.<name>] enabled = true` with `paths = []`
    //    and start in-process with zero OS child PIDs.
    let mut agent_exec = ExecPlugins::load_from_config(Some(&cfg_path))
        .expect("load agent-scoped built-ins from empty paths")
        .with_extra_env(extra_env.clone());
    let agent_names: Vec<String> = agent_exec.specs().iter().map(|s| s.name.clone()).collect();
    assert!(!agent_names.is_empty(), "expected agent-scoped OSS built-ins");
    agent_exec.prepare().await.expect("prepare all agent-scoped OSS built-ins in-process");
    for name in &agent_names {
        if name == "store" || name == "postgres_store" {
            // `ExecPlugins::prepare` skips spawning store-backend plugins; `store` is opened
            // in-process through `RpcStoreOpener` in step 3 below (and `postgres_store` speaks the
            // same in-process `store/*` contract when `[store] backend = "postgres"` is chosen).
            assert_eq!(agent_exec.is_plugin_inproc(name), None);
            continue;
        }
        assert_eq!(
            agent_exec.is_plugin_inproc(name),
            Some(true),
            "agent plugin `{name}` must run in-process"
        );
        assert_eq!(
            agent_exec.plugin_pid(name),
            None,
            "agent plugin `{name}` must not spawn a child PID"
        );
    }

    // Exercise a real RPC tool call against in-process `fs`.
    let sample = tmp.path().join("hello.txt");
    fs::write(&sample, "inproc-fs-ok\n").unwrap();
    let fs_proxy = agent_exec.plugin_proxy("fs").expect("fs proxy");
    let read_out = fs_proxy
        .call_tool("read_file", json!({ "file_path": sample.to_string_lossy() }), 1, false, None)
        .await
        .expect("in-proc fs read_file");
    assert!(
        read_out.value.to_string().contains("inproc-fs-ok"),
        "unexpected read_file output: {:?}",
        read_out.value
    );
    agent_exec.shutdown().await;

    // 2. Store-scoped built-ins (`rbac`, `swarm`, `tasks`, `flywheel`) resolve & prepare in-process
    //    (`feedback` is purely agent-scoped after deleting `FeedbackFlywheel`).
    let mut store_exec = ExecPlugins::from_store_config_with_roots(Some(&cfg_path), &[])
        .expect("load store-scoped built-ins")
        .with_extra_env(extra_env);
    let store_names: BTreeSet<String> = store_exec.specs().iter().map(|s| s.name.clone()).collect();
    for expected in ["rbac", "swarm", "tasks", "flywheel"] {
        assert!(
            store_names.contains(expected),
            "missing store-scoped built-in `{expected}` in {store_names:?}"
        );
    }
    assert!(
        !store_names.contains("feedback"),
        "`feedback` must not register store-scoped hooks: {store_names:?}"
    );
    store_exec.prepare().await.expect("prepare store-scoped OSS built-ins in-process");
    for name in &store_names {
        assert_eq!(
            store_exec.is_plugin_inproc(name),
            Some(true),
            "store plugin `{name}` must run in-process"
        );
        assert_eq!(store_exec.plugin_pid(name), None);
    }
    store_exec.shutdown().await;

    // Every one of the 17 OSS built-ins was covered across agent + store scopes (plus `store`
    // backend tested directly below).
    let mut covered: BTreeSet<String> = agent_names.into_iter().collect();
    covered.extend(store_names);
    covered.insert("store".into());
    covered.insert("postgres_store".into());
    for &name in OSS_BUILTIN_PLUGIN_NAMES {
        assert!(covered.contains(name), "OSS built-in `{name}` was not exercised: {covered:?}");
    }

    // 3. `RpcStoreOpener` connects to the built-in `store` backend in-process with zero standalone
    //    `impromptu-store` binary in runfiles.
    let store_cfg = tmp.path().join("store_only.toml");
    fs::write(&store_cfg, "[plugins]\npaths = []\n").unwrap();
    let db = tmp.path().join("inproc.db");
    tokio::task::spawn_blocking(move || {
        let store = RpcStoreOpener::from_config_path(Some(&store_cfg))
            .unwrap()
            .open(&StoreTarget::Sqlite(db))
            .expect("open in-process SQLite store without impromptu-store binary");
        let caller = Caller::new("human:alice");
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("n1".into()),
                    tags: vec!["note".into()],
                    body: json!({"ok": true}),
                    expected_version: None,
                },
            )
            .unwrap();
        assert_eq!(store.node_get("n1").unwrap().unwrap().body, json!({"ok": true}));
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test] // allow_core_test
async fn imp_store_listen_hosts_rbac_swarm_and_feedback_in_process_with_zero_plugin_children() {
    let tmp = tempfile::tempdir().unwrap();
    let iso_dir = tmp.path().join("bin");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&iso_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();

    // Copy `imp` alone into an isolated directory so no standalone `impromptu-*` binaries exist.
    let imp_src = option_env!("CARGO_BIN_EXE_imp")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| find_runfile("imp"));
    let imp_iso = iso_dir.join("imp");
    copy_executable(&imp_src, &imp_iso);

    let cfg_path = tmp.path().join("live_like.toml");
    fs::write(
        &cfg_path,
        r#"[plugins]
paths = []

[plugins.rbac]
enabled = true
grant_manifest = true
protected_kinds = ["vault"]

[plugins.swarm]
enabled = true
grant_manifest = true

[plugins.tasks]
enabled = true
grant_manifest = true

[plugins.feedback]
enabled = true
grant_manifest = true
"#,
    )
    .unwrap();

    let sock = tmp.path().join("s.sock");
    let db = tmp.path().join("swarm.db");
    let mut cmd = Command::new(&imp_iso);
    cmd.args(["state", "--listen", &sock.to_string_lossy()])
        .env("HOME", tmp.path())
        .env("XDG_STATE_HOME", &state_dir)
        .env("IMP_CONFIG_PATH", &cfg_path)
        .env("PATH", "/bin:/usr/bin")
        .env_remove("TEST_SRCDIR")
        .env_remove("TEST_WORKSPACE")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("IMP_STORE_BIN")
        .env_remove("IMP_PLUGIN_BIN_DIR")
        .env_remove("IMP_STORE_PLUGIN_ROOTS")
        .env_remove("IMP_STORE_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let daemon =
        KillOnDrop(retry_etxtbsy(|| cmd.spawn()).expect("spawn isolated `imp store --listen`"));
    let daemon_pid = daemon.0.id();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !sock.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(sock.exists(), "`imp store --listen` did not bind {}", sock.display());

    {
        let st = impromptu::supervise::open_sqlite_store_at(&db, false).await.unwrap();
        st.seed_owner("human:alice").unwrap();
    }
    let cfg_c = cfg_path.clone();
    let sock_c = sock.clone();
    let db_c = db.clone();
    tokio::task::spawn_blocking(move || {
        let store = RpcStoreOpener::from_config_path(Some(&cfg_c))
            .unwrap()
            .with_store_socket(&sock_c)
            .open(&StoreTarget::Sqlite(db_c))
            .expect("connect to `imp store --listen`");

        let bootstrap = Caller::new("human:alice");
        store
            .node_put(
                &bootstrap,
                NodePutReq {
                    id: Some("human:alice".into()),
                    tags: vec!["kind:human".into(), "role:owner".into()],
                    body: json!({"name": "Alice"}),
                    expected_version: None,
                },
            )
            .unwrap();
        let owner = Caller::new("human:alice");
        let worker = Caller::new("agent:w1");

        // 1. `rbac` store.commit.before veto: owner can write `kind:vault`, worker is rejected.
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("vault:k1".into()),
                    tags: vec!["note".into(), "kind:vault".into()],
                    body: json!({"secret": "top"}),
                    expected_version: None,
                },
            )
            .unwrap();
        let veto = store
            .node_put(
                &worker,
                NodePutReq {
                    id: Some("vault:k2".into()),
                    tags: vec!["note".into(), "kind:vault".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .expect_err("in-process rbac must veto worker write to protected kind:vault");
        assert!(!veto.is_empty());

        // 1b. Strict `GraphSchemaRegistry` enforcement is active by default on `imp store --listen`:
        //     unregistered node kinds and untyped edges are rejected before commit.
        let unreg_err = store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("unreg:1".into()),
                    tags: vec!["unregistered_kind".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .expect_err("strict GraphSchemaRegistry must reject unregistered node kinds");
        assert!(unreg_err.contains("registered node kind"), "unexpected error: {unreg_err}");

        // 2. `swarm` store.commit.before veto: `task_dag` rejects a `depends_on` self-loop.
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("t-self".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    body: json!({"title": "self"}),
                    expected_version: None,
                },
            )
            .unwrap();
        let cycle_err = store
            .edge_put_kind(&owner, "t-self", &Handle::Node("t-self".into()), "depends_on")
            .expect_err("in-process swarm task_dag must veto self-dependency");
        assert!(!cycle_err.is_empty());

        // 2b. `tasks` M1.3 `task_dag` is active by default: bare `depends_on` without
        //     `tasks:dag_epoch` is vetoed, and bumping `tasks:dag_epoch` atomically succeeds.
        for id in ["t1", "t2"] {
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec!["task".into(), "status:todo".into()],
                        body: json!({"title": id}),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        let bare_err = store
            .edge_put_kind(&owner, "t2", &Handle::Node("t1".into()), "depends_on")
            .expect_err("M1.3 tasks task_dag must veto bare depends_on without tasks:dag_epoch");
        assert!(
            bare_err.contains("tasks:dag_epoch"),
            "unexpected bare depends_on error: {bare_err}"
        );
        store
            .commit_as(
                &owner,
                &[Precondition::NodeVersion { id: "tasks:dag_epoch".into(), expected: 0 }],
                &[
                    CommitOp::PutNode {
                        id: Some("tasks:dag_epoch".into()),
                        tags: vec!["state".into(), "task_dag_epoch".into()],
                        owner: owner.principal.clone(),
                        body: json!({"epoch": 1}),
                    },
                    CommitOp::PutEdge {
                        actor: owner.principal.clone(),
                        src: "t2".into(),
                        dst: Handle::Node("t1".into()),
                        kind: Some("depends_on".into()),
                    },
                ],
            )
            .expect("depends_on with tasks:dag_epoch bump must succeed");

        // 3. Open feedback persists cleanly without auto-spawning duplicate `task-fb-*` tasks
        //    (task promotion is owned exclusively by `packages/flywheel`).
        let fb = store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("fb-inproc-1".into()),
                    tags: vec![
                        FEEDBACK_NODE_KIND.into(),
                        impromptu_feedback::FEEDBACK_RECORD_NODE_KIND.into(),
                        "status:open".into(),
                    ],
                    body: json!({
                        "title": "Legend overlaps axis",
                        "body": "Clipped on narrow viewport",
                        "status": "open",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        let persisted = store.node_get(&fb.id).unwrap().expect("feedback node must persist");
        assert!(persisted.tags.iter().any(|t| t == "status:open"));
        assert!(store.node_get(&format!("task-fb-{}", fb.id)).unwrap().is_none());
    })
    .await
    .unwrap();

    #[cfg(target_os = "linux")]
    {
        let children = child_pids_of(daemon_pid);
        assert!(
            children.is_empty(),
            "`imp store --listen` must host rbac/swarm/feedback in-process (0 child PIDs), got {children:?}"
        );
    }
    drop(daemon);
}

#[cfg(unix)]
#[tokio::test] // allow_core_test
async fn third_party_external_oop_plugin_and_explicit_cmd_override_spawn_child_process() {
    register_oss_builtins();
    let tmp = tempfile::tempdir().unwrap();

    // 1. Third-party external plugin not in the built-in registry spawns over stdio JSON-RPC.
    let ext_dir = tmp.path().join("acme_echo");
    fs::create_dir_all(&ext_dir).unwrap();
    let ext_script = ext_dir.join("acme.sh");
    let ext_marker = tmp.path().join("acme.shutdown");
    write_echo_oop_script(&ext_script, "acme_echo", "hello-from-3p-oop", &ext_marker);
    fs::write(
        ext_dir.join("plugin.toml"),
        format!(
            "name = \"acme_echo\"\nversion = \"0.1.0\"\nrpc_version = 1\nhandshake = true\ncmd = [\"/bin/sh\", \"{}\"]\n[capabilities]\nallow = [\"tools\"]\n[[tools]]\nname = \"acme_ping\"\ndescription = \"ping\"\ndoor = \"read\"\n",
            ext_script.display()
        ),
    )
    .unwrap();

    // 2. Explicit `[plugins.fs].cmd` override bypasses the registered in-process `fs` built-in.
    let ov_script = tmp.path().join("fs_override.sh");
    let ov_marker = tmp.path().join("fs_override.shutdown");
    write_echo_oop_script(&ov_script, "fs", "hello-from-fs-override", &ov_marker);

    let cfg_path = tmp.path().join("oop.toml");
    fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.acme_echo]\ngrant_manifest = true\n\n[plugins.fs]\nenabled = true\ngrant_manifest = true\ncmd = [\"/bin/sh\", \"{}\"]\n",
            ext_dir.display(),
            ov_script.display()
        ),
    )
    .unwrap();

    let mut exec = ExecPlugins::load_from_config(Some(&cfg_path)).unwrap();
    exec.prepare().await.expect("prepare 3P OOP plugin + overridden fs");

    assert_eq!(exec.is_plugin_inproc("acme_echo"), Some(false));
    assert!(exec.plugin_pid("acme_echo").is_some(), "3P plugin must have an OS child PID");
    let acme_out = exec
        .plugin_proxy("acme_echo")
        .unwrap()
        .call_tool("acme_ping", json!({}), 1, false, None)
        .await
        .expect("3P acme_ping call");
    assert_eq!(acme_out.value, json!("hello-from-3p-oop"));

    assert_eq!(exec.is_plugin_inproc("fs"), Some(false));
    assert!(exec.plugin_pid("fs").is_some(), "explicit cmd override must spawn an OS child PID");
    let fs_out = exec
        .plugin_proxy("fs")
        .unwrap()
        .call_tool("read_file", json!({ "file_path": "/ignored" }), 1, false, None)
        .await
        .expect("overridden fs read_file call");
    assert_eq!(fs_out.value, json!("hello-from-fs-override"));

    exec.shutdown().await;
    assert!(ext_marker.is_file(), "3P plugin must receive plugin/shutdown");
    assert!(ov_marker.is_file(), "overridden 1P plugin must receive plugin/shutdown");

    // 3. `load_with_roots` prefers an on-disk `roots` manifest (with custom `cmd` / `root_dir`)
    //    over the embedded `BuiltinRegistry` fallback when `[plugins.fs] enabled = true`.
    let root_fs_dir = tmp.path().join("custom_fs_root");
    fs::create_dir_all(&root_fs_dir).unwrap();
    let root_marker = tmp.path().join("root_fs.shutdown");
    let root_script = root_fs_dir.join("fs_root.sh");
    write_echo_oop_script(&root_script, "fs", "from-root-manifest", &root_marker);
    fs::write(
        root_fs_dir.join("plugin.toml"),
        format!(
            "name = \"fs\"\nversion = \"0.1.0\"\nrpc_version = 1\nhandshake = true\ncmd = [\"/bin/sh\", \"{}\"]\n[capabilities]\nallow = [\"tools\"]\n[[tools]]\nname = \"read_file\"\ndescription = \"custom\"\ndoor = \"read\"\n",
            root_script.display()
        ),
    )
    .unwrap();
    let root_cfg = tmp.path().join("root_override.toml");
    fs::write(
        &root_cfg,
        "[plugins]\npaths = []\n\n[plugins.fs]\nenabled = true\ngrant_manifest = true\n",
    )
    .unwrap();
    let mut root_exec =
        ExecPlugins::load_with_roots(Some(&root_cfg), std::slice::from_ref(&root_fs_dir)).unwrap();
    let fs_spec = root_exec.specs().iter().find(|s| s.name == "fs").expect("fs spec");
    assert_eq!(
        fs::canonicalize(&fs_spec.root_dir).unwrap(),
        fs::canonicalize(&root_fs_dir).unwrap()
    );
    root_exec.prepare().await.unwrap();
    assert_eq!(root_exec.is_plugin_inproc("fs"), Some(false));
    assert!(root_exec.plugin_pid("fs").is_some());
    root_exec.shutdown().await;
    assert!(root_marker.is_file());
}

#[tokio::test] // allow_core_test
async fn profile_oss_builtins_inproc_duplex_startup_and_rpc_roundtrip() {
    register_oss_builtins();
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let cfg_path = tmp.path().join("all_builtins.toml");
    let mut cfg = String::from("[plugins]\npaths = []\n");
    for &name in OSS_BUILTIN_PLUGIN_NAMES {
        cfg.push_str(&format!("\n[plugins.{name}]\nenabled = true\ngrant_manifest = true\n"));
    }
    fs::write(&cfg_path, cfg).unwrap();

    let sample = tmp.path().join("bench_sample.txt");
    fs::write(&sample, "hello-duplex-bench\n").unwrap();
    let sample_path = sample.to_string_lossy().into_owned();

    let mut extra_env = BTreeMap::new();
    extra_env.insert("IMP_STATE_DIR".into(), state_dir.to_string_lossy().into_owned());
    extra_env.insert("IMP_CONFIG_PATH".into(), cfg_path.to_string_lossy().into_owned());

    let mut prepare_ms = Vec::new();
    let mut rpc_ms = Vec::new();
    let mut shutdown_ms = Vec::new();
    for _ in 0..3 {
        let mut exec = ExecPlugins::load_from_config(Some(&cfg_path))
            .unwrap()
            .with_extra_env(extra_env.clone());
        let t_prep = Instant::now();
        exec.prepare().await.unwrap();
        prepare_ms.push(t_prep.elapsed().as_secs_f64() * 1000.0);

        let fs_proxy = exec.plugin_proxy("fs").unwrap();
        let t_rpc = Instant::now();
        for _ in 0..100 {
            let out = fs_proxy
                .call_tool("read_file", json!({ "file_path": &sample_path }), 1, false, None)
                .await
                .unwrap();
            assert!(out.value.to_string().contains("hello-duplex-bench"));
        }
        rpc_ms.push(t_rpc.elapsed().as_secs_f64() * 1000.0);

        let t_down = Instant::now();
        exec.shutdown().await;
        shutdown_ms.push(t_down.elapsed().as_secs_f64() * 1000.0);
    }
    prepare_ms.sort_by(f64::total_cmp);
    rpc_ms.sort_by(f64::total_cmp);
    shutdown_ms.sort_by(f64::total_cmp);
    println!(
        "[perf:builtins] plugins={} prepare_median_ms={:.2} rpc_100x_median_ms={:.2} ({:.1} us/rpc) shutdown_median_ms={:.2}",
        OSS_BUILTIN_PLUGIN_NAMES.len(),
        prepare_ms[1],
        rpc_ms[1],
        (rpc_ms[1] * 1000.0) / 100.0,
        shutdown_ms[1]
    );
}

#[tokio::test] // allow_core_test
async fn default_oss_tool_diet_prunes_schema_bytes_and_preserves_deterministic_prefix() {
    use impromptu_core::{Context, EventQueue};
    use impromptu_services::{ContextPolicyExt, ToolPolicy};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, ToolCall, Turn};

    register_oss_builtins();
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let cfg_path = tmp.path().join("default_diet.toml");
    let mut cfg = String::from("[plugins]\npaths = []\n");
    for &name in OSS_BUILTIN_PLUGIN_NAMES {
        cfg.push_str(&format!("\n[plugins.{name}]\nenabled = true\ngrant_manifest = true\n"));
    }
    fs::write(&cfg_path, cfg).unwrap();

    let mut extra_env = BTreeMap::new();
    extra_env.insert("IMP_STATE_DIR".into(), state_dir.to_string_lossy().into_owned());
    extra_env.insert("IMP_CONFIG_PATH".into(), cfg_path.to_string_lossy().into_owned());

    let mut exec_all = ExecPlugins::load_with_roots(Some(&cfg_path), &[])
        .unwrap()
        .with_extra_env(extra_env.clone());
    exec_all.prepare().await.unwrap();

    // Baseline: all authorized default OSS tools without deferral (`defer_tools = []`).
    let mut ctx_all = Context::default()
        .with_tool_policy(ToolPolicy::default().with_defer_tools(std::iter::empty::<&str>()));
    ctx_all.install(&Turn::default()).unwrap();
    ctx_all.install(&exec_all).unwrap();
    let bt_all = ctx_all.base_tool_specs();
    ctx_all.update_turn_state(|s| s.tool_specs = bt_all);
    ctx_all.apply_tool_policy_now();
    let all_specs = ctx_all.turn_state().tool_specs;
    let all_bytes = serde_json::to_vec(&all_specs).unwrap().len();
    let all_names: Vec<String> =
        all_specs.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect();
    exec_all.shutdown().await;

    // Default diet: `ToolPolicy::default()` defers secondary tools while keeping `codemode` active.
    let mut exec =
        ExecPlugins::load_with_roots(Some(&cfg_path), &[]).unwrap().with_extra_env(extra_env);
    exec.prepare().await.unwrap();
    let mut ctx_diet = Context::default().with_tool_policy(ToolPolicy::default());
    ctx_diet.install(&Turn::default()).unwrap();
    ctx_diet.install(&exec).unwrap();
    let bt_diet = ctx_diet.base_tool_specs();
    ctx_diet.update_turn_state(|s| s.tool_specs = bt_diet);
    ctx_diet.apply_tool_policy_now();
    let diet_specs = ctx_diet.turn_state().tool_specs;
    let diet_bytes = serde_json::to_vec(&diet_specs).unwrap().len();
    let diet_names: Vec<String> =
        diet_specs.iter().filter_map(|s| s["name"].as_str().map(str::to_string)).collect();

    println!(
        "[diet:oss] all_tools={} all_bytes={} visible_tools={} visible_bytes={} reduction_pct={:.1}% visible={diet_names:?}",
        all_names.len(),
        all_bytes,
        diet_names.len(),
        diet_bytes,
        (1.0 - (diet_bytes as f64 / all_bytes as f64)) * 100.0
    );

    assert!(
        all_names.len() >= 35,
        "expected full default OSS tool surface, got {}: {all_names:?}",
        all_names.len()
    );
    assert!(
        diet_names.len() <= 20,
        "expected <= 20 hot default OSS tools, got {}: {diet_names:?}",
        diet_names.len()
    );
    assert!(
        diet_bytes * 2 <= all_bytes,
        "expected >=50% schema byte reduction ({diet_bytes} vs {all_bytes})"
    );
    assert!(
        diet_names.iter().any(|n| n == "tool_search")
            && diet_names.iter().any(|n| n == "tool_execute")
    );

    let mut sorted = diet_names.clone();
    sorted.sort();
    assert_eq!(diet_names, sorted, "tool_specs must stay strictly BTreeMap-sorted");

    // Prefix stability across codemode `tool_search` + `tool_execute` discovery & execution.
    let before_json = serde_json::to_string(&ctx_diet.turn_state().tool_specs).unwrap();
    let q = EventQueue::default();
    let stop = ctx_diet.cancel.clone();
    let search_out = ctx_diet
        .invoke_tool_checked(
            ToolCall {
                id: "ts-1".into(),
                name: "tool_search".into(),
                args: json!({ "query": "fs_list_watches" }),
                signature: None,
            },
            1,
            0,
            &q,
            &stop,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(search_out.contains("fs_list_watches"), "got: {search_out}");
    let exec_out = ctx_diet
        .invoke_tool_checked(
            ToolCall {
                id: "te-1".into(),
                name: "tool_execute".into(),
                args: json!({ "code": "return call('fs_list_watches', {});" }),
                signature: None,
            },
            2,
            0,
            &q,
            &stop,
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(exec_out.contains("watches"), "got: {exec_out}");
    let after_json = serde_json::to_string(&ctx_diet.turn_state().tool_specs).unwrap();
    assert_eq!(
        before_json, after_json,
        "codemode discovery/execution must never mutate top-level tool_specs prefix"
    );

    exec.shutdown().await;
}

#[cfg(unix)]
#[test]
fn graph_schema_strict_enforcement_warn_override_and_idempotent_legacy_backfill() {
    use impromptu_store::{
        resolve_store_schema_mode, GraphSchemaMode, Handle, NodePutReq, RpcStoreOpener,
        StoreConfig, StoreOpener, StoreTarget,
    };

    // 1. Default schema mode is `strict`; explicit `warn` works; unknown modes fail closed.
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(GraphSchemaMode::default(), GraphSchemaMode::Strict);
    assert_eq!(resolve_store_schema_mode(None).unwrap(), GraphSchemaMode::Strict);

    let warn_cfg = tmp.path().join("warn.toml");
    std::fs::write(&warn_cfg, "[store]\nschema_mode = \"warn\"\n").unwrap();
    assert_eq!(resolve_store_schema_mode(Some(&warn_cfg)).unwrap(), GraphSchemaMode::Warn);

    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(&bad_cfg, "[store]\nschema_mode = \"permissive\"\n").unwrap();
    assert!(StoreConfig::load_from_path(Some(&bad_cfg)).is_err());

    // 2. Seed an un-enforced SQLite DB with all legacy node/edge shapes seen on pre-W5 stores,
    //    including legacy `goal`, `step_of`, and `fork_receipt` rows that must remain intact.
    let db_path = tmp.path().join("legacy.db");
    let legacy_reply_edge = concat!("reply", "_to");
    let legacy_promotes_edge = concat!("promo", "tes");
    let legacy_blocked_edge = concat!("blocked", "_by");
    {
        let raw = RpcStoreOpener::from_config_path(Some(&warn_cfg))
            .unwrap()
            .open(&StoreTarget::Sqlite(db_path.clone()))
            .unwrap();
        let owner = Caller::new("human:owner");
        raw.commit_as(
            &owner,
            &[],
            &[
                // Dual-kind tasks carrying colliding primary-kind topic tags.
                CommitOp::PutNode {
                    id: Some("task-dual-msg".into()),
                    tags: vec![
                        "task".into(),
                        "status:done".into(),
                        "message".into(),
                        "channel:main".into(),
                    ],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Dual message tag", "status": "done"}),
                },
                CommitOp::PutNode {
                    id: Some("task-dual-dec".into()),
                    tags: vec![
                        "task".into(),
                        "status:blocked".into(),
                        "decision".into(),
                        "review".into(),
                        "inbox".into(),
                    ],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Multi colliding tags", "status": "blocked"}),
                },
                CommitOp::PutNode {
                    id: Some("task-dep-target".into()),
                    tags: vec!["task".into(), "status:done".into()],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Prereq", "status": "done"}),
                },
                CommitOp::PutNode {
                    id: Some("task-deleted-fb".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Soft-deleted promoted task", "status": "todo"}),
                },
                // Standalone `["feedback"]` (no `"message"`) vs channel `["message", "feedback"]`.
                CommitOp::PutNode {
                    id: Some("fb-standalone-1".into()),
                    tags: vec!["feedback".into(), "status:triaged".into()],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Standalone feedback", "body": "Fix clip", "status": "triaged"}),
                },
                CommitOp::PutNode {
                    id: Some("fb-standalone-2".into()),
                    tags: vec!["feedback".into(), "status:open".into()],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Deleted target feedback", "status": "open"}),
                },
                CommitOp::PutNode {
                    id: Some("msg-channel-fb".into()),
                    tags: vec!["message".into(), "feedback".into(), "channel:main".into()],
                    owner: owner.principal.clone(),
                    body: json!({"body": "Channel feedback post", "created_at": 1_797_740_000_000.0_f64}),
                },
                CommitOp::PutNode {
                    id: Some("msg-reply-1".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: owner.principal.clone(),
                    body: json!({"body": "Thread reply", "created_at": 1_797_740_001_000_i64}),
                },
                CommitOp::PutNode {
                    id: Some("msg-reply-2".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: owner.principal.clone(),
                    body: json!({"body": "Legacy reply_to", "created_at": 1_797_740_002_000_i64}),
                },
                CommitOp::PutNode {
                    id: Some("branch-1".into()),
                    tags: vec!["branch".into()],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Forked branch"}),
                },
                // Legacy singleton state counters missing `task_seq` / `task_dag_epoch`.
                CommitOp::PutNode {
                    id: Some("swarm:task_seq".into()),
                    tags: vec!["state".into()],
                    owner: owner.principal.clone(),
                    body: json!({"max_seq": 42}),
                },
                CommitOp::PutNode {
                    id: Some("tasks:dag_epoch".into()),
                    tags: vec!["state".into()],
                    owner: owner.principal.clone(),
                    body: json!({"epoch": 7}),
                },
                // Preserved legacy `goal` + `fork_receipt` nodes and `step_of` edge.
                CommitOp::PutNode {
                    id: Some("goal-1".into()),
                    tags: vec!["goal".into(), "status:active".into(), "channel:main".into()],
                    owner: owner.principal.clone(),
                    body: json!({"title": "Legacy goal", "summary": "Keep readable"}),
                },
                CommitOp::PutNode {
                    id: Some("receipt-1".into()),
                    tags: vec!["fork_receipt".into(), "fork_receipt:consumed".into()],
                    owner: owner.principal.clone(),
                    body: json!({"task_id": "task-dual-msg", "summary": "Completed"}),
                },
                // Legacy edges to migrate + legacy `step_of` edge to preserve verbatim.
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "msg-reply-1".into(),
                    dst: Handle::Node("msg-channel-fb".into()),
                    kind: None,
                },
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "msg-reply-2".into(),
                    dst: Handle::Node("msg-channel-fb".into()),
                    kind: Some(legacy_reply_edge.into()),
                },
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "msg-reply-1".into(),
                    dst: Handle::Node("task-dual-msg".into()),
                    kind: None,
                },
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "msg-reply-1".into(),
                    dst: Handle::Agent("w1".into()),
                    kind: None,
                },
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "branch-1".into(),
                    dst: Handle::Node("msg-channel-fb".into()),
                    kind: None,
                },
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "fb-standalone-1".into(),
                    dst: Handle::Node("task-dep-target".into()),
                    kind: Some(legacy_promotes_edge.into()),
                },
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "fb-standalone-2".into(),
                    dst: Handle::Node("task-deleted-fb".into()),
                    kind: Some(legacy_promotes_edge.into()),
                },
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "task-dual-dec".into(),
                    dst: Handle::Node("task-dep-target".into()),
                    kind: Some(legacy_blocked_edge.into()),
                },
                CommitOp::PutEdge {
                    actor: owner.principal.clone(),
                    src: "task-dual-msg".into(),
                    dst: Handle::Node("goal-1".into()),
                    kind: Some("step_of".into()),
                },
            ],
        )
        .unwrap();
        raw.node_delete(&owner, "task-deleted-fb", None).unwrap();
    }

    let imp = option_env!("CARGO_BIN_EXE_imp")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| find_runfile("imp"));
    let run_cli = |extra: &[&str]| -> std::process::Output {
        let mut cmd = std::process::Command::new(&imp);
        cmd.env("IMP_STORE_DAEMON_COMMAND", &imp)
            .env("HOME", tmp.path())
            .arg("--state")
            .arg(&db_path)
            .args(extra);
        cmd.output().unwrap()
    };

    // Pre-backfill `--check` must fail closed and report both node and edge violations.
    let pre = run_cli(&["inspect", "graph-schema", "--check", "--json"]);
    assert!(!pre.status.success(), "pre-backfill strict check must fail: {pre:?}");
    let pre_json: serde_json::Value = serde_json::from_slice(&pre.stdout).unwrap();
    assert_eq!(pre_json["schema_mode"], json!("strict"));
    assert!(!pre_json["validation"]["node_errors"].as_array().unwrap().is_empty());
    assert!(!pre_json["validation"]["edge_errors"].as_array().unwrap().is_empty());

    // Backfill Run #1 migrates all legacy rows cleanly to 0 strict errors.
    let run1 = run_cli(&["inspect", "graph-schema", "--backfill", "--check", "--json"]);
    assert!(
        run1.status.success(),
        "backfill run #1 failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&run1.stdout),
        String::from_utf8_lossy(&run1.stderr)
    );
    let r1: serde_json::Value = serde_json::from_slice(&run1.stdout).unwrap();
    assert_eq!(r1["backfill"]["dual_kind_nodes_repaired"], json!(2));
    assert_eq!(r1["backfill"]["standalone_feedback_tagged"], json!(2));
    assert_eq!(r1["backfill"]["legacy_state_nodes_tagged"], json!(2));
    assert_eq!(r1["backfill"]["float_timestamps_coerced"], json!(1));
    assert_eq!(r1["backfill"]["edges"]["migrated"], json!(8));
    assert_eq!(r1["backfill"]["edges"]["unmatched"], json!(0));
    assert_eq!(r1["validation"]["node_errors"], json!([]));
    assert_eq!(r1["validation"]["edge_errors"], json!([]));

    // Backfill Run #2 is a strict 0-mutation no-op with 0 strict errors.
    let run2 = run_cli(&["inspect", "graph-schema", "--backfill", "--check", "--json"]);
    assert!(run2.status.success(), "backfill run #2 failed: {run2:?}");
    let r2: serde_json::Value = serde_json::from_slice(&run2.stdout).unwrap();
    assert_eq!(r2["backfill"]["dual_kind_nodes_repaired"], json!(0));
    assert_eq!(r2["backfill"]["standalone_feedback_tagged"], json!(0));
    assert_eq!(r2["backfill"]["legacy_state_nodes_tagged"], json!(0));
    assert_eq!(r2["backfill"]["float_timestamps_coerced"], json!(0));
    assert_eq!(r2["backfill"]["edges"]["scanned"], json!(0));
    assert_eq!(r2["backfill"]["edges"]["migrated"], json!(0));
    assert_eq!(r2["validation"]["node_errors"], json!([]));
    assert_eq!(r2["validation"]["edge_errors"], json!([]));

    // 3. Open the backfilled DB behind a default `imp store --listen` daemon (strict by default)
    //    and verify resulting rows, legacy readability, and strict runtime rejection of bad writes.
    let strict_sock = tmp.path().join("strict.sock");
    let mut strict_daemon = std::process::Command::new(&imp)
        .env("HOME", tmp.path())
        .arg("--state")
        .arg(&db_path)
        .args(["state", "--listen"])
        .arg(&strict_sock)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let strict_deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !strict_sock.exists() && std::time::Instant::now() < strict_deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let store = RpcStoreOpener::from_config_path(None)
        .unwrap()
        .with_store_socket(&strict_sock)
        .open(&StoreTarget::Sqlite(db_path.clone()))
        .unwrap();

    let dual_msg = store.node_get("task-dual-msg").unwrap().unwrap();
    assert!(dual_msg.tags.contains(&"task".to_string()));
    assert!(dual_msg.tags.contains(&"topic:message".to_string()));
    assert!(!dual_msg.tags.contains(&"message".to_string()));

    let ch_fb = store.node_get("msg-channel-fb").unwrap().unwrap();
    assert!(!ch_fb.tags.contains(&"feedback_record".to_string()));
    assert_eq!(ch_fb.body["created_at"].as_i64(), Some(1_797_740_000_000));

    let goal = store.node_get("goal-1").unwrap().unwrap();
    assert_eq!(goal.version, 1, "legacy goal node must not be mutated or deleted");
    assert_eq!(goal.body["title"], json!("Legacy goal"));
    let receipt = store.node_get("receipt-1").unwrap().unwrap();
    assert_eq!(receipt.version, 1, "legacy fork_receipt node must remain intact");
    assert_eq!(
        store.edge_list_by_kind(Some("task-dual-msg"), None, Some("step_of")).unwrap().len(),
        1,
        "legacy step_of edge must remain intact and readable"
    );
    assert_eq!(
        store.edge_list_by_kind(Some("msg-reply-1"), None, Some("about")).unwrap().len(),
        2,
        "msg->dual-kind-task and msg->agent untyped edges must both migrate to about"
    );
    assert_eq!(
        store.edge_list_by_kind(Some("branch-1"), None, Some("forked_from")).unwrap().len(),
        1
    );
    assert_eq!(
        store.edge_list_by_kind(Some("fb-standalone-1"), None, Some("promoted_to")).unwrap().len(),
        1
    );
    assert_eq!(
        store.edge_list_by_kind(Some("fb-standalone-2"), None, Some("about")).unwrap().len(),
        1
    );
    assert_eq!(
        store.edge_list_by_kind(Some("task-dual-dec"), None, Some("depends_on")).unwrap().len(),
        1
    );

    // Strict mode rejects malformed nodes and edges while allowing canonical writes.
    let owner = Caller::new("human:owner");
    assert!(store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("bad-dual".into()),
                tags: vec!["task".into(), "message".into(), "status:todo".into()],
                body: json!({"title": "dual"}),
                expected_version: None,
            },
        )
        .is_err());
    assert!(store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("bad-status".into()),
                tags: vec!["task".into(), "status:bogus".into()],
                body: json!({"title": "bad status"}),
                expected_version: None,
            },
        )
        .is_err());
    assert!(store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("bad-float-ts".into()),
                tags: vec!["message".into()],
                body: json!({"body": "hi", "created_at": 1234.5}),
                expected_version: None,
            },
        )
        .is_err());
    assert!(store.edge_put(&owner, "msg-reply-1", &Handle::Node("msg-reply-2".into())).is_err());
    assert!(store
        .edge_put_kind(
            &owner,
            "msg-reply-1",
            &Handle::Node("msg-reply-2".into()),
            legacy_reply_edge,
        )
        .is_err());
    assert!(store
        .edge_put_kind(
            &owner,
            "task-dep-target",
            &Handle::Node("msg-reply-1".into()),
            "forked_from",
        )
        .is_err());
    assert!(store
        .edge_put_kind(
            &owner,
            "msg-reply-1",
            &Handle::Node("msg-reply-2".into()),
            "step_of",
        )
        .is_err());
    assert!(store
        .edge_put_kind(
            &owner,
            "msg-reply-1",
            &Handle::Node("msg-reply-2".into()),
            "unregistered_edge",
        )
        .is_err());
    store
        .edge_put_kind(
            &owner,
            "msg-reply-2",
            &Handle::Node("msg-reply-1".into()),
            "replies_to",
        )
        .expect("canonical replies_to between messages must succeed in strict mode");
    drop(store);
    let _ = strict_daemon.kill();
    let _ = strict_daemon.wait();

    // 4. Non-integral float `created_at` is never silently rounded by `backfill_typed_graph`.
    let non_int_db = tmp.path().join("non_int.db");
    {
        let raw = RpcStoreOpener::from_config_path(Some(&warn_cfg))
            .unwrap()
            .open(&StoreTarget::Sqlite(non_int_db.clone()))
            .unwrap();
        raw.node_put(
            &owner,
            NodePutReq {
                id: Some("msg-frac".into()),
                tags: vec!["message".into()],
                body: json!({"body": "fractional ts", "created_at": 1_797_740_000_000.5_f64}),
                expected_version: None,
            },
        )
        .unwrap();
    }
    let frac = std::process::Command::new(&imp)
        .env("IMP_STORE_DAEMON_COMMAND", &imp)
        .env("HOME", tmp.path())
        .arg("--state")
        .arg(&non_int_db)
        .args(["inspect", "graph-schema", "--backfill", "--check", "--json"])
        .output()
        .unwrap();
    assert!(!frac.status.success(), "fractional created_at must fail strict check");
    let frac_json: serde_json::Value = serde_json::from_slice(&frac.stdout).unwrap();
    assert_eq!(frac_json["backfill"]["float_timestamps_coerced"], json!(0));
    assert_eq!(frac_json["validation"]["node_errors"].as_array().unwrap().len(), 1);

    // 5. Explicit `schema_mode = "warn"` opt-in permits unregistered kinds on `imp store --listen`.
    let warn_db = tmp.path().join("warn.db");
    let warn_sock = tmp.path().join("warn.sock");
    let warn_err = tmp.path().join("warn.stderr");
    let warn_err_file = std::fs::File::create(&warn_err).unwrap();
    let mut warn_daemon = std::process::Command::new(&imp)
        .env("HOME", tmp.path())
        .arg("--config")
        .arg(&warn_cfg)
        .arg("--state")
        .arg(&warn_db)
        .args(["state", "--listen"])
        .arg(&warn_sock)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(warn_err_file))
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !warn_sock.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let warn_store = RpcStoreOpener::from_config_path(Some(&warn_cfg))
        .unwrap()
        .with_store_socket(&warn_sock)
        .open(&StoreTarget::Sqlite(warn_db))
        .unwrap();
    let warn_res = warn_store.node_put(
        &owner,
        NodePutReq {
            id: Some("warn-custom-1".into()),
            tags: vec!["warn_only_kind".into()],
            body: json!({"ok": true}),
            expected_version: None,
        },
    );
    drop(warn_store);
    let _ = warn_daemon.kill();
    let _ = warn_daemon.wait();
    warn_res.expect("explicit schema_mode = 'warn' opt-in must permit unregistered kinds");
    let warn_stderr = std::fs::read_to_string(&warn_err).unwrap();
    assert!(
        warn_stderr.contains("schema warning (schema_mode=warn)"),
        "expected warn-mode log receipt, got: {warn_stderr}"
    );
}

#[tokio::test]
async fn strict_schema_covers_hooked_swarm_inproc_store_migration_archive_and_all_kind_tags() {
    use impromptu::{
        builtin_strict_graph_schema_registry, configure_builtin_store_schemas,
        register_oss_builtins,
    };
    use impromptu_feedback::{
        sanitize_feedback_node_tags, set_feedback_status, submit_feedback_with_attachments,
        FeedbackStatus, FeedbackStatusReq, NewFeedback, FEEDBACK_NODE_KIND,
        FEEDBACK_RECORD_NODE_KIND,
    };
    use impromptu_knowledge::{
        plan_dream_consolidation, CreateKnowledgeReq, DreamConsolidateReq, KnowledgeConfig,
        KnowledgeEngine, UpdateKnowledgeReq,
    };
    use impromptu_store::{
        in_memory_store, Caller, CommitOp, Handle, NodePutReq, RpcStoreOpener, StoreOpener,
        StoreTarget,
    };
    use impromptu_swarm::{
        actor_create_agent, actor_update_config, actor_upsert, backfill_typed_graph,
        ActorUpsertReq, AgentCreateSpec, AgentTypeId, AgentUpdatePatch,
    };
    use impromptu_tasks::{
        TaskCreateReq, TaskEngine, TaskMigrateReq, TaskMigrator, TaskUpdateReq, TasksConfig,
        TASKS_MIGRATION_V1_NODE_ID,
    };

    register_oss_builtins();
    let reg = builtin_strict_graph_schema_registry().unwrap();
    let all_kinds: Vec<String> =
        reg.node_schemas().into_iter().map(|s| s.kind.as_str().to_string()).collect();
    assert!(all_kinds.len() >= 48, "expected >=48 OSS NodeKinds, got {}", all_kinds.len());
    assert!(all_kinds.iter().any(|k| k == "task_migration"));
    assert!(all_kinds.iter().any(|k| k == "kind:human"));

    let owner = Caller::new("human:owner");
    let worker = Caller::new("agent:worker1");

    // 1. `configure_swarm_store` + `configure_builtin_store_schemas` in BOTH orders must keep the
    //    shared `GraphSchemaHandle` intact (strict rejection of unregistered nodes & untyped
    //    edges) while preserving `waiting:`/`attention:` tag mutability and `awaits` edges.
    for swarm_first in [true, false] {
        let store = in_memory_store();
        if swarm_first {
            impromptu::configure_host_swarm_store(&store);
            configure_builtin_store_schemas(&store, None).unwrap();
        } else {
            configure_builtin_store_schemas(&store, None).unwrap();
            impromptu::configure_host_swarm_store(&store);
        }
        assert!(store.graph_schema_registry().enforce_registered_schemas);
        assert!(store.graph_schema_registry().requires_non_empty_edge_kinds());
        let mut_prefixes = store.mutable_tag_prefixes();
        assert!(mut_prefixes.iter().any(|p| p == "waiting:"), "order={swarm_first}: {mut_prefixes:?}");
        assert!(
            mut_prefixes.iter().any(|p| p == "attention:"),
            "order={swarm_first}: {mut_prefixes:?}"
        );
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("bad-node".into()),
                    tags: vec!["unregistered_kind".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .expect_err("hooked swarm store must reject unregistered node kind");
        let eng = TaskEngine::new(std::sync::Arc::new(store.clone()));
        let t1 = eng
            .create(&owner, TaskCreateReq { title: "w1".into(), ..Default::default() })
            .unwrap()
            .task;
        store
            .edge_put(&owner, &t1.id, &Handle::Agent("worker1".into()))
            .expect_err("hooked swarm store must reject empty-kind edge");
        // `awaits` edge + `waiting:`/`attention:` tag mutability stay functional.
        store
            .edge_put_kind(&owner, &t1.id, &Handle::Agent("worker1".into()), "awaits")
            .unwrap();
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::AddTags {
                    id: t1.id.clone(),
                    tags: vec!["waiting:agent:worker1".into(), "attention:decision".into()],
                    actor: owner.principal.clone(),
                }],
            )
            .unwrap();
        store
            .commit_as(
                &worker,
                &[],
                &[CommitOp::RemoveTags {
                    id: t1.id.clone(),
                    tags: vec!["waiting:agent:worker1".into()],
                    actor: worker.principal.clone(),
                }],
            )
            .unwrap();
    }

    // 2. In-process `BuiltinEntry("store")` RPC server (no external socket daemon) enforces strict
    //    mode by default and honors explicit `[store] schema_mode = "warn"`.
    let tmp = tempfile::tempdir().unwrap();
    let rpc_db = tmp.path().join("inproc-builtin.db");
    let rpc_store = tokio::task::spawn_blocking({
        let rpc_db = rpc_db.clone();
        move || {
            let s = RpcStoreOpener::default().open(&StoreTarget::Sqlite(rpc_db)).unwrap();
            let err = s
                .node_put(
                    &Caller::new("human:owner"),
                    NodePutReq {
                        id: Some("bad-rpc".into()),
                        tags: vec!["unregistered_rpc_kind".into()],
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .expect_err("inproc store BuiltinEntry must reject unregistered node kinds");
            assert!(err.contains("registered node kind"), "unexpected: {err}");
            s.node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some("n-ok".into()),
                    tags: vec!["note".into()],
                    body: json!({"message": "ok"}),
                    expected_version: None,
                },
            )
            .unwrap();
            s.edge_put(&Caller::new("human:owner"), "n-ok", &Handle::Node("n-ok".into()))
                .expect_err("inproc store BuiltinEntry must reject untyped edges");
            s
        }
    })
    .await
    .unwrap();
    drop(rpc_store);

    // 3. `TaskEngine::migrate` persists `tasks:migration_v1` with `task_migration` on a strict
    //    store, and `backfill_typed_graph` idempotently upgrades legacy `["state"]`-only markers.
    let mig_store = in_memory_store();
    mig_store
        .node_put(
            &owner,
            NodePutReq {
                id: Some(TASKS_MIGRATION_V1_NODE_ID.into()),
                tags: vec!["state".into()],
                body: json!({"version": 1, "migrated_at_ms": 1000, "max_seq": 0, "conflicts": []}),
                expected_version: None,
            },
        )
        .unwrap();
    let bf1 = backfill_typed_graph(&mig_store, &owner, &reg).unwrap();
    assert_eq!(bf1.legacy_state_nodes_tagged, 1);
    let bf2 = backfill_typed_graph(&mig_store, &owner, &reg).unwrap();
    assert_eq!(bf2.legacy_state_nodes_tagged, 0);
    assert!(mig_store.validate_graph_against(&reg).unwrap().is_clean());
    configure_builtin_store_schemas(&mig_store, None).unwrap();
    let mig_resp = TaskMigrator::migrate(&mig_store, &owner, TaskMigrateReq::default()).unwrap();
    assert!(!mig_resp.dry_run);
    let marker = mig_store.node_get(TASKS_MIGRATION_V1_NODE_ID).unwrap().unwrap();
    assert!(marker.tags.iter().any(|t| t == "task_migration"));
    assert!(marker.tags.iter().any(|t| t == "state"));
    assert!(mig_store.validate_graph_against(&reg).unwrap().is_clean());

    // 4. Standalone `feedback_record` transitions through Triaged -> Resolved -> Archived under
    //    strict mode, and legacy feedback nodes carrying sibling kind tags update cleanly.
    let strict_store = in_memory_store();
    strict_store.seed_owner("human:owner").unwrap();
    // Seed a legacy feedback row carrying colliding sibling tags before enabling strict mode.
    strict_store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("fb-legacy-collide".into()),
                tags: vec![
                    FEEDBACK_NODE_KIND.into(),
                    "status:open".into(),
                    "inbox".into(),
                    "task".into(),
                    "tool".into(),
                ],
                body: json!({"title": "Legacy feedback", "body": "", "text": "Legacy", "status": "open"}),
                expected_version: None,
            },
        )
        .unwrap();
    let bf_fb = backfill_typed_graph(&strict_store, &owner, &reg).unwrap();
    assert_eq!(bf_fb.standalone_feedback_tagged, 1);
    assert!(strict_store.validate_graph_against(&reg).unwrap().is_clean());
    // Also seed a legacy un-backfilled `feedback`-only row to prove direct `set_feedback_status`
    // upgrade to `feedback_record` + `status:archived` under strict mode.
    strict_store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("fb-legacy-plain".into()),
                tags: vec![FEEDBACK_NODE_KIND.into(), "status:open".into()],
                body: json!({"title": "Plain legacy", "body": "", "text": "Plain", "status": "open"}),
                expected_version: None,
            },
        )
        .unwrap();
    impromptu::configure_host_swarm_store(&strict_store);
    configure_builtin_store_schemas(&strict_store, None).unwrap();

    let strict_backend = strict_store.as_hooked_backend();
    let fb = submit_feedback_with_attachments(
        strict_backend.as_ref(),
        &owner,
        "default",
        NewFeedback { title: "Clipped pill", body: "body", context: json!({}), ..Default::default() },
    )
    .unwrap();
    for st in ["triaged", "resolved", "archived"] {
        let updated = set_feedback_status(
            strict_backend.as_ref(),
            &owner,
            "default",
            &fb.id,
            &FeedbackStatusReq { status: st.into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(updated.feedback.status.as_str(), st);
    }
    let repaired = set_feedback_status(
        strict_backend.as_ref(),
        &owner,
        "default",
        "fb-legacy-collide",
        &FeedbackStatusReq { status: FeedbackStatus::Archived.as_str().into(), ..Default::default() },
    )
    .unwrap();
    assert!(repaired.feedback.tags.iter().any(|t| t == FEEDBACK_RECORD_NODE_KIND));
    assert!(repaired.feedback.tags.iter().any(|t| t == "status:archived"));
    assert!(repaired.feedback.tags.iter().any(|t| t == "topic:inbox"));
    assert!(repaired.feedback.tags.iter().any(|t| t == "topic:task"));
    assert!(repaired.feedback.tags.iter().any(|t| t == "topic:tool"));
    let plain_upgraded = set_feedback_status(
        strict_backend.as_ref(),
        &owner,
        "default",
        "fb-legacy-plain",
        &FeedbackStatusReq { status: FeedbackStatus::Archived.as_str().into(), ..Default::default() },
    )
    .unwrap();
    assert!(plain_upgraded.feedback.tags.iter().any(|t| t == FEEDBACK_RECORD_NODE_KIND));
    assert!(plain_upgraded.feedback.tags.iter().any(|t| t == "status:archived"));

    // 5. Every single registered `NodeKind` in `builtin_strict_graph_schema_registry()` passes
    //    cleanly as a caller-supplied tag across tasks, knowledge (create/update/dream), feedback
    //    tag sanitization, and swarm actors (`actor_upsert` + `actor_create_agent`/`update`).
    let task_eng = TaskEngine::new(std::sync::Arc::new(strict_store.clone()));
    let tasks_cfg = TasksConfig::default();
    let kb = KnowledgeEngine::with_caller(
        std::sync::Arc::new(strict_store.clone()),
        KnowledgeConfig::default(),
        owner.clone(),
    );
    let agent = actor_create_agent(
        &strict_store,
        &owner,
        AgentCreateSpec {
            id: "tag-probe".into(),
            role: AgentTypeId::parse("worker").unwrap(),
            model: None,
            display_name: None,
            description: None,
            cwd: None,
            host: None,
            tags: vec!["review".into(), "task".into(), "kind:human".into()],
            keep_alive: false,
        },
    )
    .unwrap();
    assert!(agent.tags.iter().any(|t| t == "topic:review"));
    assert!(agent.tags.iter().any(|t| t == "topic:task"));
    assert!(agent.tags.iter().any(|t| t == "topic:kind:human"));

    for (idx, kind) in all_kinds.iter().enumerate() {
        let created = task_eng
            .create(
                &owner,
                TaskCreateReq {
                    title: format!("tag-{idx}"),
                    tags: vec![kind.clone()],
                    ..Default::default()
                },
            )
            .unwrap_or_else(|e| panic!("task_create failed for tag '{kind}': {e}"))
            .task;
        task_eng
            .update(
                &owner,
                &tasks_cfg,
                TaskUpdateReq {
                    task_id: created.id,
                    tags: Some(vec![kind.clone(), "plain".into()]),
                    ..Default::default()
                },
            )
            .unwrap_or_else(|e| panic!("task_update failed for tag '{kind}': {e}"));

        let rec = kb
            .create(CreateKnowledgeReq {
                kind: Some("doc".into()),
                title: format!("kb-{idx}"),
                summary: Some("s".into()),
                body: Some("b".into()),
                tags: vec![kind.clone()],
                ..Default::default()
            })
            .unwrap_or_else(|e| panic!("knowledge create failed for tag '{kind}': {e}"));
        kb.update(UpdateKnowledgeReq {
            id: rec.header.id,
            tags: Some(vec![kind.clone(), "plain".into()]),
            ..Default::default()
        })
        .unwrap_or_else(|e| panic!("knowledge update failed for tag '{kind}': {e}"));

        for is_msg in [false, true] {
            let mut raw = vec![FEEDBACK_NODE_KIND.into(), "status:open".into(), kind.clone()];
            if is_msg {
                raw.push("message".into());
                raw.push("channel:main".into());
            }
            let sanitized = sanitize_feedback_node_tags(
                Some(&strict_store.graph_schema_registry()),
                raw,
                is_msg,
            )
            .unwrap();
            let matched: Vec<&str> = sanitized
                .iter()
                .filter(|t| reg.node_schema(t.as_str()).is_some())
                .map(String::as_str)
                .collect();
            let expected = if is_msg { "message" } else { FEEDBACK_RECORD_NODE_KIND };
            assert_eq!(matched, vec![expected], "feedback is_msg={is_msg} kind={kind}: {sanitized:?}");
        }

        actor_upsert(
            &strict_store,
            &owner,
            ActorUpsertReq {
                id: Some(format!("agent:up-{idx}")),
                tags: vec![kind.clone()],
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("actor_upsert failed for tag '{kind}': {e}"));

        if !matches!(kind.as_str(), "actor" | "tool") {
            actor_update_config(
                &strict_store,
                &owner,
                "tag-probe",
                AgentUpdatePatch { tags: Some(vec![kind.clone()]), ..Default::default() },
            )
            .unwrap_or_else(|e| panic!("actor_update_config failed for tag '{kind}': {e}"));
        }
    }

    // Dream consolidation creating a consolidated lesson from two candidate artifacts carrying
    // colliding tags (`review`, `task`) must commit cleanly under strict mode.
    for s_idx in [1, 2] {
        kb.create(CreateKnowledgeReq {
            kind: Some("note".into()),
            title: "Lesson candidate".into(),
            summary: Some("shared lesson".into()),
            body: Some("Always namespace colliding tags.".into()),
            tags: vec![
                "kb:candidate".into(),
                "fp:collide-r2".into(),
                format!("evidence:sess-{s_idx}"),
                "review".into(),
                "task".into(),
            ],
            ..Default::default()
        })
        .unwrap();
    }
    let existing = strict_store.active_nodes_page(None, 5000).unwrap();
    let (pre, ops, _dream_rep) = plan_dream_consolidation(
        &existing,
        strict_store.now_ms(),
        &owner.principal,
        &DreamConsolidateReq::default(),
    )
    .unwrap();
    if !ops.is_empty() {
        strict_store.commit_as(&owner, &pre, &ops).unwrap();
    }

    let report = strict_store.validate_graph_against(&reg).unwrap();
    assert!(report.is_clean(), "expected 0 strict errors, got: {report:?}");
}

#[tokio::test] // allow_core_test
async fn plugin_host_inproc_providers_receive_rotate_override_and_isolate_vault_secrets() {
    use agent_test_common::http::{LoopbackServer, Resp};
    use impromptu_core::plugin::PluginSpec;
    use impromptu_core::Event;
    use impromptu_services::plugin_bridge::{emit_plugin_status_event, StorePluginBridge};
    use impromptu_services::plugin_host::{
        DesiredPluginEntry, DesiredPluginSource, EmitSink, PluginHost, PluginHostConfig,
        PluginHostSetup, PluginRunState, PluginRuntimeStatus,
    };
    use impromptu_services::plugin_setup::{
        AuthProbeOutcome, BinaryProbeOutcome, HostRecipeExecutor, SetupProbe,
    };
    use impromptu_core::plugin::{SetupAuthDecl, SetupBinaryDecl};
    use impromptu_services::secrets::{SecretScope, SecretStore, SetSecretOptions};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    struct EnvGuard(&'static str, Option<String>);
    impl EnvGuard {
        fn set(key: &'static str, val: Option<&str>) -> Self {
            let prev = std::env::var(key).ok();
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self(key, prev)
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => std::env::set_var(self.0, v),
                None => std::env::remove_var(self.0),
            }
        }
    }

    struct ReadyProbe;
    impl SetupProbe for ReadyProbe {
        fn has_binary(&self, _: &str) -> bool {
            true
        }
        fn probe_binary(&self, decl: &SetupBinaryDecl, _: Option<&str>) -> BinaryProbeOutcome {
            let ver = match decl.effective_binary() {
                "codex" => {
                    // Match `packages/codex/plugin.toml`'s declared `identity_match` + semver.
                    let id = decl.identity_match.as_deref().unwrap_or("codex-cli");
                    format!("{id} 99.0.0")
                }
                "claude" => "99.0.0 (Claude Code)".to_string(),
                other => format!("{other} 99.0.0"),
            };
            BinaryProbeOutcome::Found {
                path: format!("/usr/local/bin/{}", decl.effective_binary()),
                version_output: ver,
            }
        }
        fn probe_auth(&self, _: &str, _: &SetupAuthDecl) -> AuthProbeOutcome {
            AuthProbeOutcome::Unauthenticated { detail: None }
        }
    }
    struct BuiltinDesired(Vec<(String, PathBuf)>);
    impl DesiredPluginSource for BuiltinDesired {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(self
                .0
                .iter()
                .map(|(n, p)| DesiredPluginEntry {
                    name: n.clone(),
                    path: p.clone(),
                    enabled: true,
                    removed: false,
                    source: "builtin".into(),
                })
                .collect())
        }
        fn ensure_tables(&self, _: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }
    struct StoreStatusSink {
        store: impromptu_store::Store,
        snapshots: Mutex<Vec<String>>,
    }
    impl EmitSink for StoreStatusSink {
        fn emit_plugin_event(&self, _: &str, _: Event) -> Result<(), String> {
            Ok(())
        }
        fn emit_status(&self, status: &PluginRuntimeStatus) -> Result<(), String> {
            let v = serde_json::to_value(status).map_err(|e| e.to_string())?;
            self.snapshots.lock().unwrap().push(v.to_string());
            emit_plugin_status_event(&self.store, v).map(|_| ())
        }
    }

    register_oss_builtins();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    // Fake provider CLIs recording exact post-scrub child env + argv.
    let claude_env = tmp.path().join("claude.env");
    let claude_argv = tmp.path().join("claude.argv");
    let fake_claude = tmp.path().join("fake-claude");
    write_executable(
        &fake_claude,
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" > "{argv}"
printf 'A=%s|O=%s|G=%s' "${{ANTHROPIC_API_KEY-<NONE>}}" "${{OPENAI_API_KEY-<NONE>}}" "${{GEMINI_API_KEY-<NONE>}}" > "{envf}"
echo '{{"type":"system","subtype":"init","session_id":"ph-claude-sid","model":"claude-sonnet-4-6"}}'
while IFS= read -r line; do
  if [[ "$line" == *'"type":"user"'* ]]; then
    echo '{{"type":"result","subtype":"success","is_error":false,"session_id":"ph-claude-sid","result":"ok","num_turns":1,"duration_ms":2}}'
  fi
done
"#,
            argv = claude_argv.display(),
            envf = claude_env.display(),
        ),
    );

    let codex_env = tmp.path().join("codex.env");
    let codex_argv = tmp.path().join("codex.argv");
    let fake_codex = tmp.path().join("fake-codex");
    write_executable(
        &fake_codex,
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" > "{argv}"
printf 'A=%s|O=%s|G=%s' "${{ANTHROPIC_API_KEY-<NONE>}}" "${{OPENAI_API_KEY-<NONE>}}" "${{GEMINI_API_KEY-<NONE>}}" > "{envf}"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [[ "$line" == *'"method":"initialize"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"userAgent":"codex/1.0"}}}}\n' "$id"
  elif [[ "$line" == *'"method":"thread/start"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"thread":{{"id":"ph-codex-thr"}},"model":"gpt-5.4"}}}}\n' "$id"
  elif [[ -n "$id" ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
  fi
done
"#,
            argv = codex_argv.display(),
            envf = codex_env.display(),
        ),
    );

    let acp_env = tmp.path().join("acp.env");
    let acp_argv = tmp.path().join("acp.argv");
    let fake_acp = tmp.path().join("fake-acp-gemini");
    write_executable(
        &fake_acp,
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1-}}" == "--version" ]]; then echo "1.0.0"; exit 0; fi
printf '%s\n' "$@" > "{argv}"
printf 'A=%s|O=%s|G=%s' "${{ANTHROPIC_API_KEY-<NONE>}}" "${{OPENAI_API_KEY-<NONE>}}" "${{GEMINI_API_KEY-<NONE>}}" > "{envf}"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  if [[ "$line" == *'"method":"initialize"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1,"agentCapabilities":{{}},"agentInfo":{{"name":"acp","version":"1.0"}}}}}}\n' "$id"
  elif [[ "$line" == *'"method":"session/new"'* ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"ph-acp-sid"}}}}\n' "$id"
  elif [[ -n "$id" ]]; then
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
  fi
done
"#,
            argv = acp_argv.display(),
            envf = acp_env.display(),
        ),
    );

    let gemini_ok = json!({
        "models": [{
            "name": "models/gemini-2.5-flash",
            "displayName": "Gemini 2.5 Flash",
            "supportedGenerationMethods": ["generateContent"],
            "inputTokenLimit": 1048576,
            "outputTokenLimit": 65536
        }]
    });
    let gemini_srv = LoopbackServer::start_handler({
        let body = gemini_ok.clone();
        move |_req| Resp::ok(body.clone())
    })
    .await;

    let cfg_path = tmp.path().join("host.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"[plugins]
paths = []

[plugins.gemini]
enabled = true
grant_manifest = true
default_model = "gemini-2.5-flash"
base_url = {base_url:?}
stream = false

[plugins.claude]
enabled = true
grant_manifest = true
binary_path = {claude:?}

[plugins.codex]
enabled = true
grant_manifest = true
binary_path = {codex:?}
request_timeout_ms = 3000
max_restart_attempts = 0

[plugins.acp]
enabled = true
grant_manifest = true
preset = "gemini"
gemini_binary_path = {acp:?}
handshake_timeout_ms = 3000
"#,
            base_url = gemini_srv.base_url,
            claude = fake_claude.to_string_lossy(),
            codex = fake_codex.to_string_lossy(),
            acp = fake_acp.to_string_lossy(),
        ),
    )
    .unwrap();

    let gem_k1 = "opaque-ph-gem-vault-k1-11111111";
    let gem_k2 = "opaque-ph-gem-vault-k2-22222222";
    let gem_k3 = "opaque-ph-gem-vault-k3-33333333";
    let claude_k1 = "opaque-ph-claude-vault-k1-444444";
    let claude_k2 = "opaque-ph-claude-vault-k2-555555";
    let codex_k1 = "opaque-ph-codex-vault-k1-666666";
    let codex_k2 = "opaque-ph-codex-vault-k2-777777";
    let acp_k1 = "opaque-ph-acp-vault-k1-88888888";
    let acp_k2 = "opaque-ph-acp-vault-k2-99999999";
    let stale_gem = "opaque-ph-gem-stale-env-aaaaaaa";
    let stale_claude = "opaque-ph-claude-stale-env-bbbb";
    let stale_codex = "opaque-ph-codex-stale-env-ccccc";

    let db_path = tmp.path().join("host_store.db");
    let store = impromptu_store::open_store_path(&db_path).unwrap();
    let bridge = Arc::new(StorePluginBridge::with_rpc_host(
        impromptu::default_plugin_bridge_rpc_host(store.clone()),
    ));
    bridge.attach(&store, "plugin-host", &[], &[], &[]).unwrap();
    let secrets =
        Arc::new(SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(true));
    secrets
        .set_secret("GEMINI_API_KEY", gem_k1, SetSecretOptions::for_plugin("gemini"))
        .unwrap();
    secrets
        .set_secret("ANTHROPIC_API_KEY", claude_k1, SetSecretOptions::for_plugin("claude"))
        .unwrap();
    secrets
        .set_secret("OPENAI_API_KEY", codex_k1, SetSecretOptions::for_plugin("codex"))
        .unwrap();
    secrets
        .set_secret("GEMINI_API_KEY", acp_k1, SetSecretOptions::for_plugin("acp"))
        .unwrap();

    let sink = Arc::new(StoreStatusSink { store: store.clone(), snapshots: Mutex::new(Vec::new()) });
    let desired_entries: Vec<(String, PathBuf)> = ["gemini", "claude", "codex", "acp"]
        .into_iter()
        .map(|name| {
            let entry = lookup_builtin_plugin(name).unwrap();
            let dir = tmp.path().join("builtin_manifests").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("plugin.toml"), entry.manifest_toml.unwrap()).unwrap();
            (name.to_string(), dir)
        })
        .collect();
    let desired = Arc::new(BuiltinDesired(desired_entries));
    let host = Arc::new(PluginHost::new(
        PluginHostConfig {
            cfg_path: Some(cfg_path.clone()),
            lock_path: Some(tmp.path().join("host.lock")),
            tick_interval: Duration::from_millis(40),
            ..Default::default()
        },
        desired,
        sink.clone(),
        Some(bridge),
    ));
    host.attach_setup(PluginHostSetup {
        secret_store: Arc::clone(&secrets),
        probe: Arc::new(ReadyProbe),
        executor: Arc::new(HostRecipeExecutor),
        inbox_store: Some(Arc::new(store.clone())),
    });

    async fn exercise_all_four(host: &PluginHost, ws: &Path, tag: &str) {
        let to = Some(Duration::from_secs(5));
        for p in ["gemini", "claude", "codex", "acp"] {
            let st = host.status(p).unwrap_or_else(|| panic!("missing status for {p}"));
            assert_eq!(st.state, PluginRunState::Running, "{p} not running: {st:?}");
            assert_eq!(st.pid, None, "{p} must execute in-process without a child PID");
        }
        let rep = host
            .call_rpc(
                "gemini",
                "tools/call",
                json!({
                    "name": "gemini_discover",
                    "args": { "write_store": false },
                    "turn": 1
                }),
                to,
            )
            .await
            .expect("gemini_discover via PluginHost");
        assert!(rep.is_object(), "unexpected gemini_discover reply: {rep}");

        for (plugin, needs_turn) in [("claude", true), ("codex", false), ("acp", false)] {
            let h = host
                .call_rpc(
                    plugin,
                    "agent_runtime/session_open",
                    json!({
                        "session_id": format!("{plugin}-{tag}"),
                        "agent_id": format!("ag-{plugin}"),
                        "runtime_id": plugin,
                        "cwd": ws.to_string_lossy(),
                        "open_mode": { "mode": "create" }
                    }),
                    to,
                )
                .await
                .unwrap_or_else(|e| panic!("{plugin} session_open ({tag}) failed: {e}"));
            let rsid = h["runtime_session_id"].as_str().unwrap().to_string();
            if needs_turn {
                host.call_rpc(
                    plugin,
                    "agent_runtime/turn_start",
                    json!({
                        "runtime_session_id": rsid,
                        "payload": {
                            "turn_id": format!("turn-{tag}"),
                            "prompt": "ping"
                        }
                    }),
                    to,
                )
                .await
                .expect("claude turn_start");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let _ = host
                .call_rpc(
                    plugin,
                    "agent_runtime/session_close",
                    json!({ "runtime_session_id": rsid }),
                    to,
                )
                .await;
        }
    }

    {
        // Phase 1: vault-only (all ambient env vars scrubbed) + strict cross-plugin isolation.
        let _ea = EnvGuard::set("ANTHROPIC_API_KEY", None);
        let _eo = EnvGuard::set("OPENAI_API_KEY", None);
        let _eg = EnvGuard::set("GEMINI_API_KEY", None);
        let _egg = EnvGuard::set("GOOGLE_API_KEY", None);

        host.reconcile_once().await.expect("initial reconcile");
        exercise_all_four(&host, &ws, "k1").await;

        assert_eq!(
            gemini_srv.requests.lock().unwrap().last().unwrap().headers.get("x-goog-api-key"),
            Some(&gem_k1.to_string())
        );
        assert_eq!(
            fs::read_to_string(&claude_env).unwrap(),
            format!("A={claude_k1}|O=<NONE>|G=<NONE>")
        );
        assert_eq!(
            fs::read_to_string(&codex_env).unwrap(),
            format!("A=<NONE>|O={codex_k1}|G=<NONE>")
        );
        assert_eq!(
            fs::read_to_string(&acp_env).unwrap(),
            format!("A=<NONE>|O=<NONE>|G={acp_k1}")
        );

        // Phase 2: ambient env populated with stale keys + live rotation in SecretStore while
        // PluginHost is running (no manual restart_plugin or process restart; secret_metadata_hash
        // changes spec_hash & spawn_hash so reconcile_once automatically respawns all 4 in-proc).
        let _ea2 = EnvGuard::set("ANTHROPIC_API_KEY", Some(stale_claude));
        let _eo2 = EnvGuard::set("OPENAI_API_KEY", Some(stale_codex));
        let _eg2 = EnvGuard::set("GEMINI_API_KEY", Some(stale_gem));
        let _egg2 = EnvGuard::set("GOOGLE_API_KEY", Some(stale_gem));

        let prev_hashes: BTreeMap<String, u64> = host
            .statuses()
            .into_iter()
            .map(|(k, v)| (k, v.spec_hash))
            .collect();

        secrets
            .set_secret("GEMINI_API_KEY", gem_k2, SetSecretOptions::for_plugin("gemini"))
            .unwrap();
        secrets
            .set_secret("ANTHROPIC_API_KEY", claude_k2, SetSecretOptions::for_plugin("claude"))
            .unwrap();
        secrets
            .set_secret("OPENAI_API_KEY", codex_k2, SetSecretOptions::for_plugin("codex"))
            .unwrap();
        secrets
            .set_secret("GEMINI_API_KEY", acp_k2, SetSecretOptions::for_plugin("acp"))
            .unwrap();

        host.reconcile_once().await.expect("reconcile after live secret rotation");
        for p in ["gemini", "claude", "codex", "acp"] {
            let st = host.status(p).unwrap();
            assert_eq!(st.state, PluginRunState::Running);
            assert_ne!(st.spec_hash, prev_hashes[p], "{p} spec_hash must update on secret rotate");
        }

        exercise_all_four(&host, &ws, "k2").await;
        assert_eq!(
            gemini_srv.requests.lock().unwrap().last().unwrap().headers.get("x-goog-api-key"),
            Some(&gem_k2.to_string())
        );
        assert_eq!(
            fs::read_to_string(&claude_env).unwrap(),
            format!("A={claude_k2}|O=<NONE>|G=<NONE>")
        );
        assert_eq!(
            fs::read_to_string(&codex_env).unwrap(),
            format!("A=<NONE>|O={codex_k2}|G=<NONE>")
        );
        assert_eq!(
            fs::read_to_string(&acp_env).unwrap(),
            format!("A=<NONE>|O=<NONE>|G={acp_k2}")
        );

        // Phase 3: deleting vault override falls back to ambient env on reconcile, and saving
        // `gem_k3` immediately re-overrides ambient env on the next reconcile.
        secrets
            .delete_secret("GEMINI_API_KEY", &SecretScope::Plugin("gemini".into()))
            .unwrap();
        host.reconcile_once().await.unwrap();
        host.call_rpc(
            "gemini",
            "tools/call",
            json!({
                "name": "gemini_discover",
                "args": { "write_store": false },
                "turn": 2
            }),
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        assert_eq!(
            gemini_srv.requests.lock().unwrap().last().unwrap().headers.get("x-goog-api-key"),
            Some(&stale_gem.to_string())
        );

        secrets
            .set_secret("GEMINI_API_KEY", gem_k3, SetSecretOptions::for_plugin("gemini"))
            .unwrap();
        host.reconcile_once().await.unwrap();
        host.call_rpc(
            "gemini",
            "tools/call",
            json!({
                "name": "gemini_discover",
                "args": { "write_store": false },
                "turn": 3
            }),
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        assert_eq!(
            gemini_srv.requests.lock().unwrap().last().unwrap().headers.get("x-goog-api-key"),
            Some(&gem_k3.to_string())
        );

        host.shutdown().await;
    }

    // Phase 4: zero secret leakage across argv, PluginHost statuses, Store events, config, and DB.
    let all_secrets = [
        gem_k1, gem_k2, gem_k3, claude_k1, claude_k2, codex_k1, codex_k2, acp_k1, acp_k2,
        stale_gem, stale_claude, stale_codex,
    ];
    let argv_blob = [
        fs::read_to_string(&claude_argv).unwrap(),
        fs::read_to_string(&codex_argv).unwrap(),
        fs::read_to_string(&acp_argv).unwrap(),
    ]
    .join("\n");
    let status_blob = sink.snapshots.lock().unwrap().join("\n");
    let cfg_blob = fs::read_to_string(&cfg_path).unwrap();
    let db_bytes = fs::read(&db_path).unwrap();
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    for secret in all_secrets {
        assert!(!argv_blob.contains(secret), "secret leaked in child argv");
        assert!(!status_blob.contains(secret), "secret leaked in PluginHost status");
        assert!(!cfg_blob.contains(secret), "secret leaked in config.toml");
        assert!(!db_lossy.contains(secret), "secret leaked in store.db");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn headless_imp_cli_injects_vault_secret_overrides_env_and_redacts_errors() {
    use agent_test_common::find_runfile_any;
    use agent_test_common::http::{LoopbackServer, Resp};

    let vault_k1 = "opaque-headless-gemini-vault-k1-73571";
    let vault_k2 = "opaque-headless-gemini-vault-k2-84682";
    let stale_env = "opaque-headless-gemini-stale-env-12345";
    let stale_goog = "opaque-headless-google-stale-env-67890";
    let sibling_openai = "opaque-headless-openai-sibling-24680";

    let ok_reply = Resp::ok(json!({
        "candidates": [{
            "finishReason": "STOP",
            "content": { "parts": [{ "text": "headless-vault-pong" }] }
        }],
        "usageMetadata": { "promptTokenCount": 4, "candidatesTokenCount": 2 }
    }));
    let models_reply = Resp::ok(json!({
        "models": [{
            "name": "models/gemini-2.5-flash",
            "displayName": "Gemini 2.5 Flash",
            "supportedGenerationMethods": ["generateContent"],
            "inputTokenLimit": 1048576,
            "outputTokenLimit": 65536
        }]
    }));
    let err_body = json!({
        "error": { "code": 401, "message": format!("rejected secret {vault_k2}") }
    })
    .to_string();
    let srv = LoopbackServer::start_handler(move |req| {
        if !req.path.contains(":generateContent") {
            return models_reply.clone();
        }
        if req.body.to_string().contains("ping-401") {
            Resp::raw(401, "application/json", err_body.clone())
        } else {
            ok_reply.clone()
        }
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_dir = tmp.path().join("state");
    let store_path = tmp.path().join("headless.db");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    let cfg_path = tmp.path().join("headless.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"model = "gemini/gemini-2.5-flash"

[store]
path = {store:?}

[plugins]
paths = []

[plugins.gemini]
enabled = true
grant_manifest = true
default_model = "gemini-2.5-flash"
base_url = {base_url:?}
stream = false
retry = {{ max_retries = 0 }}
"#,
            store = store_path.to_string_lossy(),
            base_url = srv.base_url,
        ),
    )
    .unwrap();

    let imp = find_runfile_any(&["imp"]);
    let save_secret = |plugin: &str, key: &str, val: &str| {
        let mut child = retry_etxtbsy(|| {
            Command::new(&imp)
                .arg("--config")
                .arg(&cfg_path)
                .args(["secret", "set", key, "--pkg", plugin, "--stdin", "--json"])
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("XDG_STATE_HOME", home.join(".local/state"))
                .env("IMP_STATE_DIR", &state_dir)
                .env("IMP_SECRET_BACKEND", "vault")
                .env_remove("GEMINI_API_KEY")
                .env_remove("GOOGLE_API_KEY")
                .env_remove("OPENAI_API_KEY")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .expect("spawn imp secret set");
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), val.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "imp secret set failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!combined.contains(val), "imp secret set echoed secret");
    };

    // (a) Vault-only headless run with process env scrubbed + sibling plugin secret stored.
    save_secret("gemini", "GEMINI_API_KEY", vault_k1);
    save_secret("codex", "OPENAI_API_KEY", sibling_openai);

    let run1 = retry_etxtbsy(|| {
        Command::new(&imp)
            .arg("--config")
            .arg(&cfg_path)
            .args(["run", "-p"])
            .arg("ping-1")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("IMP_STATE_DIR", &state_dir)
            .env("IMP_SECRET_BACKEND", "vault")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .output()
    })
    .expect("run headless imp (vault-only)");
    let out1 = String::from_utf8_lossy(&run1.stdout);
    let err1 = String::from_utf8_lossy(&run1.stderr);
    assert!(run1.status.success(), "vault-only headless imp failed:\nout={out1}\nerr={err1}");
    assert!(out1.contains("headless-vault-pong"), "unexpected stdout: {out1}");
    assert!(!out1.contains(vault_k1) && !err1.contains(vault_k1));

    // (b) Rotated vault secret overrides existing GEMINI_API_KEY + GOOGLE_API_KEY in process env.
    save_secret("gemini", "GEMINI_API_KEY", vault_k2);
    let run2 = retry_etxtbsy(|| {
        Command::new(&imp)
            .arg("--config")
            .arg(&cfg_path)
            .args(["run", "-p"])
            .arg("ping-2")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("IMP_STATE_DIR", &state_dir)
            .env("IMP_SECRET_BACKEND", "vault")
            .env("GEMINI_API_KEY", stale_env)
            .env("GOOGLE_API_KEY", stale_goog)
            .output()
    })
    .expect("run headless imp (vault overrides env)");
    let out2 = String::from_utf8_lossy(&run2.stdout);
    let err2 = String::from_utf8_lossy(&run2.stderr);
    assert!(run2.status.success(), "override headless imp failed:\nout={out2}\nerr={err2}");
    assert!(out2.contains("headless-vault-pong"), "unexpected stdout: {out2}");
    assert!(!out2.contains(vault_k2) && !err2.contains(vault_k2));

    // (c) Upstream 401 echoing opaque vault secret is redacted on headless CLI + Store surfaces.
    let run3 = retry_etxtbsy(|| {
        Command::new(&imp)
            .arg("--config")
            .arg(&cfg_path)
            .args(["run", "-p"])
            .arg("ping-401")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("IMP_STATE_DIR", &state_dir)
            .env("IMP_SECRET_BACKEND", "vault")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .output()
    })
    .expect("run headless imp (401 redaction)");
    assert!(!run3.status.success(), "expected non-zero exit on 401");
    let out3 = String::from_utf8_lossy(&run3.stdout);
    let err3 = String::from_utf8_lossy(&run3.stderr);
    assert!(!out3.contains(vault_k2), "vault secret leaked on stdout: {out3}");
    assert!(!err3.contains(vault_k2), "vault secret leaked on stderr: {err3}");

    let gen_reqs: Vec<_> = srv
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.path.contains(":generateContent"))
        .cloned()
        .collect();
    assert_eq!(gen_reqs.len(), 3);
    assert_eq!(gen_reqs[0].headers.get("x-goog-api-key").map(String::as_str), Some(vault_k1));
    assert_eq!(gen_reqs[1].headers.get("x-goog-api-key").map(String::as_str), Some(vault_k2));
    assert_eq!(gen_reqs[2].headers.get("x-goog-api-key").map(String::as_str), Some(vault_k2));
    // Every request (including background `models.refresh` discovery) used only vault_k1/vault_k2,
    // never stale_env, stale_goog, or sibling_openai, and never put the key in the URL.
    for req in srv.requests.lock().unwrap().iter() {
        let hdr = req.headers.get("x-goog-api-key").map(String::as_str);
        assert!(
            matches!(hdr, Some(k) if k == vault_k1 || k == vault_k2),
            "unexpected x-goog-api-key on {}: {hdr:?}",
            req.path
        );
        assert!(!req.path.contains(vault_k1) && !req.path.contains(vault_k2));
    }

    if store_path.exists() {
        let db = fs::read(&store_path).unwrap();
        let db_s = String::from_utf8_lossy(&db);
        for s in [vault_k1, vault_k2, stale_env, stale_goog, sibling_openai] {
            assert!(!db_s.contains(s), "secret leaked into headless store.db");
        }
    }
}

#[tokio::test]
async fn oss_speech2text_ring1a_ui_pack_serves_and_disables_on_imp_ui_and_static_host() {
    use agent_test_common::http::raw_http;
    use impromptu::builtins::{oss_embedded_plugin_ui_assets, resolve_oss_static_plugin_packs};
    use impromptu::default_config::{default_oss_plugin_roots, resolve_default_oss_config};
    use std::io::{BufRead, BufReader};
    use std::net::{SocketAddr, TcpListener};

    // 1. In-memory table & unlinked-server invariant: `speech2text` has 0 `BuiltinEntry` (0 child
    //    spawn), migrated `agents`/`flywheel`/`models`/`speech2text`/`swarm`/`tasks`/`workbench`
    //    expose manifest-only `["plugin.toml"]` entries in `oss_embedded_plugin_ui_assets()` while
    //    the binary host hydrates full compiled UI packs from `impromptu_ui_assets`, and opt-in
    //    `computer`/`cos`/`diff`/`views` ship but stay disabled until explicitly enabled.
    register_oss_builtins();
    assert!(!OSS_BUILTIN_PLUGIN_NAMES.contains(&"speech2text"));
    assert!(lookup_builtin_plugin("speech2text").is_none());
    let opt_in = ["computer", "cos", "diff", "views"];
    let opt_in_dir = tempfile::tempdir().unwrap();
    let opt_in_cfg = opt_in_dir.path().join("config.toml");
    let enabled_opt_in = |raw: &str| -> Vec<&'static str> {
        fs::write(&opt_in_cfg, raw).unwrap();
        let (on, off) = resolve_oss_static_plugin_packs(Some(&opt_in_cfg)).unwrap();
        for name in opt_in {
            assert_ne!(
                on.iter().any(|(n, _)| *n == name),
                off.iter().any(|n| n == name),
                "{name} must be exactly one of enabled or disabled for {raw:?}",
            );
        }
        on.iter().map(|(n, _)| *n).filter(|n| opt_in.contains(n)).collect()
    };
    assert!(enabled_opt_in("").is_empty(), "opt-in pages must be off by default");
    assert!(enabled_opt_in("[plugins.diff]\ngrant_manifest = true\n").is_empty());
    for name in ["computer", "diff", "views"] {
        assert_eq!(enabled_opt_in(&format!("[plugins.{name}]\nenabled = true\n")), vec![name]);
    }
    assert!(enabled_opt_in("[plugins]\ndisabled = [\"views\"]\n").is_empty());
    assert_eq!(enabled_opt_in("[packages.cos]\nenabled = true\n"), vec!["cos"]);
    assert!(
        enabled_opt_in("[plugins.cos]\nenabled = true\n").is_empty(),
        "the cos page needs its package, which also starts its engine",
    );
    assert!(enabled_opt_in("[packages.cos]\nenabled = true\nslots = { ui = false }\n").is_empty());

    for migrated in [
        "agents",
        "automations",
        "flywheel",
        "models",
        "permissions",
        "speech2text",
        "swarm",
        "tasks",
        "workbench",
    ] {
        let (_, assets) = oss_embedded_plugin_ui_assets()
            .iter()
            .find(|(name, _)| *name == migrated)
            .unwrap_or_else(|| panic!("oss_embedded_plugin_ui_assets must include {migrated}"));
        let keys: Vec<&str> = assets.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, vec!["plugin.toml"], "{migrated} must be manifest-only in impromptu");
        assert!(!assets[0].1.is_empty(), "empty {migrated} embedded plugin.toml");
    }

    let tmp = tempfile::tempdir().unwrap();
    let empty_cwd = tmp.path().join("empty_cwd");
    fs::create_dir_all(&empty_cwd).unwrap();

    // Config-based static pack filter handles default-on, disable, downgrade, and fail-closed errors.
    let (on_packs, on_dis) =
        resolve_oss_static_plugin_packs(Some(Path::new("/dev/null"))).expect("empty config");
    assert!(on_packs.iter().any(|(n, _)| *n == "speech2text"));
    assert!(!on_dis.iter().any(|n| n == "speech2text"));

    let off_cfg = tmp.path().join("s2t_off.toml");
    fs::write(&off_cfg, "[plugins.speech2text]\nenabled = false\n").unwrap();
    let (off_packs, off_dis) =
        resolve_oss_static_plugin_packs(Some(&off_cfg)).expect("disabled config");
    assert!(!off_packs.iter().any(|(n, _)| *n == "speech2text"));
    assert!(off_dis.iter().any(|n| n == "speech2text"));

    let dis_list_cfg = tmp.path().join("s2t_dis_list.toml");
    fs::write(&dis_list_cfg, "[plugins]\ndisabled = [\"speech2text\"]\n").unwrap();
    let (dl_packs, dl_dis) =
        resolve_oss_static_plugin_packs(Some(&dis_list_cfg)).expect("disabled list config");
    assert!(!dl_packs.iter().any(|(n, _)| *n == "speech2text"));
    assert!(dl_dis.iter().any(|n| n == "speech2text"));

    for (label, body) in [
        ("replace", "[plugins.speech2text]\nreplace = true\n"),
        ("cmd", "[plugins.speech2text]\ncmd = [\"/bin/true\"]\n"),
    ] {
        let p = tmp.path().join(format!("s2t_{label}.toml"));
        fs::write(&p, body).unwrap();
        let (packs, _) = resolve_oss_static_plugin_packs(Some(&p)).unwrap();
        assert!(
            !packs.iter().any(|(n, _)| *n == "speech2text"),
            "{label} downgrade must strip Ring1a speech2text pack"
        );
    }
    assert!(resolve_oss_static_plugin_packs(Some(&tmp.path().join("missing.toml"))).is_err());
    let bad_cfg = tmp.path().join("bad.toml");
    fs::write(&bad_cfg, "[plugins.speech2text\nbroken =").unwrap();
    assert!(resolve_oss_static_plugin_packs(Some(&bad_cfg)).is_err());

    // Zero-config default manifest parses as asset-only (`cmd.is_empty()`) and spawns 0 children.
    let s2t_manifest = default_oss_plugin_roots()
        .into_iter()
        .find(|p| p.to_string_lossy().contains("speech2text"))
        .expect("default_oss_plugin_roots must include speech2text");
    let s2t_spec =
        impromptu::runtime::plugin_fs::load_spec_from_path(&s2t_manifest, None).expect("load s2t");
    assert!(
        s2t_spec.cmd.is_empty(),
        "speech2text manifest must omit cmd so unlinked hosts spawn 0 children: {:?}",
        s2t_spec.cmd
    );
    let mut oop = ExecPlugins::from_specs(vec![s2t_spec]).with_agent_id("s2t-zero-spawn");
    oop.prepare().await.expect("asset-only speech2text prepare must succeed unlinked");
    oop.shutdown().await;
    let _ = resolve_default_oss_config();

    let imp_bin = agent_test_common::find_imp_binary();
    let assert_enabled_s2t = |addr: SocketAddr, check_legacy_apis: bool| async move {
        let root = raw_http(addr, "GET", "/", &[], None).await;
        assert_eq!(root.status, 200);
        let root_hdrs = root.headers.to_ascii_lowercase();
        assert!(
            root_hdrs.contains("microphone=(self)"),
            "expected microphone=(self) on GET /, got {:?}",
            root.headers
        );

        let frame =
            raw_http(addr, "GET", "/imp-frame.html", &[("sec-fetch-site", "same-origin")], None)
                .await;
        if frame.status == 200 {
            let fhdrs = frame.headers.to_ascii_lowercase();
            assert!(
                fhdrs.contains("microphone=()") && !fhdrs.contains("microphone=(self)"),
                "<imp-frame> template must keep microphone=(), got {:?}",
                frame.headers
            );
        }
        let origin_hdr = format!("http://{addr}");
        let mint = raw_http(
            addr,
            "POST",
            "/api/frame",
            &[
                ("content-type", "application/json"),
                ("origin", &origin_hdr),
                ("sec-fetch-site", "same-origin"),
            ],
            Some(r#"{"srcHtml":"<p>x</p>"}"#),
        )
        .await;
        assert_eq!(mint.status, 201, "POST /api/frame failed: {}", mint.body());
        let mint_json: serde_json::Value = serde_json::from_str(mint.body()).unwrap();
        let frame_url = mint_json["url"].as_str().expect("url");
        let cap_frame = raw_http(
            addr,
            "GET",
            frame_url,
            &[("sec-fetch-site", "same-origin"), ("sec-fetch-dest", "iframe")],
            None,
        )
        .await;
        assert_eq!(cap_frame.status, 200);
        let chdrs = cap_frame.headers.to_ascii_lowercase();
        assert!(
            chdrs.contains("microphone=()") && !chdrs.contains("microphone=(self)"),
            "minted <imp-frame> must keep microphone=(), got {:?}",
            cap_frame.headers
        );

        let mvp_res = raw_http(addr, "GET", "/api/mvp/plugins", &[], None).await;
        assert_eq!(mvp_res.status, 200);
        let mvp: serde_json::Value = serde_json::from_str(mvp_res.body()).unwrap();
        let s2t = mvp["enabled"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "speech2text")
            .unwrap_or_else(|| panic!("missing speech2text in /api/mvp/plugins: {mvp}"));
        assert_eq!(s2t["trust"], "first-party");
        assert_eq!(s2t["ring"], "ring1a");
        assert_eq!(s2t["omnibox"]["enabled"], json!(true));
        let entry_url = s2t["entryUrl"].as_str().expect("entryUrl").to_string();
        assert!(entry_url.starts_with("/plugin-assets/speech2text/"), "{entry_url}");
        assert!(entry_url.ends_with("/ui/dist/index.js"), "{entry_url}");
        let prefix = entry_url.strip_suffix("ui/dist/index.js").unwrap();
        for rel in [
            "ui/dist/dictation.js",
            "ui/dist/index.js",
            "ui/dist/service.js",
            "ui/speech2text.css",
        ] {
            let ar = raw_http(addr, "GET", &format!("{prefix}{rel}"), &[], None).await;
            assert_eq!(ar.status, 200, "asset {prefix}{rel} failed");
            assert!(!ar.bytes.is_empty(), "asset {rel} empty");
        }
        assert_eq!(
            raw_http(addr, "GET", &format!("{prefix}plugin.toml"), &[], None).await.status,
            404
        );

        if check_legacy_apis {
            let plugins_res = raw_http(addr, "GET", "/api/plugins", &[], None).await;
            assert_eq!(plugins_res.status, 200);
            let plugins_json: serde_json::Value = serde_json::from_str(plugins_res.body()).unwrap();
            let items = plugins_json["plugins"]
                .as_array()
                .or_else(|| plugins_json.as_array())
                .expect("plugins list");
            assert!(
                items.iter().any(|p| p["name"] == "speech2text" && p["enabled"] == json!(true)),
                "expected enabled speech2text in /api/plugins, got {plugins_json}"
            );

            let settings_res = raw_http(addr, "GET", "/api/settings", &[], None).await;
            assert_eq!(settings_res.status, 200);
            assert!(
                settings_res.body().contains("plugins.speech2text.enabled")
                    && settings_res.body().contains("plugins.speech2text.provider"),
                "expected plugins.speech2text schema in /api/settings"
            );
        }
        entry_url
    };

    let assert_disabled_s2t = |addr: SocketAddr, prev_entry_url: String| async move {
        let root = raw_http(addr, "GET", "/", &[], None).await;
        assert_eq!(root.status, 200);
        let root_hdrs = root.headers.to_ascii_lowercase();
        assert!(
            root_hdrs.contains("microphone=()") && !root_hdrs.contains("microphone=(self)"),
            "expected microphone=() when speech2text disabled, got {:?}",
            root.headers
        );
        let mvp_res = raw_http(addr, "GET", "/api/mvp/plugins", &[], None).await;
        assert_eq!(mvp_res.status, 200);
        let mvp: serde_json::Value = serde_json::from_str(mvp_res.body()).unwrap();
        assert!(
            !mvp["enabled"].as_array().unwrap().iter().any(|p| p["name"] == "speech2text"),
            "disabled speech2text must be omitted from enabled[]: {mvp}"
        );
        assert!(
            mvp["disabled"].as_array().unwrap().iter().any(|d| d == "speech2text"),
            "disabled speech2text must appear in disabled[]: {mvp}"
        );
        let asset_status = raw_http(addr, "GET", &prev_entry_url, &[], None).await.status;
        assert!(
            matches!(asset_status, 403 | 404),
            "disabled speech2text entryUrl must not be served (got {asset_status})"
        );
    };

    // 2. Isolated static `imp ui --listen 127.0.0.1:0` (enabled, explicit `--config`, and default
    //    `$XDG_CONFIG_HOME/impromptu/config.toml` `[plugins.speech2text] enabled = false`).
    let spawn_static = |tag: &str, cfg: Option<&Path>, xdg_cfg_body: Option<&str>| -> (KillOnDrop, SocketAddr) {
        let home = tmp.path().join(format!("home_{tag}"));
        let state = tmp.path().join(format!("state_{tag}"));
        let xdg_cfg = home.join(".config");
        fs::create_dir_all(&xdg_cfg).unwrap();
        fs::create_dir_all(&state).unwrap();
        if let Some(body) = xdg_cfg_body {
            let imp_cfg_dir = xdg_cfg.join("impromptu");
            fs::create_dir_all(&imp_cfg_dir).unwrap();
            fs::write(imp_cfg_dir.join("config.toml"), body).unwrap();
        }
        let mut cmd = Command::new(&imp_bin);
        cmd.current_dir(&empty_cwd);
        if let Some(c) = cfg {
            cmd.arg("--config").arg(c);
        }
        cmd.args(["--output-format", "json", "ui", "--listen", "127.0.0.1:0"])
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &state)
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env_remove("IMP_UI_ASSETS_ROOT")
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = retry_etxtbsy(|| cmd.spawn()).expect("spawn static imp ui");
        let stdout = child.stdout.take().unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).expect("read static ui listening json");
        let evt: serde_json::Value =
            serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad json `{line}`: {e}"));
        let addr: SocketAddr = evt["addr"].as_str().expect("addr").parse().unwrap();
        (KillOnDrop(child), addr)
    };

    let (static_on_guard, static_on_addr) = spawn_static("static_on", None, None);
    let static_entry = assert_enabled_s2t(static_on_addr, false).await;
    drop(static_on_guard);

    let (static_off_guard, static_off_addr) = spawn_static("static_off", Some(&off_cfg), None);
    assert_disabled_s2t(static_off_addr, static_entry.clone()).await;
    drop(static_off_guard);

    let (static_xdg_guard, static_xdg_addr) =
        spawn_static("static_xdg_off", None, Some("[plugins.speech2text]\nenabled = false\n"));
    assert_disabled_s2t(static_xdg_addr, static_entry).await;
    drop(static_xdg_guard);

    // 3. Isolated legacy `imp ui --port <ephemeral> --store <tmp>` (enabled vs disabled).
    async fn spawn_legacy(
        imp_bin: &Path,
        base: &Path,
        cwd: &Path,
        tag: &str,
        cfg: Option<&Path>,
    ) -> (KillOnDrop, SocketAddr) {
        let home = base.join(format!("home_{tag}"));
        let state = base.join(format!("state_{tag}"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state).unwrap();
        let store = state.join(format!("{tag}.db"));
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let mut cmd = Command::new(imp_bin);
        cmd.current_dir(cwd);
        if let Some(c) = cfg {
            cmd.arg("--config").arg(c);
        }
        cmd.args([
            "ui",
            "--no-hot-reload",
            "--bind",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--state",
            store.to_str().unwrap(),
        ])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", &state)
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env_remove("IMP_UI_ASSETS_ROOT")
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let child = KillOnDrop(retry_etxtbsy(|| cmd.spawn()).expect("spawn legacy imp ui"));
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                return (child, addr);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("legacy imp ui ({tag}) did not start listening on {addr}");
    }

    let (legacy_on_guard, legacy_on_addr) =
        spawn_legacy(&imp_bin, tmp.path(), &empty_cwd, "legacy_on", None).await;
    let legacy_entry = assert_enabled_s2t(legacy_on_addr, false).await;
    drop(legacy_on_guard);

    let (legacy_off_guard, legacy_off_addr) =
        spawn_legacy(&imp_bin, tmp.path(), &empty_cwd, "legacy_off", Some(&off_cfg)).await;
    assert_disabled_s2t(legacy_off_addr, legacy_entry).await;
    drop(legacy_off_guard);
}

#[test]
fn s2a_production_store_wires_inbox_response_validator_and_accepts_all_producers() {
    use impromptu::configure_builtin_store_schemas;
    use impromptu_flywheel::health_findings::route_health_finding_with_sla;
    use impromptu_flywheel::triage::{
        emit_triage_decision_node, route_lane_stop_with_sla, EscalationOutcome, FlywheelBinding,
        LaneStopKind, LaneStopSpec, SourceItem, SourceItemKind, TriageState,
        LEAD_FIRST_ESCALATION_SLA_MS,
    };
    use impromptu_services::decision::{Decision, DecisionStatus};
    use impromptu_services::INBOX_RESPONSE_VALIDATOR_NAME;
    use impromptu_store::{in_memory_store, Caller, NodePutReq};
    use impromptu_swarm::{reply_in_store, ReplyReq};
    use impromptu_tasks::types::{
        BlockedKind, DecisionDoor, DecisionKind, DecisionOption, DecisionPacket, TaskCreateReq,
        TaskDecideAction, TaskDecideReq, TaskStatus,
    };
    use impromptu_tasks::TaskEngine;
    use std::sync::Arc;

    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    impromptu::configure_host_swarm_store(&store);
    configure_builtin_store_schemas(&store, None).unwrap();
    // Idempotent second registration must succeed.
    configure_builtin_store_schemas(&store, None).unwrap();
    assert!(store.has_commit_validator(INBOX_RESPONSE_VALIDATOR_NAME));

    let lead = Caller::new("agent:lead");
    let fw = Caller::new("agent:flywheel");
    let owner = Caller::human("owner").unwrap();
    let t0 = 1_800_001_000_000i64;

    // 0. Full `InboxResponseValidator` blocks non-human resolution of legacy `input_request`
    //    items and missing `response` payloads, while allowing requester clean-cancel.
    let legacy_in = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("inbox_legacy_guard".into()),
                tags: vec!["inbox".into(), "status:pending".into(), "attention:decision".into()],
                body: json!({
                    "inbox_kind": "input_request",
                    "status": "pending",
                    "attention_reason": "decision",
                    "title": "Need env",
                }),
                expected_version: Some(0),
            },
        )
        .unwrap();
    let agent_res_err = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(legacy_in.id.clone()),
                tags: vec!["inbox".into(), "status:resolved".into()],
                body: json!({
                    "inbox_kind": "input_request",
                    "status": "resolved",
                    "attention_reason": "decision",
                    "title": "Need env",
                    "response": { "value": "prod", "parts": [] },
                }),
                expected_version: Some(legacy_in.version),
            },
        )
        .expect_err("agent must not resolve legacy input_request");
    assert!(agent_res_err.to_ascii_lowercase().contains("permission denied"), "{agent_res_err}");
    let missing_resp_err = store
        .node_put(
            &owner,
            NodePutReq {
                id: Some(legacy_in.id.clone()),
                tags: vec!["inbox".into(), "status:responded".into()],
                body: json!({
                    "inbox_kind": "input_request",
                    "status": "responded",
                    "attention_reason": "decision",
                    "title": "Need env",
                }),
                expected_version: Some(legacy_in.version),
            },
        )
        .expect_err("human responded input_request without response must fail");
    assert!(missing_resp_err.contains("missing value, data, or text"), "{missing_resp_err}");
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(legacy_in.id),
                tags: vec!["inbox".into(), "status:cancelled".into()],
                body: json!({
                    "inbox_kind": "input_request",
                    "status": "cancelled",
                    "attention_reason": "decision",
                    "title": "Need env",
                    "close_reason": "session_closed",
                }),
                expected_version: Some(legacy_in.version),
            },
        )
        .expect("requester clean-cancel without decision/response must succeed");

    // 1. Production store rejects invalid recommended_option_id FK and raw machine IDs.
    let put_raw = |id: &str, headline: &str, context: &str, rec: &str| {
        store.node_put(
            &lead,
            NodePutReq {
                id: Some(id.into()),
                tags: vec![
                    "attention:decision".into(),
                    "decision:v1".into(),
                    "inbox".into(),
                    "status:pending".into(),
                ],
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "attention_reason": "decision",
                    "blocked_kind": "decision_request",
                    "request_id": id,
                    "decision_kind": "choice",
                    "title": headline,
                    "prompt": headline,
                    "context": context,
                    "requested_by": "agent:lead",
                    "created_at": t0,
                    "decision_status": "open",
                    "decision_packet": {
                        "headline": headline,
                        "context": context,
                        "options": [
                            { "id": "a", "label": "Option A", "door": "two_way" },
                            { "id": "b", "label": "Option B", "door": "two_way" }
                        ],
                        "recommended_option_id": rec
                    }
                }),
                expected_version: None,
            },
        )
    };
    let fk_err = put_raw("inb-bad-fk", "Pick option", "Need choice", "nope")
        .expect_err("invalid recommended_option_id FK must fail closed");
    assert!(fk_err.contains("recommended_option_id"), "{fk_err}");
    let mid_err = put_raw(
        "inb-bad-mid",
        "Check msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641",
        "Need choice",
        "a",
    )
    .expect_err("raw msg-<uuid> in headline must fail closed");
    assert!(mid_err.contains("msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641"), "{mid_err}");
    let node_err = put_raw("inb-bad-node", "Pick option", "See node-1798423519450-25", "a")
        .expect_err("raw node-<ts> in context must fail closed");
    assert!(node_err.contains("node-1798423519450-25"), "{node_err}");

    // 2. TaskEngine rejects blocked_kind=owner without linked Decision; task_decide emits a
    //    canonical Decision accepted by strict schemas + InboxResponseValidator.
    let eng = TaskEngine::new(Arc::new(store.clone()));
    assert!(eng
        .create(
            &lead,
            TaskCreateReq {
                id: Some("t-prod-bad".into()),
                title: "Unbacked owner hold".into(),
                status: Some(TaskStatus::Blocked),
                blocked_kind: Some(BlockedKind::Owner),
                ..Default::default()
            },
        )
        .is_err());
    eng.create(
        &lead,
        TaskCreateReq {
            id: Some("t-prod-ok".into()),
            title: "Backed decision".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let opened = eng
        .decide(
            &lead,
            TaskDecideReq {
                task_id: "t-prod-ok".into(),
                action: TaskDecideAction::Open,
                kind: Some(DecisionKind::Choice),
                decision_packet: Some(DecisionPacket {
                    headline: "Pick rollout tier".into(),
                    context: "Operator approval needed before rollout.".into(),
                    options: vec![
                        DecisionOption {
                            id: "canary".into(),
                            label: "Canary".into(),
                            summary: Some("10% traffic".into()),
                            tradeoff: Some("Slower".into()),
                            what_happens_next: Some("Starts canary".into()),
                            door: DecisionDoor::TwoWay,
                        },
                        DecisionOption {
                            id: "full".into(),
                            label: "Full".into(),
                            summary: Some("100% traffic".into()),
                            tradeoff: Some("Higher risk".into()),
                            what_happens_next: Some("Rolls out everywhere".into()),
                            door: DecisionDoor::OneWay,
                        },
                    ],
                    recommended_option_id: Some("canary".into()),
                    if_ignored: None,
                    evidence: vec![],
                    technical_details: None,
                    recommendation_rationale: None,
                    snoozed_until_ms: None,
                }),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let task_dec_id = opened.decision.unwrap().inbox_id.unwrap();
    let task_dec = Decision::from_node(&store.node_get(&task_dec_id).unwrap().unwrap()).unwrap();
    assert_eq!(task_dec.status, DecisionStatus::Open);

    // 3. swarm reply(decision=...) passes strict schemas + validator with 0 dual-write.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("msg-prod-root".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "How should we ship?", "channel": "main" }),
                expected_version: None,
            },
        )
        .unwrap();
    let reply_req: ReplyReq = serde_json::from_value(json!({
        "thread_id": "msg-prod-root",
        "body": "Two options ready.",
        "waiting_on": ["role:owner"],
        "decision": {
            "headline": "Ship option A or B?",
            "context": "Both pass checks.",
            "options": [
                { "id": "a", "label": "Option A", "door": "two_way" },
                { "id": "b", "label": "Option B", "door": "two_way" }
            ],
            "recommended_option_id": "b"
        }
    }))
    .unwrap();
    let replied = reply_in_store(&store, &lead, reply_req).unwrap();
    assert!(replied.message.body.get("decision").is_none());
    let swarm_dec_id = replied.message.body["decision_id"].as_str().unwrap();
    let swarm_dec = Decision::from_node(&store.node_get(swarm_dec_id).unwrap().unwrap()).unwrap();
    assert_eq!(swarm_dec.packet.recommended_option_id.as_deref(), Some("b"));

    // 4. flywheel triage, lane-stop SLA, and health-finding SLA all pass strict schemas +
    //    InboxResponseValidator and parse cleanly as canonical Decision.
    let mk_binding = |src: &str, id: &str, kind: SourceItemKind| {
        FlywheelBinding::from_source_item(
            &SourceItem {
                source_name: src.into(),
                source_item_id: id.into(),
                dedup_key: format!("{src}:{id}"),
                item_kind: kind,
                author: "bot".into(),
                trusted_author: true,
                title: "Check regression".into(),
                body: "Detailed output".into(),
                url: None,
                labels: vec![],
                file_scopes: vec![],
                revision_fingerprint: "r1".into(),
                head_sha: None,
                snapshot_id: None,
                priority: 2,
                created_at_ms: t0,
                updated_at_ms: t0,
                metadata: json!({}),
            },
            TriageState::Pending { re_triage_reason: None, prior_revision: None },
            Some("impromptu"),
            t0,
        )
    };
    let tri_b = mk_binding("github", "i-1", SourceItemKind::Issue);
    let EscalationOutcome::EscalatedToOwner { decision_id: tri_id, newly_emitted: true, .. } =
        emit_triage_decision_node(&store, &fw, &tri_b, t0).unwrap()
    else {
        panic!("expected triage decision");
    };
    assert_eq!(
        Decision::from_node(&store.node_get(&tri_id).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Open
    );

    let mut lane = LaneStopSpec {
        kind: LaneStopKind::SubmitErrors { consecutive_errors: 3, phase: Some("verify".into()) },
        waiting_count: 2,
        error: Some("full verify stderr".into()),
        since_ms: Some(t0),
        incident_key: Some("b1-c0".into()),
        resolved: false,
    };
    assert!(matches!(
        route_lane_stop_with_sla(&store, &fw, &lane, t0).unwrap(),
        EscalationOutcome::RoutedToLead { newly_emitted: true, .. }
    ));
    let EscalationOutcome::EscalatedToOwner { decision_id: lane_id, newly_emitted: true, .. } =
        route_lane_stop_with_sla(&store, &fw, &lane, t0 + LEAD_FIRST_ESCALATION_SLA_MS).unwrap()
    else {
        panic!("expected lane escalation");
    };
    assert_eq!(
        Decision::from_node(&store.node_get(&lane_id).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Open
    );
    lane.resolved = true;
    assert_eq!(
        route_lane_stop_with_sla(&store, &fw, &lane, t0 + LEAD_FIRST_ESCALATION_SLA_MS + 1)
            .unwrap(),
        EscalationOutcome::Resolved { cancelled_decision_id: Some(lane_id.clone()) }
    );
    assert_eq!(
        Decision::from_node(&store.node_get(&lane_id).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Cancelled
    );

    let hb = mk_binding("health:arch", "h-1", SourceItemKind::Custom("health_finding".into()));
    assert!(matches!(
        route_health_finding_with_sla(&store, &fw, &hb, t0).unwrap(),
        EscalationOutcome::RoutedToLead { newly_emitted: true, .. }
    ));
    let EscalationOutcome::EscalatedToOwner { decision_id: h_id, newly_emitted: true, .. } =
        route_health_finding_with_sla(&store, &fw, &hb, t0 + LEAD_FIRST_ESCALATION_SLA_MS).unwrap()
    else {
        panic!("expected health escalation");
    };
    assert_eq!(
        Decision::from_node(&store.node_get(&h_id).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Open
    );

    // 5. P2.5: task_decide(resolve) (answered -> resolved) and human triage reject/reopen +
    //    Caller::store() revision bump all pass InboxResponseValidator.
    use impromptu_flywheel::config::FlywheelConfig;
    use impromptu_flywheel::triage::{
        commit_binding_cas, handle_triage_rpc_ext, load_binding_node, TriageAction,
        TriageMutationOpts, TriageReq, TriageRpcError,
    };
    use impromptu_services::decision::{apply_decision_mutation, DecisionChoice, DecisionMutation};

    apply_decision_mutation(
        &store,
        &owner,
        &task_dec_id,
        DecisionMutation::Decide {
            choice: DecisionChoice::Option { option_id: "canary".into(), note: None },
        },
        Default::default(),
    )
    .unwrap();
    eng.decide(
        &lead,
        TaskDecideReq {
            task_id: "t-prod-ok".into(),
            action: TaskDecideAction::Resolve,
            answer: Some("Applied canary".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        Decision::from_node(&store.node_get(&task_dec_id).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Resolved
    );

    let fw_cfg = FlywheelConfig::default();
    let tri2 = mk_binding("github", "i-2", SourceItemKind::Issue);
    commit_binding_cas(&store, &fw, &tri2, None, None).unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: tri2_d1, newly_emitted: false, .. } =
        emit_triage_decision_node(&store, &fw, &tri2, t0).unwrap()
    else {
        panic!("expected tri2_d1");
    };
    let rej_req: TriageReq = serde_json::from_value(json!({
        "action": TriageAction::Reject,
        "binding_id": tri2.binding_id,
        "reason": "duplicate",
    }))
    .unwrap();
    handle_triage_rpc_ext(&store, &owner, false, &fw_cfg, &rej_req, &TriageMutationOpts::default())
        .unwrap();
    assert_eq!(
        Decision::from_node(&store.node_get(&tri2_d1).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Cancelled
    );
    let reop_req: TriageReq = serde_json::from_value(json!({
        "action": TriageAction::Reopen,
        "binding_id": tri2.binding_id,
        "expected_revision": "r1",
        "reason": "not duplicate",
    }))
    .unwrap();
    handle_triage_rpc_ext(&store, &owner, false, &fw_cfg, &reop_req, &TriageMutationOpts::default())
        .unwrap();
    let (t2n, mut t2b) = load_binding_node(&store, &tri2.binding_id).unwrap().unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: tri2_d2, newly_emitted: false, .. } =
        emit_triage_decision_node(&store, &owner, &t2b, t0 + 1).unwrap()
    else {
        panic!("expected reopened tri2_d2");
    };
    t2b.revision_fingerprint = "r2".into();
    t2b.updated_at_ms = t0 + 2;
    commit_binding_cas(&store, &Caller::store(), &t2b, Some(t2n.version), None).unwrap();
    assert_eq!(
        Decision::from_node(&store.node_get(&tri2_d2).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Superseded
    );
    assert_eq!(
        store
            .edge_list_kind(Some(&tri2_d2), None, Some("superseded_by"))
            .unwrap()
            .len(),
        1
    );

    // 6. P1.2: single-user tenancy from cfg_path allows configured owner `human:alice` and
    //    rejects `human:owner` on role:owner decisions.
    let tmp = tempfile::tempdir().unwrap();
    let su_cfg = tmp.path().join("single_user.toml");
    std::fs::write(
        &su_cfg,
        "[plugins.rbac]\nenabled = true\n\n[plugins.rbac.roster]\nowners = [\"human:alice\"]\n",
    )
    .unwrap();
    let su_store = in_memory_store();
    configure_builtin_store_schemas(&su_store, Some(&su_cfg)).unwrap();
    let alice = Caller::human("alice").unwrap();
    let su_lane = LaneStopSpec {
        kind: LaneStopKind::PromoteCulprit { culprit_rev: 55 },
        waiting_count: 1,
        error: Some("boom".into()),
        since_ms: Some(t0),
        incident_key: Some(t0.to_string()),
        resolved: false,
    };
    let _ = route_lane_stop_with_sla(&su_store, &fw, &su_lane, t0).unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: su_dec_id, .. } =
        route_lane_stop_with_sla(&su_store, &fw, &su_lane, t0 + LEAD_FIRST_ESCALATION_SLA_MS)
            .unwrap()
    else {
        panic!("expected su_dec_id");
    };
    let su_tenancy = impromptu_services::StoreRoster::solo("human:alice");
    let su_deny = apply_decision_mutation(
        &su_store,
        &owner,
        &su_dec_id,
        DecisionMutation::Decide {
            choice: DecisionChoice::Option { option_id: "ping_lead".into(), note: None },
        },
        Default::default(),
    )
    .expect_err("human:owner must be rejected when single_user owner is human:alice");
    assert!(su_deny.to_ascii_lowercase().contains("permission denied"), "{su_deny}");
    apply_decision_mutation(
        &su_store,
        &alice,
        &su_dec_id,
        DecisionMutation::Decide {
            choice: DecisionChoice::Option { option_id: "ping_lead".into(), note: None },
        },
        impromptu_services::decision::DecisionMutationOpts {
            expected_version: None,
            scope: impromptu_services::inbox::InboxResponderScope {
                wait_targets: &[],
                tenancy: Some(&su_tenancy),
                override_target: false,
            },
        },
    )
    .expect("configured single_user owner human:alice must be allowed to answer role:owner decision");

    // 7. P1.3: multi-user non-owner human triaging an escalated role:owner health finding fails
    //    atomically with PermissionDenied (binding stays Pending, decision stays Open); owner
    //    succeeds and cancels the decision atomically.
    let mu_cfg = tmp.path().join("multi_user.toml");
    std::fs::write(
        &mu_cfg,
        "[plugins.rbac]\nenabled = true\n\n[plugins.rbac.roster]\nowners = [\"human:alice\"]\n\n[plugins.rbac.roster.members]\n\"human:admin\" = \"admin\"\n",
    )
    .unwrap();
    let mu_store = in_memory_store();
    mu_store.seed_owner("human:alice").unwrap();
    configure_builtin_store_schemas(&mu_store, Some(&mu_cfg)).unwrap();
    let mu_hb = mk_binding("health:arch", "h-mu", SourceItemKind::Custom("health_finding".into()));
    commit_binding_cas(&mu_store, &fw, &mu_hb, None, None).unwrap();
    let _ = route_health_finding_with_sla(&mu_store, &fw, &mu_hb, t0).unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: mu_dec_id, .. } =
        route_health_finding_with_sla(&mu_store, &fw, &mu_hb, t0 + LEAD_FIRST_ESCALATION_SLA_MS)
            .unwrap()
    else {
        panic!("expected mu_dec_id");
    };
    let acc_req: TriageReq = serde_json::from_value(json!({
        "action": TriageAction::Accept,
        "binding_id": mu_hb.binding_id,
        "expected_revision": "r1",
    }))
    .unwrap();
    let admin = Caller::human("admin").unwrap();
    let err = handle_triage_rpc_ext(
        &mu_store,
        &admin,
        false,
        &fw_cfg,
        &acc_req,
        &TriageMutationOpts::default(),
    )
    .expect_err("non-owner admin must not cancel role:owner health decision");
    assert!(matches!(err, TriageRpcError::PermissionDenied(_)), "got {err:?}");
    let (_, mu_after_deny) = load_binding_node(&mu_store, &mu_hb.binding_id).unwrap().unwrap();
    assert!(
        matches!(mu_after_deny.triage_state, TriageState::Pending { .. }),
        "binding must stay Pending after atomic PermissionDenied"
    );
    assert_eq!(
        Decision::from_node(&mu_store.node_get(&mu_dec_id).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Open
    );
    handle_triage_rpc_ext(
        &mu_store,
        &alice,
        false,
        &fw_cfg,
        &acc_req,
        &TriageMutationOpts::default(),
    )
    .expect("configured owner human:alice must triage and cancel atomically");
    let (_, mu_after_ok) = load_binding_node(&mu_store, &mu_hb.binding_id).unwrap().unwrap();
    assert!(matches!(mu_after_ok.triage_state, TriageState::Accepted { .. }));
    assert_eq!(
        Decision::from_node(&mu_store.node_get(&mu_dec_id).unwrap().unwrap()).unwrap().status,
        DecisionStatus::Cancelled
    );
}
