//! Manifest-vs-builder schema parity and live OOP JSON-RPC stdio contract tests for
//! `impromptu-tasks` (`tasks` agent capability + `task_dag` / `task_organize` / `task_freshness`
//! store policies).

use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_core_hello_methods, validate_hello_surface_methods,
    HostContext, PluginPolicyConfig, METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_STATE_GET, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
use impromptu_core::state::{Caller, CommitOp, NodePutReq, Precondition, StoreBackend};
use impromptu_tasks::{
    evaluate_badge, find_tasks_bin, plugin_builder, run_plugin_io_with_env_and_host,
    tasks_plugin_methods, BadgePreset, TaskBadgeConfig, TaskCreateReq, TaskDag, TaskEngine,
    TaskFreshness, TaskFreshnessConfig,
    TaskGetReq, TaskListReq, TaskListView, TaskMigrateResp, TaskStatus,
    TaskStoreSlot, TaskUpdateReq, TasksConfig, EDGE_KIND_SUBTASK_OF, EVENT_CRON_TICK,
    METHOD_TASKS_MIGRATE, TASKS_PLUGIN_TOML, TASK_DAG_NAME, TASK_FRESHNESS_NAME,
    TASK_ORGANIZE_NAME, PLUGIN_NAME,
};
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_store::{
    open_store_path, run_unix_store_server, MemoryBackend, OpenedStore, Store, StoreOpenParams,
    StoreServerOpener, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, STORE_SOCKET_ENV,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::BufReader;
use tokio::process::Command;

const RPC_VERSION: u32 = 1;

fn find_tasks_host_bin() -> PathBuf {
    let absolutize = |p: PathBuf| {
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir().unwrap().join(p)
        }
    };
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(6) {
            for cand in [dir.join("tasks_host_bin"), dir.join("examples/tasks_host_bin")] {
                if cand.is_file() {
                    return absolutize(cand);
                }
            }
        }
    }
    if let Some(bin) = find_tasks_bin() {
        if let Some(dir) = bin.parent() {
            for cand in [dir.join("tasks_host_bin"), dir.join("examples/tasks_host_bin")] {
                if cand.is_file() {
                    return absolutize(cand);
                }
            }
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if ent.file_type().is_ok_and(|ft| ft.is_dir()) {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("tasks_host_bin") {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate tasks_host_bin binary");
}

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
    validate_core_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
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
    let _ = find_tasks_bin().expect("impromptu-tasks binary must be discoverable");
    let bin = find_tasks_host_bin();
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

    // 1. Handshake with default expose_task_crud = true (single-owner packages/tasks CRUD + review).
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
    let hello_methods: Vec<MethodSpec> =
        serde_json::from_value(hello["methods"].clone()).expect("decode hello.methods");
    validate_core_hello_methods(PLUGIN_NAME, &hello_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &hello_methods).unwrap();

    let unknown_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "task_nonexistent", "args": {}, "turn": 1 }),
            timeout,
            None,
        )
        .await
        .expect_err("unknown tool must return MethodNotFound");
    assert_eq!(unknown_err.code, RpcErrorCode::MethodNotFound.code());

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
        let _ = run_plugin_io_with_env_and_host(
            BufReader::new(plug_r),
            plug_w,
            &env,
            Arc::new(DefaultPluginStoreHost),
        )
        .await;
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
        let eng = TaskEngine::new(store.clone());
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
        assert_eq!(evaluate_badge(&*store, &nd_cfg).unwrap().count, 1);
    }

    // Reopen same SQLite DB file in a fresh `impromptu-store` process and verify state + edges.
    let reopened = Arc::new(open_store_path(&db_path).expect("reopen sqlite store"));
    let eng2 = TaskEngine::new(reopened.clone());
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
    assert_eq!(evaluate_badge(&*reopened, &nd_cfg).unwrap().count, 1);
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
        let _ = run_plugin_io_with_env_and_host(
            sr,
            sw,
            &launch_env,
            Arc::new(DefaultPluginStoreHost),
        )
        .await;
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
    use impromptu_tasks::{
        collect_tasks_for_pulse, decision_pulse_signal_for_node, DecisionKind, TaskCreateReq,
        TaskDecideAction, TaskDecideReq, TaskEngine, TaskStatus,
    };

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(open_store_path(dir.path().join("pulse.db")).unwrap());
    let eng = TaskEngine::new(store.clone());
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
            &[Precondition::NodeVersion {
                id: "parent-c".into(),
                expected: parent_node.version,
            }],
            &[CommitOp::PutNode {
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
        &*store,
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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tasks_turn_store_scope_contract_matrix_and_token_isolation() {
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::plugin::ToolCallResult;
    use impromptu_core::tool::trust::TRUSTED_TURN_STORE_KEY as TRUSTED_TURN_STORE;
    use impromptu_store::rpc_server::STORE_AUTH_SCOPE_ENV;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::{
        mint_store_auth_token, run_io_store_server_with_env, STORE_ADMIN_TOKEN_ENV,
        STORE_AUTH_TOKEN_ENV, STORE_SOCKET_BACKEND_ENV,
    };
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    type SeenTokens = Arc<Mutex<Vec<Option<String>>>>;
    type SeenReadOnly = Arc<Mutex<Vec<bool>>>;

    struct RecordingOpener {
        inner: Arc<dyn StoreServerOpener>,
        seen_ro: SeenReadOnly,
        reject_ro: bool,
    }

    impl StoreServerOpener for RecordingOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            self.seen_ro.lock().unwrap().push(params.read_only);
            if self.reject_ro && params.read_only {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "postgres store does not support read_only store/open mode (schema bootstrap requires write access)",
                ));
            }
            self.inner.open(params)
        }
    }

    fn spawn_armed(
        sock: &std::path::Path,
        secret: [u8; 32],
        anchor: &str,
        backend: Arc<dyn StoreBackend>,
        reject_ro: bool,
    ) -> (SeenTokens, SeenReadOnly, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::UnixListener::bind(sock).expect("bind unix store");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        let seen_ro = Arc::new(Mutex::new(Vec::new()));
        let hex_secret: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let env = BTreeMap::from([
            (STORE_ADMIN_TOKEN_ENV.to_string(), hex_secret),
            ("IMP_STORE_TARGET".to_string(), anchor.to_string()),
            ("IMP_STORE_PATH".to_string(), String::new()),
            ("IMP_CONFIG_PATH".to_string(), String::new()),
            ("IMP_STORE_PLUGIN_ROOTS".to_string(), String::new()),
            (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
        ]);
        let opener: Arc<dyn StoreServerOpener> = Arc::new(RecordingOpener {
            inner: Arc::new(SharedMemoryOpener(backend)),
            seen_ro: Arc::clone(&seen_ro),
            reject_ro,
        });
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (r, w) = tokio::io::split(stream);
                let mut br = BufReader::new(r);
                let seen_c = Arc::clone(&seen_bg);
                let env_c = env.clone();
                let op_c = Arc::clone(&opener);
                tokio::spawn(async move {
                    let (mut tx, rx) = tokio::io::duplex(64 * 1024);
                    let pump = tokio::spawn(async move {
                        let mut line = String::new();
                        loop {
                            line.clear();
                            if br.read_line(&mut line).await.unwrap_or(0) == 0 {
                                break;
                            }
                            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                                if v.get("method").and_then(Value::as_str)
                                    == Some(METHOD_PLUGIN_HELLO)
                                {
                                    let tok = v
                                        .pointer("/params/auth_token")
                                        .and_then(Value::as_str)
                                        .map(str::to_string);
                                    seen_c.lock().unwrap().push(tok);
                                }
                            }
                            if tx.write_all(line.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    });
                    let _ = run_io_store_server_with_env(
                        "store-test",
                        Some("0.1.0"),
                        op_c,
                        &env_c,
                        rx,
                        w,
                    )
                    .await;
                    pump.abort();
                });
            }
        });
        (seen, seen_ro, task)
    }

    async fn call_env(
        peer: &RpcPeer,
        name: &str,
        args: &Value,
        trusted: BTreeMap<String, Value>,
    ) -> Result<Value, String> {
        let env = ToolCallEnvelope {
            name: name.to_string(),
            args: args.clone(),
            turn: 1,
            trusted,
        };
        let wire = serde_json::to_value(&env).unwrap();
        assert_eq!(&wire["args"], args, "envelope args must remain unmodified");
        let raw = peer
            .call(METHOD_TOOLS_CALL, wire, Some(Duration::from_secs(5)), None)
            .await
            .map_err(|e| e.message)?;
        let res: ToolCallResult = serde_json::from_value(raw).unwrap();
        Ok(serde_json::from_str(res.text.as_deref().unwrap_or("null")).unwrap())
    }

    let bin = find_tasks_host_bin();
    let tmp = TempDir::new().unwrap();
    let p_sock = tmp.path().join("p.sock");
    let t_sock = tmp.path().join("t.sock");
    let p_sec = [0x11u8; 32];
    let t_sec = [0x22u8; 32];
    let p_tok = mint_store_auth_token(&p_sec, None, "agent:alice-personal").unwrap();
    let t_tok = mint_store_auth_token(&t_sec, None, "agent:alice--lead").unwrap();
    let p_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let t_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let p_store = Store::from_backend_unhooked(Arc::clone(&p_be));
    let t_store = Store::from_backend_unhooked(Arc::clone(&t_be));
    let t_uid = t_store.sync_meta().unwrap().store_uid;
    let (_p_seen, _p_ro, p_srv) = spawn_armed(&p_sock, p_sec, "memory", Arc::clone(&p_be), false);
    let (t_seen, t_ro, t_srv) = spawn_armed(&t_sock, t_sec, "memory", Arc::clone(&t_be), false);

    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &p_sock)
        .env(STORE_AUTH_TOKEN_ENV, &p_tok)
        .env_remove(STORE_ADMIN_TOKEN_ENV)
        .env_remove(STORE_SOCKET_BACKEND_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_POSTGRES_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-tasks");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    peer.call(
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "agent:alice-personal",
            "config": { "expose_task_crud": true },
            "host": HostContext {
                store_target: Some("memory".into()),
                principal: Some("agent:alice-personal".into()),
                ..Default::default()
            }
        }),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .expect("hello");

    let stores_map = |team_mode: &str, team_token: Option<&str>, team_socket: bool| {
        let mut team = json!({
            "path": "memory",
            "principal": "agent:alice--lead",
            "primary": false,
            "mode": team_mode,
            "remote": true,
            "store_uid": t_uid,
        });
        if team_socket {
            team["socket"] = json!(t_sock.to_string_lossy());
        }
        if let Some(tok) = team_token {
            team["auth_token"] = json!(tok);
        }
        json!({
            "personal": {
                "path": "memory",
                "socket": p_sock.to_string_lossy(),
                "auth_token": p_tok,
                "principal": "agent:alice-personal",
                "primary": true,
                "mode": "rw",
                "store_uid": "",
            },
            "team-a": team,
        })
    };
    let make_trusted = |scope: TurnStoreScope, stores: Value| {
        BTreeMap::from([
            ("principal".to_string(), json!("agent:alice-personal")),
            ("stores".to_string(), stores),
            (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(scope).unwrap()),
        ])
    };
    let team_scope = TurnStoreScope {
        origin_alias: "team-a".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["team-a".into()],
        allowed_write: vec!["team-a".into()],
        initiating_principal: "human:bob".into(),
        provenance: "request".into(),
        ..Default::default()
    };
    let personal_scope = TurnStoreScope {
        origin_alias: "personal".into(),
        origin_profile: "personal".into(),
        allowed_read: vec!["personal".into(), "team-a".into()],
        allowed_write: vec!["personal".into()],
        initiating_principal: "human:alice".into(),
        provenance: "directive".into(),
        ..Default::default()
    };

    // 1. Shared team-a wake: store: None routes to team-a as agent:alice--lead; args unmodified.
    let create_args = json!({ "id": "team-1", "title": "Team Task" });
    let created = call_env(
        &peer,
        "task_create",
        &create_args,
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a task_create with store: None");
    assert!(create_args.get("store").is_none());
    assert_eq!(created["task"]["id"], "team-1");
    assert_eq!(p_store.head_seq().unwrap(), 0, "personal must stay untouched");
    let t_node = t_store.node_get("team-1").unwrap().expect("task in team-a");
    assert_eq!(t_node.owner, "agent:alice--lead");
    assert!(t_node.body.get("store").is_none());

    // 2. Explicit store: Some("team-a") update & get succeed.
    call_env(
        &peer,
        "task_update",
        &json!({ "task_id": "team-1", "title": "Team Task v2", "store": "team-a" }),
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a explicit update");
    let got = call_env(
        &peer,
        "task_get",
        &json!({ "task_id": "team-1", "store": "team-a" }),
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a explicit get");
    assert_eq!(got["task"]["title"], "Team Task v2");

    // 3. Shared team-a wake: store: Some("personal") read & write both fail closed.
    for (tool, args) in [
        ("task_create", json!({ "id": "leak-1", "title": "Leak", "store": "personal" })),
        ("task_update", json!({ "task_id": "team-1", "title": "Leak", "store": "personal" })),
        ("task_get", json!({ "task_id": "team-1", "store": "personal" })),
        ("task_list", json!({ "store": "personal" })),
        ("task_readiness", json!({ "task_id": "team-1", "store": "personal" })),
    ] {
        let err = call_env(
            &peer,
            tool,
            &args,
            make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
        )
        .await
        .expect_err("personal access denied on team-a wake");
        assert!(err.contains("permission denied"), "{tool}: {err}");
    }
    assert_eq!(p_store.head_seq().unwrap(), 0);

    // 4. Raw path/URI overrides rejected with URI password redacted (with and without turn_store).
    for bad in [
        "/tmp/evil.db",
        "../other.db",
        "sqlite:///tmp/x",
        "postgres://user:secret@host/db",
        "memory",
    ] {
        for trusted in [
            make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
            BTreeMap::new(),
        ] {
            let err = call_env(&peer, "task_list", &json!({ "store": bad }), trusted)
                .await
                .expect_err("raw path/URI store must fail closed");
            assert!(err.contains("permission denied"), "{bad}: {err}");
            assert!(!err.contains("secret"), "{bad}: leaked password in {err}");
        }
    }

    // 5. mode = "ro" on team-a: all 3 read tools succeed, all 7 write tools fail closed.
    let team_seq_before = t_store.head_seq().unwrap();
    t_ro.lock().unwrap().clear();
    let ro_trusted = make_trusted(team_scope.clone(), stores_map("ro", Some(&t_tok), true));
    for (tool, args) in [
        ("task_get", json!({ "task_id": "team-1" })),
        ("task_list", json!({})),
        ("task_readiness", json!({ "task_id": "team-1" })),
    ] {
        call_env(&peer, tool, &args, ro_trusted.clone())
            .await
            .unwrap_or_else(|e| panic!("ro read {tool} failed: {e}"));
    }
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory ro reads pool with read_only");
    for (tool, args) in [
        ("task_create", json!({ "id": "nope", "title": "Nope" })),
        ("task_update", json!({ "task_id": "team-1", "title": "Nope" })),
        ("task_review", json!({ "task_id": "team-1", "verdict": "approve" })),
        ("task_link", json!({ "task_id": "team-1" })),
        ("task_decide", json!({ "task_id": "team-1", "action": "open" })),
        ("task_organize", json!({ "dry_run": true })),
        ("task_migrate", json!({ "dry_run": true })),
    ] {
        let err = call_env(&peer, tool, &args, ro_trusted.clone())
            .await
            .expect_err("ro write must fail closed");
        assert!(err.contains("mode=ro"), "{tool}: {err}");
    }
    assert_eq!(t_store.head_seq().unwrap(), team_seq_before);

    // 6. Personal turn: team-a read succeeds (distinct scope avoids hitting step 5's ro pool entry),
    //    bare team-a write denied, store: None hits personal.
    t_ro.lock().unwrap().clear();
    let mut p_stores = stores_map("rw", Some(&t_tok), true);
    p_stores["team-a"]["scope"] = json!("cross-read");
    let p_trusted = make_trusted(personal_scope.clone(), p_stores);
    call_env(&peer, "task_get", &json!({ "task_id": "team-1", "store": "team-a" }), p_trusted.clone())
        .await
        .expect("personal -> team-a read");
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory cross-store read sets read_only");
    let err = call_env(
        &peer,
        "task_create",
        &json!({ "id": "cross-1", "title": "Cross", "store": "team-a" }),
        p_trusted.clone(),
    )
    .await
    .expect_err("personal -> team-a bare write denied");
    assert!(err.contains("allowed_write"), "{err}");
    call_env(&peer, "task_create", &json!({ "id": "mine-1", "title": "Mine" }), p_trusted)
        .await
        .expect("personal store: None create");
    assert_eq!(p_store.node_get("mine-1").unwrap().unwrap().owner, "agent:alice-personal");
    assert_eq!(t_store.head_seq().unwrap(), team_seq_before);

    // 7. Token isolation: prior calls sent only t_tok (never p_tok); omitted team-a auth_token
    //    sends None; omitted socket fails closed under ambient IMP_STORE_AUTH_TOKEN or auth_token.
    {
        let mut prior = t_seen.lock().unwrap();
        assert!(!prior.is_empty(), "expected recorded team-a handshakes");
        assert!(prior.iter().all(|t| t.as_deref() == Some(t_tok.as_str())), "{prior:?}");
        assert!(!prior.iter().any(|t| t.as_deref() == Some(p_tok.as_str())));
        prior.clear();
    }
    let _ = call_env(
        &peer,
        "task_create",
        &json!({ "id": "unauth-1", "title": "Unauth" }),
        make_trusted(team_scope.clone(), stores_map("rw", None, true)),
    )
    .await
    .expect_err("unauthenticated team-a write must fail");
    {
        let recorded = t_seen.lock().unwrap().clone();
        assert_eq!(recorded, vec![None], "must send None, never personal token");
        assert!(!recorded.iter().any(|t| t.as_deref() == Some(p_tok.as_str())));
    }
    for tok in [Some(t_tok.as_str()), None] {
        let err = call_env(
            &peer,
            "task_list",
            &json!({}),
            make_trusted(team_scope.clone(), stores_map("rw", tok, false)),
        )
        .await
        .expect_err("non-primary without socket must fail closed");
        assert!(err.contains("permission denied"), "{err}");
    }

    // 8. Malformed turn_store fails closed; absent keeps single-store primary behavior.
    for bad_scope in [
        json!("postgres://u:secret@h/db"),
        json!({}),
        json!({ "origin_alias": "postgres://u:secret@h/db" }),
        json!({ "origin_alias": "team-a", "allowed_read": "bad" }),
    ] {
        let err = call_env(
            &peer,
            "task_list",
            &json!({}),
            BTreeMap::from([(TRUSTED_TURN_STORE.to_string(), bad_scope.clone())]),
        )
        .await
        .expect_err("malformed turn_store must fail closed");
        assert!(err.contains("permission denied"), "{bad_scope}: {err}");
        assert!(!err.contains("secret"), "{bad_scope}: leaked password in {err}");
    }
    call_env(&peer, "task_get", &json!({ "task_id": "mine-1" }), BTreeMap::new())
        .await
        .expect("absent turn_store reads primary");

    // 9. SingleUser primary PostgreSQL (origin_remote=true, origin_profile="shared", no cfg path)
    //    and PostgreSQL team-a UDS reads (opener rejects StoreOpenParams.read_only == true).
    let pg_target = "postgres://app:<redacted>@127.0.0.1:5432/main";
    let pg_sock = tmp.path().join("pg.sock");
    let pg_sec = [0x33u8; 32];
    let pg_tok = mint_store_auth_token(&pg_sec, None, "agent:lead").unwrap();
    let pg_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let pg_store = Store::from_backend_unhooked(Arc::clone(&pg_be));
    let (_pg_seen, pg_ro, pg_srv) =
        spawn_armed(&pg_sock, pg_sec, pg_target, Arc::clone(&pg_be), true);
    let pg_cfg = tmp.path().join("pg.toml");
    std::fs::write(&pg_cfg, "[store]\nbackend = \"postgres\"\n").unwrap();
    let mut pg_child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &pg_sock)
        .env(STORE_SOCKET_BACKEND_ENV, "postgres")
        .env(STORE_AUTH_TOKEN_ENV, &pg_tok)
        .env_remove(STORE_ADMIN_TOKEN_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_POSTGRES_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn pg tasks");
    let pg_peer = RpcPeer::spawn(
        BufReader::new(pg_child.stdout.take().unwrap()),
        pg_child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    pg_peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "agent:lead",
                "config": { "expose_task_crud": true },
                "host": HostContext {
                    store_target: Some(pg_target.into()),
                    config_path: Some(pg_cfg),
                    principal: Some("agent:lead".into()),
                    ..Default::default()
                }
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("pg hello");
    let pg_scope = TurnStoreScope {
        origin_alias: "default".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        initiating_principal: "human:owner".into(),
        provenance: "request".into(),
        ..Default::default()
    };
    call_env(
        &pg_peer,
        "task_create",
        &json!({ "id": "pg-1", "title": "PG Task" }),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&pg_scope).unwrap(),
        )]),
    )
    .await
    .expect("pg primary write without trusted.stores");
    call_env(
        &pg_peer,
        "task_get",
        &json!({ "task_id": "pg-1" }),
        BTreeMap::from([
            (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(&pg_scope).unwrap()),
            (
                "stores".to_string(),
                json!({
                    "default": {
                        "path": pg_target,
                        "principal": "agent:lead",
                        "primary": true,
                        "mode": "rw",
                        "remote": true,
                        "store_uid": "",
                    }
                }),
            ),
        ]),
    )
    .await
    .expect("pg primary read with empty store_uid");

    // PostgreSQL team-a UDS reads omit read_only (opener rejects read_only=true); writes fail closed.
    let pg_seq_before = pg_store.head_seq().unwrap();
    let pg_team_stores = |mode: &str| {
        let mut m = stores_map(mode, Some(&pg_tok), false);
        m["team-a"]["path"] = json!(pg_target);
        m["team-a"]["socket"] = json!(pg_sock.to_string_lossy());
        m["team-a"]["principal"] = json!("agent:lead");
        m["team-a"]["store_uid"] = json!("");
        m
    };
    pg_ro.lock().unwrap().clear();
    call_env(
        &peer,
        "task_get",
        &json!({ "task_id": "pg-1" }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect("pg team-a mode=ro read");
    let err = call_env(
        &peer,
        "task_create",
        &json!({ "id": "pg-nope", "title": "Nope" }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect_err("pg team-a mode=ro write denied");
    assert!(err.contains("mode=ro"), "{err}");
    call_env(
        &peer,
        "task_get",
        &json!({ "task_id": "pg-1", "store": "team-a" }),
        make_trusted(personal_scope.clone(), pg_team_stores("rw")),
    )
    .await
    .expect("pg personal -> team-a mode=rw read");
    let err = call_env(
        &peer,
        "task_create",
        &json!({ "id": "pg-cross", "title": "Cross", "store": "team-a" }),
        make_trusted(personal_scope, pg_team_stores("rw")),
    )
    .await
    .expect_err("pg personal -> team-a write denied");
    assert!(err.contains("allowed_write"), "{err}");
    assert_eq!(pg_ro.lock().unwrap().as_slice(), &[false]);
    assert_eq!(pg_store.head_seq().unwrap(), pg_seq_before);

    // Host-only tasks/migrate resolves store: "default" to the single-store primary.
    pg_peer
        .call(
            METHOD_TASKS_MIGRATE,
            json!({ "store": "default", "dry_run": true }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("host tasks/migrate store=default on single-store primary");
    let pre_slot = TaskStoreSlot::with_store(
        Arc::new(impromptu_store::in_memory_store()),
        Caller::new("agent:lead"),
        TasksConfig::default(),
    );
    pre_slot
        .engine_for_store(Some("default"))
        .expect("preconfigured slot resolves store=default");

    // SQLite file-path UDS reads still send read_only = true.
    let sq_db = tmp.path().join("team.db").to_string_lossy().into_owned();
    let sq_sock = tmp.path().join("sq.sock");
    let (_sq_seen, sq_ro, sq_srv) = spawn_armed(&sq_sock, t_sec, &sq_db, Arc::clone(&t_be), false);
    let mut sq_stores = stores_map("ro", Some(&t_tok), false);
    sq_stores["team-a"]["path"] = json!(sq_db);
    sq_stores["team-a"]["socket"] = json!(sq_sock.to_string_lossy());
    call_env(
        &peer,
        "task_get",
        &json!({ "task_id": "team-1" }),
        make_trusted(team_scope, sq_stores),
    )
    .await
    .expect("sqlite team-a mode=ro read");
    assert_eq!(sq_ro.lock().unwrap().as_slice(), &[true], "sqlite ro read sets read_only");

    // In-proc PULSE_COLLECT_TASKS rejects non-string /config/store.
    {
        use impromptu_core::{Context, Event, Input, Plugin};
        use impromptu_tasks::{Tasks, PULSE_COLLECT_TASKS};
        let mut ctx = Context::new();
        Tasks::with_store(
            Arc::new(impromptu_store::in_memory_store()),
            Caller::new("agent:lead"),
            TasksConfig::default(),
        )
        .with_pulse(true)
        .register(&mut ctx)
        .unwrap();
        let pulse_fn = ctx.funcs.iter().find(|f| f.name == PULSE_COLLECT_TASKS).unwrap().clone();
        let err = pulse_fn
            .invoke(
                Input::new(
                    PULSE_COLLECT_TASKS,
                    Event::new(PULSE_COLLECT_TASKS, json!({ "config": { "store": 123 } })),
                    1,
                ),
                None,
            )
            .await
            .expect_err("non-string /config/store must fail closed");
        assert!(err.contains("config.store"), "{err}");
    }

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = pg_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    pg_peer.close();
    let _ = child.wait().await;
    let _ = pg_child.wait().await;
    p_srv.abort();
    t_srv.abort();
    pg_srv.abort();
    sq_srv.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tasks_oop_pulse_routes_via_trusted_turn_store_and_host_rpc_enforces_ro_uid() {
    use impromptu_core::plugin::lifecycle::EventEnvelope;
    use impromptu_core::tool::trust::TRUSTED_TURN_STORE_KEY as TRUSTED_TURN_STORE;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::{
        build_store_registry_with_auth, mint_store_auth_token, StoreServerAuth,
        STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_BACKEND_ENV,
    };
    use impromptu_tasks::{EVENT_PULSE_COLLECTED, PULSE_COLLECT_TASKS};
    use std::path::Path;

    fn norm_key(raw: &str) -> String {
        if raw.contains("://") || raw == "memory" {
            return raw.to_string();
        }
        std::fs::canonicalize(raw)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| raw.to_string())
    }

    struct RoutingOpener(BTreeMap<String, Arc<dyn StoreBackend>>);
    impl StoreServerOpener for RoutingOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            let key = norm_key(&params.target);
            let be = self.0.get(&key).ok_or_else(|| {
                RpcError::new(RpcErrorCode::NotFound, format!("unknown test target: {key}"))
            })?;
            Ok(OpenedStore {
                backend: Arc::clone(be),
                backend_name: "memory".into(),
                path: (key != "memory").then_some(key),
                shared_hooks: None,
            })
        }
    }

    async fn spawn_server(
        sock: &Path,
        opener: Arc<dyn StoreServerOpener>,
        auth: StoreServerAuth,
    ) -> tokio::task::JoinHandle<()> {
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let sd = impromptu_core::CancellationToken::new();
                let reg = build_store_registry_with_auth(
                    "tasks-test",
                    Some("0.1.0"),
                    Arc::clone(&opener),
                    auth.clone(),
                    sd.clone(),
                )
                .unwrap();
                tokio::spawn(async move {
                    let (r, w) = stream.into_split();
                    RpcPeer::serve(BufReader::new(r), w, reg, Some(sd)).await;
                });
            }
        })
    }

    async fn spawn_tasks(
        sock: &Path,
        auth_token: Option<&str>,
        store_target: Option<&str>,
        config_path: Option<&Path>,
    ) -> (tokio::process::Child, RpcPeer) {
        let bin = find_tasks_host_bin();
        let mut cmd = Command::new(&bin);
        cmd.env(STORE_SOCKET_ENV, sock)
            .env_remove(STORE_ADMIN_TOKEN_ENV)
            .env_remove(STORE_SOCKET_BACKEND_ENV)
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_CONFIG_PATH")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match auth_token {
            Some(t) => cmd.env(STORE_AUTH_TOKEN_ENV, t),
            None => cmd.env_remove(STORE_AUTH_TOKEN_ENV),
        };
        let mut child = cmd.spawn().expect("spawn impromptu-tasks");
        let peer = RpcPeer::spawn(
            BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
            RpcRegistry::new(),
        );
        peer.call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "agent:alice-personal",
                "config": { "expose_task_crud": true },
                "group_configs": { "task_pulse": { "enabled": true, "config": {} } },
                "host": HostContext {
                    principal: Some("agent:alice-personal".into()),
                    store_target: store_target.map(str::to_string),
                    config_path: config_path.map(Path::to_path_buf),
                    ..Default::default()
                }
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("tasks hello");
        (child, peer)
    }

    async fn call_pulse(
        peer: &RpcPeer,
        payload: Value,
        trusted: BTreeMap<String, Value>,
    ) -> Result<Value, String> {
        let env = EventEnvelope {
            kind: PULSE_COLLECT_TASKS.into(),
            turn: 1,
            payload,
            trusted,
            ..Default::default()
        };
        peer.call(
            METHOD_EVENT_HANDLE,
            serde_json::to_value(env).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .map_err(|e| e.message)
    }

    let pulse_task_ids = |res: &Value| -> Vec<String> {
        let emit = res["emit"].as_array().unwrap();
        assert_eq!(emit.len(), 1, "{res}");
        assert_eq!(emit[0]["kind"], EVENT_PULSE_COLLECTED);
        emit[0]["payload"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|it| it["meta"]["task_id"].as_str().unwrap().to_string())
            .collect()
    };

    let tmp = TempDir::new().unwrap();
    let p_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let t_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let p_store = Arc::new(Store::from_backend_unhooked(Arc::clone(&p_be)));
    let t_store = Arc::new(Store::from_backend_unhooked(Arc::clone(&t_be)));
    let owner = Caller::new("human:owner");
    TaskEngine::new(p_store.clone())
        .create(
            &owner,
            TaskCreateReq {
                id: Some("p-dec".into()),
                title: "Personal decision".into(),
                status: Some(TaskStatus::NeedsDecision),
                ..Default::default()
            },
        )
        .unwrap();
    TaskEngine::new(t_store.clone())
        .create(
            &owner,
            TaskCreateReq {
                id: Some("t-dec".into()),
                title: "Team decision".into(),
                status: Some(TaskStatus::NeedsDecision),
                ..Default::default()
            },
        )
        .unwrap();

    // 1. OOP PULSE_COLLECT_TASKS via EventEnvelope.trusted["turn_store"].
    let p_sock = tmp.path().join("p.sock");
    let t_sock = tmp.path().join("t.sock");
    let p_sec = [0x71u8; 32];
    let t_sec = [0x72u8; 32];
    let p_tok = mint_store_auth_token(&p_sec, None, "agent:alice-personal").unwrap();
    let t_tok = mint_store_auth_token(&t_sec, None, "agent:alice--lead").unwrap();
    let p_srv = spawn_server(
        &p_sock,
        Arc::new(SharedMemoryOpener(Arc::clone(&p_be))),
        StoreServerAuth::with_secret(p_sec, None).with_primary_target("memory"),
    )
    .await;
    let t_srv = spawn_server(
        &t_sock,
        Arc::new(SharedMemoryOpener(Arc::clone(&t_be))),
        StoreServerAuth::with_secret(t_sec, None).with_primary_target("memory"),
    )
    .await;

    let (mut child, peer) = spawn_tasks(&p_sock, Some(&p_tok), Some("memory"), None).await;
    let stores = json!({
        "personal": {
            "path": "memory",
            "principal": "agent:alice-personal",
            "primary": true,
            "mode": "rw",
        },
        "team-a": {
            "path": "memory",
            "socket": t_sock.to_string_lossy(),
            "auth_token": t_tok,
            "principal": "agent:alice--lead",
            "primary": false,
            "mode": "ro",
            "remote": true,
        },
    });
    let team_trusted = BTreeMap::from([
        ("principal".into(), json!("agent:alice-personal")),
        ("stores".into(), stores.clone()),
        (
            TRUSTED_TURN_STORE.into(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "team-a".into(),
                origin_profile: "shared".into(),
                origin_remote: true,
                allowed_read: vec!["team-a".into()],
                allowed_write: vec![],
                ..Default::default()
            })
            .unwrap(),
        ),
    ]);
    let personal_trusted = BTreeMap::from([
        ("principal".into(), json!("agent:alice-personal")),
        ("stores".into(), stores),
        (
            TRUSTED_TURN_STORE.into(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "personal".into(),
                origin_profile: "personal".into(),
                allowed_read: vec!["personal".into(), "team-a".into()],
                allowed_write: vec!["personal".into()],
                ..Default::default()
            })
            .unwrap(),
        ),
    ]);

    let absent = call_pulse(&peer, json!({}), BTreeMap::new()).await.expect("absent primary pulse");
    assert_eq!(pulse_task_ids(&absent), vec!["p-dec"]);
    let team_res = call_pulse(&peer, json!({}), team_trusted.clone()).await.expect("team-a pulse");
    assert_eq!(pulse_task_ids(&team_res), vec!["t-dec"]);
    let cross_res = call_pulse(&peer, json!({ "config": { "store": "team-a" } }), personal_trusted)
        .await
        .expect("personal -> team-a pulse");
    assert_eq!(pulse_task_ids(&cross_res), vec!["t-dec"]);
    let deny = call_pulse(&peer, json!({ "config": { "store": "personal" } }), team_trusted.clone())
        .await
        .expect_err("team-a -> personal pulse denied");
    assert!(deny.contains("permission denied"), "{deny}");
    for bad_store in [json!(123), json!(true), json!(["team-a"]), json!({})] {
        let err = call_pulse(&peer, json!({ "config": { "store": bad_store } }), BTreeMap::new())
            .await
            .expect_err("non-string /config/store denied");
        assert!(err.contains("config.store"), "{err}");
    }
    for bad_scope in [
        json!("postgres://u:s3cr3t_pw@h/db"),
        json!({}),
        json!({ "origin_alias": "team-a", "allowed_read": 9 }),
    ] {
        let err = call_pulse(
            &peer,
            json!({}),
            BTreeMap::from([(TRUSTED_TURN_STORE.into(), bad_scope)]),
        )
        .await
        .expect_err("malformed turn_store denied");
        assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{err}");
    }
    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = child.wait().await;

    // Unconfigured primary without turn_store/store_hint still returns empty EventHandleResult.
    let (mut empty_child, empty_peer) = spawn_tasks(&p_sock, None, None, None).await;
    let empty_res = call_pulse(&empty_peer, json!({}), BTreeMap::new()).await.expect("empty pulse");
    assert!(empty_res["emit"].as_array().is_none_or(Vec::is_empty), "{empty_res}");
    let empty_stamped = call_pulse(
        &empty_peer,
        json!({}),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.into(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "default".into(),
                origin_profile: "personal".into(),
                allowed_read: vec!["default".into()],
                ..Default::default()
            })
            .unwrap(),
        )]),
    )
    .await
    .expect_err("stamped pulse without primary target fails closed");
    assert!(empty_stamped.contains("permission denied"), "{empty_stamped}");
    let _ = empty_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    empty_peer.close();
    let _ = empty_child.wait().await;

    // 2. Host-RPC tasks/migrate enforces mode = "ro" and pinned store_uid on effective == None
    //    and direct paths (incl. symlink) matching [[stores]].
    let p_db = tmp.path().join("p.db");
    let ro_db = tmp.path().join("ro.db");
    let ro_link = tmp.path().join("ro_link.db");
    std::fs::write(&p_db, b"").unwrap();
    std::fs::write(&ro_db, b"").unwrap();
    std::os::unix::fs::symlink(&ro_db, &ro_link).unwrap();
    let p_uid = p_store.sync_meta().unwrap().store_uid;
    let wrong_uid = "00000000000000000000000000000000";
    assert_ne!(p_uid, wrong_uid);
    let r_sock = tmp.path().join("r.sock");
    let r_srv = spawn_server(
        &r_sock,
        Arc::new(RoutingOpener(BTreeMap::from([
            (norm_key(&p_db.to_string_lossy()), Arc::clone(&p_be)),
            (norm_key(&ro_db.to_string_lossy()), Arc::clone(&t_be)),
        ]))),
        StoreServerAuth::unarmed(),
    )
    .await;
    let cfg_path = tmp.path().join("cfg.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = {:?}\nprimary = true\nmode = \"ro\"\n",
            p_db.to_string_lossy()
        ),
    )
    .unwrap();
    let (mut h_child, h_peer) =
        spawn_tasks(&r_sock, None, Some(&p_db.to_string_lossy()), Some(&cfg_path)).await;
    let err = h_peer
        .call(METHOD_TASKS_MIGRATE, json!({ "dry_run": true }), Some(Duration::from_secs(5)), None)
        .await
        .expect_err("ro primary tasks/migrate denied");
    assert!(err.message.contains("mode=ro"), "{}", err.message);

    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = {:?}\nprimary = true\nmode = \"rw\"\nstore_uid = {:?}\n\
             [[stores]]\nalias = \"archive\"\npath = {:?}\nmode = \"ro\"\n",
            p_db.to_string_lossy(),
            wrong_uid,
            ro_db.to_string_lossy()
        ),
    )
    .unwrap();
    let uid_err = h_peer
        .call(METHOD_TASKS_MIGRATE, json!({ "dry_run": true }), Some(Duration::from_secs(5)), None)
        .await
        .expect_err("mismatched primary store_uid denied");
    assert!(uid_err.message.contains("store_uid mismatch"), "{}", uid_err.message);
    let direct_uid_err = h_peer
        .call(
            METHOD_TASKS_MIGRATE,
            json!({ "store": p_db.to_string_lossy(), "dry_run": true }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("mismatched direct-path store_uid denied");
    assert!(direct_uid_err.message.contains("store_uid mismatch"), "{}", direct_uid_err.message);
    for target in [
        "archive".to_string(),
        ro_db.to_string_lossy().into_owned(),
        ro_link.to_string_lossy().into_owned(),
    ] {
        let ro_err = h_peer
            .call(
                METHOD_TASKS_MIGRATE,
                json!({ "store": target, "dry_run": true }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err("ro direct/alias tasks/migrate denied");
        assert!(ro_err.message.contains("mode=ro"), "{target}: {}", ro_err.message);
    }
    let _ = h_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    h_peer.close();
    let _ = h_child.wait().await;

    p_srv.abort();
    t_srv.abort();
    r_srv.abort();
}

#[test]
fn migrate_cli_enforces_store_members_only_multi_user_and_preserves_single_user() {
    use impromptu_core::state::{ColSpec, ColType, SqlVal, TableSpec, DEFAULT_HUMAN_PRINCIPAL};
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_tasks::{run_migrate_cli_with_host, TASKS_MIGRATION_V1_NODE_ID};

    let dir = TempDir::new().unwrap();
    let empty_cfg = dir.path().join("config.toml");
    std::fs::write(&empty_cfg, "").unwrap();
    let cfg_arg = empty_cfg.to_string_lossy().into_owned();

    let members_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };

    // 1. SingleUser parity: absent and empty store_members (no store:meta) default to human:owner.
    for (name, create_empty) in [("absent.db", false), ("empty.db", true)] {
        let db_path = dir.path().join(name);
        {
            let store = open_store_path(&db_path).expect("open sqlite store");
            if create_empty {
                store
                    .ensure_table_spec(&members_spec)
                    .expect("ensure empty store_members");
            }
            assert!(store.node_get(STORE_META_NODE_ID).unwrap().is_none());
        }
        let db_arg = db_path.to_string_lossy().into_owned();
        let out = run_migrate_cli_with_host(
            &[
                "--store".into(),
                db_arg,
                "--config".into(),
                cfg_arg.clone(),
                "--apply".into(),
            ],
            &DefaultPluginStoreHost,
        )
        .unwrap_or_else(|e| panic!("{name}: expected SingleUser default to succeed, got {e}"));
        assert!(out.contains("\"dry_run\": false"), "{name}: {out}");
        let reopened = open_store_path(&db_path).expect("reopen sqlite store");
        let marker = reopened
            .node_get(TASKS_MIGRATION_V1_NODE_ID)
            .unwrap()
            .expect("migration marker");
        assert_eq!(marker.owner, DEFAULT_HUMAN_PRINCIPAL, "{name}");
    }

    // 2. Populated store_members (silent: false, versioned: true) with no store:meta and no
    //    [plugins.rbac.tenancy] in config.toml enforces MultiUser principal validation.
    let mu_db = dir.path().join("members_only.db");
    {
        let store = open_store_path(&mu_db).expect("open sqlite store");
        store
            .ensure_table_spec(&members_spec)
            .expect("ensure store_members");
        let alice = Caller::human("alice").unwrap();
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:alice".into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:alice".into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: "human:alice".into(),
                    silent: false,
                }],
            )
            .expect("seed store_members row");
        assert!(store.node_get(STORE_META_NODE_ID).unwrap().is_none());
    }
    let mu_arg = mu_db.to_string_lossy().into_owned();

    let err_missing = run_migrate_cli_with_host(
        &[
            "--store".into(),
            mu_arg.clone(),
            "--config".into(),
            cfg_arg.clone(),
        ],
        &DefaultPluginStoreHost,
    )
    .expect_err("missing --principal must be rejected on store_members-only MultiUser");
    assert!(
        err_missing.contains("permission denied") && err_missing.contains("--principal"),
        "{err_missing}"
    );

    for bad in ["human", "Human", DEFAULT_HUMAN_PRINCIPAL, "HUMAN:OWNER"] {
        let err = run_migrate_cli_with_host(
            &[
                "--store".into(),
                mu_arg.clone(),
                "--config".into(),
                cfg_arg.clone(),
                "--principal".into(),
                bad.into(),
            ],
            &DefaultPluginStoreHost,
        )
        .unwrap_err();
        assert!(
            err.contains("permission denied"),
            "{bad}: expected permission denied, got {err}"
        );
    }

    let ok = run_migrate_cli_with_host(
        &[
            "--store".into(),
            mu_arg,
            "--config".into(),
            cfg_arg,
            "--principal".into(),
            "human:alice".into(),
            "--apply".into(),
        ],
        &DefaultPluginStoreHost,
    )
    .expect("--principal human:alice must succeed on store_members-only MultiUser");
    assert!(ok.contains("\"dry_run\": false"), "{ok}");
    let reopened = open_store_path(&mu_db).expect("reopen sqlite store");
    let marker = reopened
        .node_get(TASKS_MIGRATION_V1_NODE_ID)
        .unwrap()
        .expect("migration marker");
    assert_eq!(marker.owner, "human:alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_oop_binary_store_bridge_parity_and_fail_closed() {
    use impromptu_core::plugin::Capability;
    use impromptu_core::state::{
        BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_READ, BRIDGE_METHOD_STORE_TRY_READ_TABLE,
        PERMISSION_DENIED_PREFIX, TRUSTED_TURN_STORE,
    };
    use impromptu_store::{exec_store_bridge_rpc, in_memory_store};
    use impromptu_tasks::{
        create_task_in_store, register_tasks_graph_schemas, EVENT_PULSE_COLLECTED,
        PULSE_COLLECT_TASKS, TASKS_DAG_EPOCH_NODE_ID, TASKS_SEQ_NODE_ID,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Verify least-privilege manifest capabilities (tables + exact read_tables = ["store_members"]).
    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        TASKS_PLUGIN_TOML,
        Some(&PluginPolicyConfig { grant_manifest: true, ..Default::default() }),
    )
    .expect("parse tasks plugin.toml");
    for cap in [Capability::GraphRead, Capability::GraphWrite, Capability::Tables] {
        assert!(spec.allowed.allows(cap), "missing capability {cap:?}");
    }
    assert_eq!(spec.read_tables, vec!["store_members".to_string()]);
    assert!(spec.write_tables.is_empty());

    let store = in_memory_store();
    store.register_graph_schemas(register_tasks_graph_schemas).unwrap();
    let alice = Caller::human("alice").unwrap();
    // Seed a human-owned task (plus tasks:seq & tasks:dag_epoch owned by human:alice) to prove
    // cross-owner updates over BridgeStoreBackend preserve owner via OMITTED_ACTOR.
    let seeded_parent = create_task_in_store(
        &store,
        &alice,
        TaskCreateReq { title: "Alice parent".into(), ..Default::default() },
    )
    .unwrap();
    let seeded_child = create_task_in_store(
        &store,
        &alice,
        TaskCreateReq {
            title: "Alice child".into(),
            depends_on: vec![seeded_parent.task.id.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(store.node_get(TASKS_SEQ_NODE_ID).unwrap().unwrap().owner, "human:alice");
    assert_eq!(store.node_get(TASKS_DAG_EPOCH_NODE_ID).unwrap().unwrap().owner, "human:alice");

    let rpc_count = Arc::new(AtomicUsize::new(0));
    let mut host_reg = host_registry_with_state(BTreeMap::new());
    for method in [
        BRIDGE_METHOD_STORE_READ,
        BRIDGE_METHOD_STORE_TRY_READ_TABLE,
        BRIDGE_METHOD_STORE_COMMIT,
    ] {
        let st = store.clone();
        let cnt = Arc::clone(&rpc_count);
        host_reg.register_rpc(method, move |params: Value| {
            let st = st.clone();
            let cnt = Arc::clone(&cnt);
            async move {
                cnt.fetch_add(1, Ordering::SeqCst);
                tokio::task::spawn_blocking(move || {
                    exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, format!("join: {e}")))?
            }
        })
        .expect("register bridge rpc");
    }

    let bin = find_tasks_bin().expect("impromptu-tasks binary must be discoverable");
    let mut child = Command::new(&bin)
        .env_remove(STORE_SOCKET_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn standalone impromptu-tasks");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        host_reg,
    );
    let timeout = Some(Duration::from_secs(5));
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("bridge.toml");

    // 1. plugin/hello with mismatched pinned store_uid succeeds with 0 bridge RPCs (no deadlock);
    //    the subsequent blocking tool call fails closed on store_uid mismatch.
    let real_uid = store.sync_meta().unwrap().store_uid;
    let wrong_uid = "00000000000000000000000000000000";
    assert_ne!(real_uid, wrong_uid);
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = \"memory\"\nprimary = true\nstore_uid = {wrong_uid:?}\n"
        ),
    )
    .unwrap();
    let hello = |target: &str, cfg: Option<PathBuf>, granted: Vec<&str>| {
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "worker-bridge",
            "granted": granted,
            "config": { "expose_task_crud": true },
            "group_configs": {
                "tasks": { "enabled": true, "config": { "expose_task_crud": true } },
                "task_pulse": { "enabled": true },
                "task_freshness": { "enabled": true },
                "task_organize": { "enabled": true },
            },
            "host": HostContext {
                principal: Some("human:alice".into()),
                store_target: Some(target.into()),
                config_path: cfg,
                ..Default::default()
            }
        })
    };
    let full_caps = vec!["tools", "events.blocking", "events.emit", "tables", "graph.read", "graph.write"];
    let _: Value = peer
        .call(METHOD_PLUGIN_HELLO, hello("memory", Some(cfg_path.clone()), full_caps.clone()), timeout, None)
        .await
        .expect("hello must not block on deferred UID check");
    assert_eq!(rpc_count.load(Ordering::SeqCst), 0, "hello must issue 0 bridge RPCs");

    let uid_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "task_list", "turn": 1, "args": {} }),
            timeout,
            None,
        )
        .await
        .expect_err("mismatched pinned store_uid must fail closed");
    assert!(uid_err.message.contains("store_uid mismatch"), "{}", uid_err.message);

    // 2. mode = "ro" primary denies writes with Forbidden while allowing reads.
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = \"memory\"\nprimary = true\nmode = \"ro\"\nstore_uid = {real_uid:?}\n"
        ),
    )
    .unwrap();
    let ro_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "task_create", "turn": 2, "args": { "title": "Denied RO" } }),
            timeout,
            None,
        )
        .await
        .expect_err("ro primary write must fail closed");
    assert_eq!(ro_err.code, RpcErrorCode::Forbidden.code());
    assert!(ro_err.message.contains("mode=ro"), "{}", ro_err.message);

    // 3. Switch to rw + non-primary attachment; verify unstaffed CRUD, DAG link, readiness,
    //    cross-owner update preserving human:alice owner, pulse.collect.tasks, and cron.tick.
    let other_db = tmp.path().join("other.db");
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = \"memory\"\nprimary = true\nmode = \"rw\"\nstore_uid = {real_uid:?}\n\
             [[stores]]\nalias = \"team\"\npath = {:?}\nmode = \"rw\"\n",
            other_db.to_string_lossy()
        ),
    )
    .unwrap();
    let created_res: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "task_create", "turn": 3, "args": { "title": "Bridged task" } }),
            timeout,
            None,
        )
        .await
        .expect("unstaffed task_create over bridge");
    let created_json: Value = serde_json::from_str(created_res["text"].as_str().unwrap()).unwrap();
    let bridged_id = created_json["task"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        store.node_get(&bridged_id).unwrap().unwrap().owner,
        "agent:plugin.tasks"
    );
    assert_eq!(
        store.node_get(TASKS_SEQ_NODE_ID).unwrap().unwrap().owner,
        "human:alice",
        "tasks:seq owner must be preserved via OMITTED_ACTOR"
    );

    // Cross-owner update on human:alice's task preserves node.owner.
    let _: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_update",
                "turn": 4,
                "args": { "task_id": seeded_child.task.id, "summary": "Updated over bridge" }
            }),
            timeout,
            None,
        )
        .await
        .expect("cross-owner task_update over bridge");
    assert_eq!(
        store.node_get(&seeded_child.task.id).unwrap().unwrap().owner,
        "human:alice"
    );

    // DAG link bumps tasks:dag_epoch while preserving human:alice owner; get/list/readiness work.
    let _: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_link",
                "turn": 5,
                "args": { "task_id": bridged_id, "add_depends_on": [seeded_parent.task.id] }
            }),
            timeout,
            None,
        )
        .await
        .expect("task_link over bridge");
    assert_eq!(
        store.node_get(TASKS_DAG_EPOCH_NODE_ID).unwrap().unwrap().owner,
        "human:alice"
    );
    for (name, args) in [
        ("task_get", json!({ "task_id": bridged_id })),
        ("task_list", json!({})),
        ("task_readiness", json!({ "task_id": bridged_id })),
        ("task_organize", json!({ "dry_run": true })),
        ("task_migrate", json!({ "dry_run": true })),
    ] {
        let _: Value = peer
            .call(METHOD_TOOLS_CALL, json!({ "name": name, "turn": 6, "args": args }), timeout, None)
            .await
            .unwrap_or_else(|e| panic!("{name} over bridge failed: {e}"));
    }

    let pulse_res: Value = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({ "kind": PULSE_COLLECT_TASKS, "payload": {}, "turn": 7 }),
            timeout,
            None,
        )
        .await
        .expect("pulse.collect.tasks over bridge");
    assert!(
        pulse_res["emit"]
            .as_array()
            .is_some_and(|a| a.iter().any(|e| e["kind"] == EVENT_PULSE_COLLECTED)),
        "{pulse_res}"
    );
    let _: Value = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({ "kind": EVENT_CRON_TICK, "payload": {}, "turn": 8 }),
            timeout,
            None,
        )
        .await
        .expect("cron.tick over bridge must run on blocking pool without panicking");

    // 4. Staffing edges targeting agent:* / human:* fail closed with Forbidden over the bridge.
    for args in [
        json!({ "title": "Staffed agent", "owner": "agent:worker1" }),
        json!({ "title": "Staffed human", "reviewers": ["human:alice"] }),
    ] {
        let err = peer
            .call(
                METHOD_TOOLS_CALL,
                json!({ "name": "task_create", "turn": 9, "args": args }),
                timeout,
                None,
            )
            .await
            .expect_err("staffing edge to actor must fail closed over Store bridge");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{}", err.message);
    }

    // 5. Explicit non-primary alias, direct target (password redacted), and trusted turn_store /
    //    stores fail closed with Forbidden.
    for bad_store in ["team", "unknown_alias", "postgres://user:s3cr3t@127.0.0.1:5432/db"] {
        let err = peer
            .call(
                METHOD_TOOLS_CALL,
                json!({ "name": "task_list", "turn": 10, "args": { "store": bad_store } }),
                timeout,
                None,
            )
            .await
            .expect_err("non-primary/direct store must fail closed in standalone OOP");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{bad_store}: {}", err.message);
        assert!(err.message.contains(PERMISSION_DENIED_PREFIX), "{bad_store}: {}", err.message);
        assert!(!err.message.contains("s3cr3t"), "{bad_store}: leaked password: {}", err.message);
    }
    let mig_err = peer
        .call(
            METHOD_TASKS_MIGRATE,
            json!({ "store": "postgres://user:s3cr3t@127.0.0.1:5432/db", "dry_run": true }),
            timeout,
            None,
        )
        .await
        .expect_err("direct target tasks/migrate must fail closed");
    assert_eq!(mig_err.code, RpcErrorCode::Forbidden.code(), "{}", mig_err.message);
    assert!(!mig_err.message.contains("s3cr3t"), "{}", mig_err.message);

    let scoped_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "task_list",
                "turn": 11,
                "args": {},
                "trusted": {
                    TRUSTED_TURN_STORE: {
                        "origin_alias": "personal",
                        "allowed_read": ["personal"],
                        "allowed_write": ["personal"]
                    }
                }
            }),
            timeout,
            None,
        )
        .await
        .expect_err("trusted turn_store must fail closed without PluginStoreHost");
    assert_eq!(scoped_err.code, RpcErrorCode::Forbidden.code(), "{}", scoped_err.message);

    // 6. Re-hello with withheld capabilities fails closed without issuing bridge RPCs.
    let _: Value = peer
        .call(METHOD_PLUGIN_HELLO, hello("memory", None, vec!["tools"]), timeout, None)
        .await
        .expect("re-hello without graph caps");
    let before = rpc_count.load(Ordering::SeqCst);
    let no_read = peer
        .call(METHOD_TOOLS_CALL, json!({ "name": "task_list", "turn": 12, "args": {} }), timeout, None)
        .await
        .expect_err("withheld graph.read must fail closed");
    assert_eq!(no_read.code, RpcErrorCode::Forbidden.code());
    let no_write = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "task_create", "turn": 13, "args": { "title": "Nope" } }),
            timeout,
            None,
        )
        .await
        .expect_err("withheld graph.write must fail closed");
    assert_eq!(no_write.code, RpcErrorCode::Forbidden.code());
    let cron_empty: Value = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({ "kind": EVENT_CRON_TICK, "payload": {}, "turn": 14 }),
            timeout,
            None,
        )
        .await
        .expect("cron.tick without graph.read returns empty");
    assert!(cron_empty["emit"].as_array().is_none_or(|a| a.is_empty()));
    assert_eq!(rpc_count.load(Ordering::SeqCst), before, "withheld caps must issue 0 bridge RPCs");

    // 7. Re-hello with noop target invalidates cached engine and stays storeless (0 bridge RPCs).
    let _: Value = peer
        .call(METHOD_PLUGIN_HELLO, hello("noop", None, full_caps), timeout, None)
        .await
        .expect("re-hello noop");
    let noop_err = peer
        .call(METHOD_TOOLS_CALL, json!({ "name": "task_list", "turn": 15, "args": {} }), timeout, None)
        .await
        .expect_err("noop target stays storeless in standalone bridged mode");
    assert!(noop_err.message.contains("requires a Store target"), "{}", noop_err.message);
    assert_eq!(rpc_count.load(Ordering::SeqCst), before, "noop must issue 0 bridge RPCs");

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let status = child.wait().await.expect("wait standalone impromptu-tasks");
    assert!(status.success(), "impromptu-tasks exited with {status}");
}

