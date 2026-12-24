//! Manifest-vs-builder schema parity and live OOP JSON-RPC stdio contract tests for
//! `impromptu-tasks` (`tasks` agent capability + `task_dag` / `task_organize` / `task_freshness`
//! store policies).

use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_hello_surface_methods, HostContext, PluginPolicyConfig,
    METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_STATE_GET, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
use impromptu_tasks::{
    evaluate_badge, find_tasks_bin, tasks_plugin_methods, plugin_builder, run_plugin_io_with_env,
    BadgePreset, TaskBadgeConfig, TaskCreateReq, TaskDag, TaskEngine, TaskFreshness,
    TaskFreshnessConfig,
    TaskGetReq, TaskListReq, TaskListView, TaskMigrateResp, TaskStatus,
    TaskStoreSlot, TaskUpdateReq, TasksConfig, EDGE_KIND_SUBTASK_OF, EVENT_CRON_TICK,
    METHOD_TASKS_MIGRATE, TASKS_PLUGIN_TOML, TASK_DAG_NAME, TASK_FRESHNESS_NAME,
    TASK_ORGANIZE_NAME, PLUGIN_NAME,
};
use impromptu_store::{
    open_store_path, run_unix_store_server, Caller, MemoryBackend, NodePutReq, OpenedStore, Store,
    StoreBackend, StoreOpenParams, StoreServerOpener, EVENT_STORE_COMMIT_AFTER,
    EVENT_STORE_COMMIT_BEFORE, STORE_SOCKET_ENV,
};
use impromptu_turn::plugin::validate_hello_methods;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::BufReader;
use tokio::process::Command;

const RPC_VERSION: u32 = 1;

struct SharedMemoryOpener(Arc<dyn StoreBackend>);

impl StoreServerOpener for SharedMemoryOpener {
    fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        Ok(OpenedStore {
            backend: Arc::clone(&self.0),
            backend_name: "memory".into(),
            path: None,
            shared_hooks: None,
        })
    }
}

fn method_specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn sorted_object_keys(schema: &Value, pointer: &str) -> Vec<String> {
    let mut keys: Vec<String> = schema
        .pointer(pointer)
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn sorted_string_array(schema: &Value, pointer: &str) -> Vec<String> {
    let mut items: Vec<String> = schema
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    items.sort();
    items
}

#[test]
fn tasks_plugin_toml_matches_builder_tools_callbacks_and_schemas() {
    let plugin_methods = tasks_plugin_methods();
    for spec in &plugin_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &plugin_methods)
        .unwrap();

    let builder = plugin_builder();
    let builder_methods = builder.method_specs().unwrap();
    assert_eq!(
        method_specs_by_name(builder_methods),
        method_specs_by_name(plugin_methods)
    );

    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        TASKS_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse tasks plugin.toml");

    assert_eq!(spec.name, PLUGIN_NAME);
    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(spec.groups.len(), 5);
    assert!(spec
        .groups
        .iter()
        .any(|g| g.name == PLUGIN_NAME && g.scope.as_deref() == Some("agent")));
    assert!(spec
        .groups
        .iter()
        .any(|g| g.name == "task_pulse" && g.scope.as_deref() == Some("agent")));
    for store_grp in [TASK_DAG_NAME, TASK_ORGANIZE_NAME, TASK_FRESHNESS_NAME] {
        assert!(
            spec.groups
                .iter()
                .any(|g| g.name == store_grp && g.scope.as_deref() == Some("store")),
            "missing store group {store_grp}"
        );
    }

    let manifest_tools: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
    assert_eq!(
        manifest_tools,
        vec![
            "task_create",
            "task_update",
            "task_get",
            "task_list",
            "task_review",
            "task_link",
            "task_decide",
            "task_organize",
            "task_readiness",
            "task_migrate",
        ]
    );
    let builder_decls = builder.tool_decls();
    let builder_tools: Vec<String> = builder_decls.iter().map(|t| t.name.clone()).collect();
    assert_eq!(
        builder_tools,
        vec![
            "task_create",
            "task_update",
            "task_get",
            "task_list",
            "task_review",
            "task_link",
            "task_decide",
            "task_organize",
            "task_readiness",
            "task_migrate",
        ]
    );

    for mt in &spec.tools {
        let bt = builder_decls
            .iter()
            .find(|t| t.name == mt.name)
            .unwrap_or_else(|| panic!("missing builder tool for {}", mt.name));
        assert_eq!(mt.door, bt.door, "door mismatch for {}", mt.name);
        assert_eq!(
            sorted_object_keys(&mt.parameters, "/properties"),
            sorted_object_keys(&bt.parameters, "/properties"),
            "properties mismatch for {}",
            mt.name
        );
        assert_eq!(
            sorted_string_array(&mt.parameters, "/required"),
            sorted_string_array(&bt.parameters, "/required"),
            "required keys mismatch for {}",
            mt.name
        );
    }

    let cb_patterns: BTreeSet<String> = spec
        .callbacks
        .iter()
        .chain(spec.groups.iter().flat_map(|g| g.callbacks.iter()))
        .map(|c| c.pattern.clone())
        .collect();
    assert!(cb_patterns.contains(EVENT_STORE_COMMIT_BEFORE));
    assert!(cb_patterns.contains(EVENT_STORE_COMMIT_AFTER));
    assert!(cb_patterns.contains(EVENT_CRON_TICK));
    assert!(cb_patterns.contains("pulse.collect.tasks"));
}

