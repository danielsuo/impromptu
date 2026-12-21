//! End-to-end verification of the in-process 1P OSS plugin registry, `imp store --listen`
//! hosting store-scoped `rbac`/`swarm`/`feedback` with zero plugin child processes, and
//! external 3P OOP + explicit `cmd` override spawning over stdio JSON-RPC.

use agent_test_common::find_runfile;
use impromptu::{register_oss_builtins, OSS_BUILTIN_PLUGIN_NAMES};
use impromptu_core::plugin::lookup_builtin_plugin;
use impromptu_feedback::{promoted_task_id_for_feedback, FEEDBACK_NODE_KIND};
use impromptu_store::{Caller, Handle, NodePutReq, RpcStoreOpener, StoreOpener, StoreTarget};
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
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[tokio::test] // allow_core_test
async fn all_20_oss_builtins_registered_and_spawn_in_process_without_child_pids() {
    register_oss_builtins();
    assert_eq!(OSS_BUILTIN_PLUGIN_NAMES.len(), 20);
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
        if name == "store" {
            // `ExecPlugins::prepare` skips spawning store-backend plugins; `store` is opened
            // in-process through `RpcStoreOpener` in step 3 below.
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

    // 2. Store-scoped built-ins (`rbac`, `swarm`, `feedback`, `flywheel`) also resolve & prepare in-process.
    let mut store_exec = ExecPlugins::from_store_config_with_roots(Some(&cfg_path), &[])
        .expect("load store-scoped built-ins")
        .with_extra_env(extra_env);
    let store_names: BTreeSet<String> = store_exec.specs().iter().map(|s| s.name.clone()).collect();
    for expected in ["rbac", "swarm", "feedback", "flywheel"] {
        assert!(
            store_names.contains(expected),
            "missing store-scoped built-in `{expected}` in {store_names:?}"
        );
    }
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
    let imp_iso = iso_dir.join("imp");
    fs::copy(find_runfile("imp"), &imp_iso).unwrap();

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
    let daemon = KillOnDrop(cmd.spawn().expect("spawn isolated `imp store --listen`"));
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
                    tags: vec!["kind:vault".into()],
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
                    tags: vec!["kind:vault".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .expect_err("in-process rbac must veto worker write to protected kind:vault");
        assert!(!veto.is_empty());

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

        // 3. `feedback` store.commit.after flywheel: open feedback auto-promotes to a P0 task.
        let fb = store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some("fb-inproc-1".into()),
                    tags: vec![FEEDBACK_NODE_KIND.into(), "status:open".into()],
                    body: json!({
                        "title": "Legend overlaps axis",
                        "body": "Clipped on narrow viewport",
                        "status": "open",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        let task_id = promoted_task_id_for_feedback(&fb.id);
        let wait_until = Instant::now() + Duration::from_secs(10);
        let mut promoted = None;
        while Instant::now() < wait_until {
            if let Some(node) = store.node_get(&task_id).unwrap() {
                promoted = Some(node);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let task = promoted.expect("in-process feedback_flywheel must promote feedback to P0 task");
        assert_eq!(task.body["priority"], json!(0));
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
