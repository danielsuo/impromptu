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
    assert_eq!(OSS_BUILTIN_PLUGIN_NAMES.len(), 24);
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
    cmd.args(["store", "--listen", &sock.to_string_lossy()])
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

    let cfg_c = cfg_path.clone();
    let sock_c = sock.clone();
    let db_c = db.clone();
    tokio::task::spawn_blocking(move || {
        let store = RpcStoreOpener::from_config_path(Some(&cfg_c))
            .unwrap()
            .with_store_socket(&sock_c)
            .open(&StoreTarget::Sqlite(db_c))
            .expect("connect to `imp store --listen`");

        let bootstrap = Caller::new("human:owner");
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
        //    (task promotion is owned exclusively by `plugins/flywheel`).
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
            .arg("--store")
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
        .arg("--store")
        .arg(&db_path)
        .args(["store", "--listen"])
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
        .arg("--store")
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
        .arg("--store")
        .arg(&warn_db)
        .args(["store", "--listen"])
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
        configure_swarm_store, ActorUpsertReq, AgentCreateSpec, AgentTypeId, AgentUpdatePatch,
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
            configure_swarm_store(&store);
            configure_builtin_store_schemas(&store, None).unwrap();
        } else {
            configure_builtin_store_schemas(&store, None).unwrap();
            configure_swarm_store(&store);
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
    configure_swarm_store(&strict_store);
    configure_builtin_store_schemas(&strict_store, None).unwrap();

    let fb = submit_feedback_with_attachments(
        &strict_store,
        &owner,
        "default",
        NewFeedback { title: "Clipped pill", body: "body", context: json!({}), ..Default::default() },
    )
    .unwrap();
    for st in ["triaged", "resolved", "archived"] {
        let updated = set_feedback_status(
            &strict_store,
            &owner,
            "default",
            &fb.id,
            &FeedbackStatusReq { status: st.into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(updated.feedback.status.as_str(), st);
    }
    let repaired = set_feedback_status(
        &strict_store,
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
        &strict_store,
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
            let sanitized =
                sanitize_feedback_node_tags(Some(&strict_store), raw, is_msg).unwrap();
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