fn host_registry_with_state(state: BTreeMap<String, Value>) -> RpcRegistry {
    let state = Arc::new(std::sync::Mutex::new(state));
    let mut host_reg = RpcRegistry::new();
    let st_get = Arc::clone(&state);
    let _ = host_reg.register_rpc(METHOD_STATE_GET, move |params: Value| {
        let st_get = Arc::clone(&st_get);
        async move {
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::new(RpcErrorCode::InvalidParams, "missing key"))?;
            let val = st_get.lock().unwrap().get(key).cloned();
            Ok(json!({ "value": val }))
        }
    });
    host_reg
}

#[tokio::test]
async fn oop_binary_full_tool_and_store_event_parity() {
    let bin = find_tasks_bin().expect("impromptu-tasks binary must be discoverable");
    let tmp = TempDir::new().unwrap();
    let sock_path = tmp.path().join("store.sock");

    // Start live Unix store server backed by MemoryBackend.
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let opener = Arc::new(SharedMemoryOpener(Arc::clone(&backend)));
    let server_sock = sock_path.clone();
    let server_handle = tokio::spawn(async move {
        let _ = run_unix_store_server("default", Some("0.1.0"), opener, &server_sock).await;
    });

    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sock_path.exists(), "unix store socket did not bind");

    // Spawn OOP `impromptu-tasks` agent-scoped child.
    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &sock_path)
        .env("IMP_STORE_TARGET", "memory:default")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-tasks");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();

    let mut host_state = BTreeMap::new();
    host_state.insert("nodes?tag=task".into(), json!([]));
    let host_reg = host_registry_with_state(host_state);
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, host_reg);
    let timeout = Some(Duration::from_secs(5));

    // 1. Handshake with default expose_task_crud = true (single-owner plugins/tasks CRUD + review).
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-tasks-test",
                "config": { "default_tab": "auto" },
                "group_configs": {
                    "tasks": { "enabled": true },
                    "task_dag": { "enabled": true },
                    "task_organize": { "enabled": true },
                    "task_freshness": { "enabled": false }
                },
                "host": HostContext {
                    store_target: Some("memory:default".into()),
                    principal: Some("human:alice".into()),
                    ..Default::default()
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("plugin/hello");
    assert_eq!(hello["name"], PLUGIN_NAME);
    assert_eq!(hello["tools"].as_array().unwrap().len(), 10);

    let methods_res: Value = peer.call(RPC_METHODS_METHOD, Value::Null, timeout, None).await.unwrap();
    let method_names: BTreeSet<String> = methods_res
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.get("method").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert!(method_names.contains(METHOD_TOOLS_CALL));
    assert!(method_names.contains(METHOD_EVENT_HANDLE));
    assert!(method_names.contains(METHOD_TASKS_MIGRATE));

    let default_tools: Value = peer.call(METHOD_TOOLS_LIST, json!({}), timeout, None).await.unwrap();
    let default_names: BTreeSet<String> = default_tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(
        default_names,
        [
            "task_create",
            "task_update",
            "task_get",
            "task_list",
            "task_review",
            "task_link",
            "task_decide",
            "task_organize",
            "task_readiness",
            "task_migrate",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    );

    // Hot-reload with expose_task_crud = false drops to the 5 non-CRUD tools; reloading
    // expose_task_crud = true restores all 9 canonical single-owner tools.
    let reload_gated: Value = peer
        .call(
            METHOD_CONFIG_RELOAD,
            json!({
                "config": { "default_tab": "auto", "expose_task_crud": false },
                "group_configs": {
                    "tasks": { "enabled": true },
                    "task_dag": { "enabled": true },
                    "task_organize": { "enabled": true },
                    "task_freshness": { "enabled": false }
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("config/reload expose_task_crud=false");
    assert_eq!(reload_gated["tools"].as_array().unwrap().len(), 5);

    let reload_crud: Value = peer
        .call(
            METHOD_CONFIG_RELOAD,
            json!({
                "config": { "default_tab": "auto", "expose_task_crud": true },
                "group_configs": {
                    "tasks": { "enabled": true },
                    "task_dag": { "enabled": true },
                    "task_organize": { "enabled": true },
                    "task_freshness": { "enabled": false }
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("config/reload expose_task_crud");
    assert_eq!(reload_crud["tools"].as_array().unwrap().len(), 10);

    // 2. Drive full tool workflow over OOP: create -> decide -> readiness -> list -> organize.
    let c1: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_create",
                "turn": 1,
                "args": {
                    "id": "oop-p",
                    "title": "OOP Parent",
                    "tags": ["area:core"]
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_create parent");
    let p_body: Value = serde_json::from_str(c1["text"].as_str().unwrap()).unwrap();
    assert_eq!(p_body["task"]["id"], "oop-p");

    let c2: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_create",
                "turn": 1,
                "args": {
                    "id": "oop-c",
                    "title": "OOP Child",
                    "parent_id": "oop-p",
                    "tags": ["area:core"]
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_create child");
    let c_body: Value = serde_json::from_str(c2["text"].as_str().unwrap()).unwrap();
    assert_eq!(c_body["task"]["id"], "oop-c");

    let g_child: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_get",
                "turn": 1,
                "args": { "task_id": "oop-c" }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_get child");
    let gc_body: Value = serde_json::from_str(g_child["text"].as_str().unwrap()).unwrap();
    assert_eq!(gc_body["ancestors"][0]["id"], "oop-p");

    let d_open: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_decide",
                "turn": 1,
                "args": {
                    "task_id": "oop-c",
                    "action": "open",
                    "kind": "choice",
                    "question": "Use approach X?",
                    "options": ["yes", "no"]
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_decide open");
    let do_body: Value = serde_json::from_str(d_open["text"].as_str().unwrap()).unwrap();
    assert_eq!(do_body["task"]["status"], "needs_decision");

    let d_res: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_decide",
                "turn": 1,
                "args": {
                    "task_id": "oop-c",
                    "action": "resolve",
                    "answer": "yes",
                    "resume_status": "in_progress"
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_decide resolve");
    let dr_body: Value = serde_json::from_str(d_res["text"].as_str().unwrap()).unwrap();
    assert_eq!(dr_body["task"]["status"], "in_progress");

    let rd: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_readiness",
                "turn": 1,
                "args": { "task_id": "oop-c" }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_readiness");
    let rd_body: Value = serde_json::from_str(rd["text"].as_str().unwrap()).unwrap();
    assert_eq!(rd_body["ready"], true);

    let listed: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_list",
                "turn": 1,
                "args": { "view": "global" }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_list");
    let l_body: Value = serde_json::from_str(listed["text"].as_str().unwrap()).unwrap();
    assert_eq!(l_body["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(l_body["total"], 2);

    let org: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_organize",
                "turn": 1,
                "args": { "action": "run", "dry_run": true }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_organize dry_run");
    let org_body: Value = serde_json::from_str(org["text"].as_str().unwrap()).unwrap();
    assert_eq!(org_body["dry_run"], true);

    // 2b. Verify `tasks/migrate` RPC and `task_migrate` tool round-trip cleanly over OOP stdio.
    let rpc_mig_val: Value = peer
        .call(
            METHOD_TASKS_MIGRATE,
            json!({ "dry_run": true }),
            timeout,
            None,
        )
        .await
        .expect("tasks/migrate RPC");
    let rpc_mig: TaskMigrateResp = serde_json::from_value(rpc_mig_val).unwrap();
    assert!(rpc_mig.dry_run);
    assert!(rpc_mig.scanned_nodes >= 2);
    let tool_mig: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_migrate",
                "turn": 1,
                "args": { "dry_run": false }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_migrate tool");
    let tool_mig_body: TaskMigrateResp =
        serde_json::from_str(tool_mig["text"].as_str().unwrap()).unwrap();
    assert!(!tool_mig_body.dry_run);
    let tool_mig_2_val: Value = peer
        .call(METHOD_TASKS_MIGRATE, json!({}), timeout, None)
        .await
        .expect("tasks/migrate 2nd run");
    let tool_mig_2: TaskMigrateResp = serde_json::from_value(tool_mig_2_val).unwrap();
    assert!(tool_mig_2.already_converged);
    assert_eq!(tool_mig_2.writes, 0);

    // 3. Verify Store-scoped `events/handle` over duplex vetoes a subtask_of cycle on `store.commit.before`.
    let (host_stream, plugin_stream) = tokio::io::duplex(64 * 1024);
    let (host_r, host_w) = tokio::io::split(host_stream);
    let (plug_r, plug_w) = tokio::io::split(plugin_stream);
    let sock_for_inproc = sock_path.clone();
    let inproc_srv = tokio::spawn(async move {
        let mut env = BTreeMap::new();
        env.insert(STORE_SOCKET_ENV.into(), sock_for_inproc.to_string_lossy().into_owned());
        let _ = run_plugin_io_with_env(BufReader::new(plug_r), plug_w, &env).await;
    });

    let mut store_state = BTreeMap::new();
    store_state.insert(
        "nodes?tag=task".into(),
        json!([
            { "id": "oop-p", "tags": ["task"], "body": { "title": "OOP Parent", "status": "todo" }, "version": 1 },
            { "id": "oop-c", "tags": ["task"], "body": { "title": "OOP Child", "status": "todo" }, "version": 1 }
        ]),
    );
    store_state.insert(
        "edges?kind=subtask_of".into(),
        json!([
            { "src": "oop-c", "dst": "node:oop-p", "kind": EDGE_KIND_SUBTASK_OF }
        ]),
    );
    store_state.insert("edges?kind=depends_on".into(), json!([]));
    let store_peer = RpcPeer::spawn(
        BufReader::new(host_r),
        host_w,
        host_registry_with_state(store_state),
    );
    let _: Value = store_peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "store",
                "group_configs": {
                    "task_dag": { "enabled": true },
                    "task_organize": { "enabled": false },
                    "task_freshness": { "enabled": false }
                },
                "host": HostContext {
                    store_target: Some("memory:default".into()),
                    principal: Some("store".into()),
                    ..Default::default()
                }
            }),
            timeout,
            None,
        )
        .await
        .unwrap();

    // Commit proposing `oop-p subtask_of oop-c` must be vetoed!
    let ev_res: Result<Value, _> = store_peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": EVENT_STORE_COMMIT_BEFORE,
                "turn": 0,
                "payload": {
                    "ops": [{
                        "op": "put_edge",
                        "src": "oop-p",
                        "dst": "node:oop-c",
                        "kind": EDGE_KIND_SUBTASK_OF
                    }]
                }
            }),
            timeout,
            None,
        )
        .await;
    assert!(
        ev_res.is_err(),
        "expected subtask cycle veto on store.commit.before, got {ev_res:?}"
    );

    store_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    store_peer.close();
    let _ = inproc_srv.await;

    // 4. Shutdown OOP child cleanly.
    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    let status = child.wait().await.unwrap();
    assert!(status.success(), "impromptu-tasks exited with {status}");
    server_handle.abort();

    // Verify helper exports compile & function cleanly.
    let mem = Arc::new(Store::from_backend_unhooked(backend));
    mem.node_put(
        &Caller::human("alice").unwrap(),
        NodePutReq {
            id: Some("chk".into()),
            tags: vec!["note".into()],
            body: json!({}),
            expected_version: None,
        },
    )
    .unwrap();
    let _ = (
        TaskDag::default(),
        TaskFreshness::new(TaskFreshnessConfig::default(), None),
        TaskStoreSlot::default(),
        TasksConfig::default(),
        HostContext::default(),
    );
}

#[test]
fn tasks_sqlite_store_persistence_and_restart() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("tasks.db");
    let human = Caller::human("alice").unwrap();
    let cfg = TasksConfig::default();

    {
        let store = Arc::new(open_store_path(&db_path).expect("open sqlite store"));
        let eng = TaskEngine::new(Arc::clone(&store));
        eng.create(
            &human,
            TaskCreateReq {
                id: Some("sql-p".into()),
                title: "SQLite Parent".into(),
                ..Default::default()
            },
        )
        .unwrap();
        eng.create(
            &human,
            TaskCreateReq {
                id: Some("sql-c".into()),
                title: "SQLite Child".into(),
                parent_id: Some("sql-p".into()),
                status: Some(TaskStatus::NeedsDecision),
                ..Default::default()
            },
        )
        .unwrap();
        eng.update(
            &human,
            &cfg,
            TaskUpdateReq {
                task_id: "sql-p".into(),
                comment: Some("persisted".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let nd_cfg = TaskBadgeConfig { preset: BadgePreset::NeedsDecision, ..Default::default() };
        assert_eq!(evaluate_badge(&store, &nd_cfg).unwrap().count, 1);
    }

    // Reopen same SQLite DB file in a fresh `impromptu-store` process and verify state + edges.
    let reopened = Arc::new(open_store_path(&db_path).expect("reopen sqlite store"));
    let eng2 = TaskEngine::new(Arc::clone(&reopened));
    let got = eng2
        .get(TaskGetReq {
            task_id: "sql-c".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(got.task.status, TaskStatus::NeedsDecision);
    assert_eq!(got.ancestors.len(), 1);
    assert_eq!(got.ancestors[0].id, "sql-p");

    let listed = eng2
        .list(TaskListReq {
            view: Some(TaskListView::Global),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(listed.total, 2);
    let nd_cfg = TaskBadgeConfig { preset: BadgePreset::NeedsDecision, ..Default::default() };
    assert_eq!(evaluate_badge(&reopened, &nd_cfg).unwrap().count, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_alias_and_config_store_id_and_per_launch_env_routing() {
    let dir = TempDir::new().unwrap();
    let primary_db = dir.path().join("primary.db");
    let cos_db = dir.path().join("cos.db");
    let cfg_path = dir.path().join("config.toml");

    // Seed both SQLite files so RpcStoreOpener can open either via socket/file.
    let _p = open_store_path(&primary_db).unwrap();
    let _c = open_store_path(&cos_db).unwrap();

    std::fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[[stores]]\nalias = \"cos\"\npath = \"{}\"\n",
            primary_db.display(),
            cos_db.display()
        ),
    )
    .unwrap();

    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);

    let mut launch_env = BTreeMap::new();
    launch_env.insert(
        "IMP_STORE_TARGET".to_string(),
        primary_db.to_string_lossy().into_owned(),
    );
    launch_env.insert(
        "IMP_CONFIG_PATH".to_string(),
        cfg_path.to_string_lossy().into_owned(),
    );
    let server = tokio::spawn(async move {
        let _ = run_plugin_io_with_env(sr, sw, &launch_env).await;
    });

    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let timeout = Some(Duration::from_secs(5));
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-tasks-test",
                "config": {
                    "expose_task_crud": true,
                    "store_id": "cos"
                },
                "host": HostContext {
                    principal: Some("human:alice".into()),
                    config_path: Some(cfg_path.clone()),
                    ..Default::default()
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("hello");
    assert!(hello["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "task_create"));

    // Omitting `store` must fall back to `[plugins.tasks].store_id = "cos"` (named [[stores]] alias).
    let created: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_create",
                "turn": 1,
                "args": { "id": "cos-1", "title": "In COS store" }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_create via store_id alias");
    let created_json: Value = serde_json::from_str(created["text"].as_str().unwrap()).unwrap();
    assert_eq!(created_json["task"]["id"], "cos-1");

    // Verify `cos-1` landed in `cos.db` and NOT in `primary.db`.
    let cos_reopen = Arc::new(open_store_path(&cos_db).unwrap());
    let primary_reopen = Arc::new(open_store_path(&primary_db).unwrap());
    assert!(cos_reopen.node_get("cos-1").unwrap().is_some());
    assert!(primary_reopen.node_get("cos-1").unwrap().is_none());

    // Explicit unknown bare alias must error rather than creating a relative file on disk.
    let bad: Result<Value, _> = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_get",
                "turn": 1,
                "args": { "task_id": "cos-1", "store": "nonexistent_alias" }
            }),
            timeout,
            None,
        )
        .await;
    assert!(bad.is_err());

    // Verify `task_pulse` is gated off by default (`default_enabled = false`), then reload with `task_pulse`.
    let default_cbs = hello["events"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v["pattern"].as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(!default_cbs.contains(&"pulse.collect.tasks"));
    let disabled_pulse: Value = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "pulse.collect.tasks",
                "payload": { "since_ms": 0 },
                "seq": 98
            }),
            timeout,
            None,
        )
        .await
        .expect("event/handle disabled pulse.collect.tasks");
    assert!(disabled_pulse
        .get("emit")
        .and_then(Value::as_array)
        .is_none_or(|a| a.is_empty()));

    let reload_pulse: Value = peer
        .call(
            METHOD_CONFIG_RELOAD,
            json!({
                "config": {
                    "expose_task_crud": true,
                    "store_id": "cos"
                },
                "group_configs": {
                    "tasks": { "enabled": true },
                    "task_pulse": { "enabled": true }
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("config/reload enable task_pulse");
    let enabled_cbs = reload_pulse["events"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v["pattern"].as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(enabled_cbs.contains(&"pulse.collect.tasks"));

    // Verify OOP `pulse.collect.tasks` blocking callback emits `pulse.collected`.
    let pulse_res: Value = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "pulse.collect.tasks",
                "payload": { "since_ms": 0 },
                "seq": 99
            }),
            timeout,
            None,
        )
        .await
        .expect("event/handle pulse.collect.tasks");
    let emitted = pulse_res["emit"].as_array().expect("emit array");
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0]["kind"], "pulse.collected");
    assert!(emitted[0]["payload"]["items"].is_array());

    peer.notify(METHOD_PLUGIN_SHUTDOWN, Value::Null)
        .await
        .unwrap();
    server.abort();
}

#[test]
fn pulse_collect_caps_256_prioritizes_urgent_skips_container_rollup_and_rotates_dedup() {
    use impromptu_store::Caller;
    use impromptu_tasks::{
        collect_tasks_for_pulse, decision_pulse_signal_for_node, DecisionKind, TaskCreateReq,
        TaskDecideAction, TaskDecideReq, TaskEngine, TaskStatus,
    };

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(open_store_path(dir.path().join("pulse.db")).unwrap());
    let eng = TaskEngine::new(Arc::clone(&store));
    let human = Caller::human("alice").unwrap();
    let agent = Caller::agent("worker-1").unwrap();

    // Create 260 stale active (`in_progress`) tasks (digest) + 1 container with a child that needs_decision (P0 urgent).
    for i in 0..260 {
        eng.create(
            &agent,
            TaskCreateReq {
                id: Some(format!("stale-{i}")),
                title: format!("Stale leaf {i} {}", "x".repeat(120)),
                summary: Some("s".repeat(1000)),
                status: Some(TaskStatus::InProgress),
                priority: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
    }
    eng.create(
        &agent,
        TaskCreateReq {
            id: Some("parent-c".into()),
            title: "Parent Container".into(),
            priority: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &agent,
        TaskCreateReq {
            id: Some("urgent-leaf".into()),
            title: "Urgent Leaf".into(),
            parent_id: Some("parent-c".into()),
            priority: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    eng.decide(
        &agent,
        TaskDecideReq {
            store: None,
            task_id: "urgent-leaf".into(),
            action: TaskDecideAction::Open,
            decision_id: Some("d1".into()),
            kind: Some(DecisionKind::Approval),
            question: Some("Ship urgent leaf?".into()),
            options: vec![],
            answer: None,
            resume_status: None,
            inbox_id: None,
            expected_version: None,
            ..Default::default()
        },
    )
    .unwrap();

    // Simulate TaskDagApplier container rollup on `parent-c`: container has `task_container` +
    // `status:needs_decision` without its own `decision` object, so it must NOT emit a duplicate
    // decision pulse signal.
    let mut parent_node = store.node_get("parent-c").unwrap().unwrap();
    let mut p_tags = parent_node.tags.clone();
    p_tags.retain(|t| !t.starts_with("status:"));
    p_tags.push(impromptu_tasks::TAG_TASK_CONTAINER.into());
    p_tags.push("status:needs_decision".into());
    let mut p_body = parent_node.body.clone();
    p_body["rollup"] = json!({ "total": 1, "needs_decision": 1 });
    store
        .commit(
            &[impromptu_store::Precondition::NodeVersion {
                id: "parent-c".into(),
                expected: parent_node.version,
            }],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("parent-c".into()),
                tags: p_tags,
                owner: parent_node.owner.clone(),
                body: p_body,
            }],
        )
        .unwrap();
    parent_node = store.node_get("parent-c").unwrap().unwrap();
    assert_eq!(
        impromptu_tasks::status_of_node(&parent_node),
        TaskStatus::NeedsDecision
    );
    assert!(decision_pulse_signal_for_node(&parent_node, 10_000).is_none());

    // Pull collect caps at 256 items, preserves urgent P0 item, bounds title length, and honors since_ms.
    let far_future_now = 10_000_000_000_000i64;
    let collected = collect_tasks_for_pulse(
        &store,
        &json!({ "since_ms": 0, "config": { "now_ms": far_future_now, "stale_after_ms": 1 } }),
        far_future_now,
    )
    .unwrap();
    let items = collected["items"].as_array().unwrap();
    assert_eq!(items.len(), 256);
    assert!(collected["cursor"].is_null());
    let urgent_items: Vec<&Value> = items
        .iter()
        .filter(|it| it["meta"]["task_id"] == "urgent-leaf")
        .collect();
    assert_eq!(urgent_items.len(), 1);
    assert_eq!(urgent_items[0]["tier"], "urgent");
    assert!(!items.iter().any(|it| it["meta"]["task_id"] == "parent-c"));
    for it in items {
        assert!(it["title"].as_str().unwrap().chars().count() <= 512);
    }

    // Resolving d1 and opening d2 on the same task produces a distinct dedup_key.
    let d1_key = urgent_items[0]["dedup_key"].as_str().unwrap().to_string();
    eng.decide(
        &human,
        TaskDecideReq {
            store: None,
            task_id: "urgent-leaf".into(),
            action: TaskDecideAction::Resolve,
            kind: None,
            question: None,
            options: vec![],
            decision_id: None,
            answer: Some("approved".into()),
            resume_status: Some(TaskStatus::InProgress),
            inbox_id: None,
            expected_version: None,
            ..Default::default()
        },
    )
    .unwrap();
    eng.decide(
        &agent,
        TaskDecideReq {
            store: None,
            task_id: "urgent-leaf".into(),
            action: TaskDecideAction::Open,
            decision_id: Some("d1".into()),
            kind: Some(DecisionKind::Approval),
            question: Some("Second decision?".into()),
            options: vec![],
            answer: None,
            resume_status: None,
            inbox_id: None,
            expected_version: None,
            ..Default::default()
        },
    )
    .unwrap();
    let leaf2 = store.node_get("urgent-leaf").unwrap().unwrap();
    let sig2 = decision_pulse_signal_for_node(&leaf2, far_future_now).unwrap();
    let d2_key = sig2.payload["dedup_key"].as_str().unwrap();
    assert_ne!(d1_key, d2_key);
    assert!(d2_key.ends_with(":h1"));
}

