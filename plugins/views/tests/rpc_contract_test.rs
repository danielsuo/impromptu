//! Manifest-vs-`PluginBuilder` parity, Gemini/OpenAPI schema cleanliness (zero `"const"` or
//! `"oneOf"` across all exported `view_*` tool parameter schemas), clean group disablement,
//! in-process `run_plugin_io_with_env`, and live OOP stdio `impromptu-views` JSON-RPC v1 tests.

use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_hello_surface_methods, ConfigReloadResult,
    GroupConfigEntry, HelloReply, HostContext, PluginPolicyConfig, ToolCallResult,
    METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_store::{
    run_unix_store_server, MemoryBackend, NodeKind, NodeSchema, OpenedStore, ProtectedWrites,
    ProtectedWritesRules, StoreBackend, StoreHooks, StoreOpenParams, StoreServerOpener,
    STORE_SOCKET_ENV,
};
use impromptu_turn::plugin::validate_hello_methods;
use impromptu_turn::DoorClass;
use impromptu_views::*;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::BufReader;
use tokio::process::Command;

struct SharedMemoryOpener {
    backend: Arc<dyn StoreBackend>,
    hooks: Arc<StoreHooks>,
}

impl StoreServerOpener for SharedMemoryOpener {
    fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        Ok(OpenedStore {
            backend: Arc::clone(&self.backend),
            backend_name: "memory".into(),
            path: None,
            shared_hooks: Some(Arc::clone(&self.hooks)),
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
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    items.sort();
    items
}

fn assert_gemini_clean_schema(value: &Value, path: &str) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                assert!(
                    k != "const" && k != "oneOf",
                    "forbidden Gemini/OpenAPI keyword `{k}` at {path}.{k}: {value}"
                );
                if matches!(k.as_str(), "properties" | "$defs" | "definitions") {
                    if let Some(sub) = v.as_object() {
                        for (prop, pschema) in sub {
                            assert_gemini_clean_schema(pschema, &format!("{path}.{k}.{prop}"));
                        }
                        continue;
                    }
                }
                assert_gemini_clean_schema(v, &format!("{path}.{k}"));
            }
        }
        Value::Array(arr) => {
            for (idx, item) in arr.iter().enumerate() {
                assert_gemini_clean_schema(item, &format!("{path}[{idx}]"));
            }
        }
        _ => {}
    }
}

fn sample_rpc_spec() -> Value {
    json!({
        "v": 1,
        "id": "rpc_pulse",
        "title": "RPC Pulse",
        "layout": "stack",
        "sources": {
            "tasks": {
                "read": { "Nodes": { "tags": ["task"], "limit": 25 } }
            }
        },
        "atoms": [
            {
                "kind": "metric_chip",
                "source": "tasks",
                "agg": "count",
                "label": "Tasks",
                "unit": "tasks",
                "explain": "Bounded count of task nodes in Store.",
                "empty_label": "No tasks"
            }
        ]
    })
}

async fn call_typed<T: DeserializeOwned>(peer: &RpcPeer, method: &str, params: Value) -> T {
    let raw = peer
        .call(method, params, Some(Duration::from_secs(10)), None)
        .await
        .unwrap_or_else(|e| panic!("RPC `{method}` failed: {e}"));
    serde_json::from_value(raw)
        .unwrap_or_else(|e| panic!("decode `{method}` response failed: {e}"))
}

#[test]
fn views_plugin_toml_matches_builder_doors_and_gemini_safe_schemas() {
    let plugin_methods = views_plugin_methods();
    for spec in &plugin_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, false, false, false, &plugin_methods)
        .unwrap();

    let builder = plugin_builder();
    let builder_methods = builder.method_specs().unwrap();
    assert_eq!(
        method_specs_by_name(builder_methods),
        method_specs_by_name(plugin_methods.clone())
    );

    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        VIEWS_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse plugins/views/plugin.toml");

    assert_eq!(spec.name, PLUGIN_NAME);
    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(spec.handshake, Some(true));
    assert_eq!(spec.groups.len(), 2);
    assert!(spec
        .groups
        .iter()
        .any(|g| g.name == GROUP_VIEWS && g.scope.as_deref() == Some("agent")));
    assert!(spec
        .groups
        .iter()
        .any(|g| g.name == GROUP_VIEWS_LIFECYCLE && g.scope.as_deref() == Some("store")));
    assert!(spec.consumes.is_empty(), "zero store.commit.before consumes");
    assert!(spec.callbacks.is_empty(), "zero store.commit.before callbacks");
    assert!(VIEWS_CONSUMED_EVENTS.is_empty());
    assert!(!VIEWS_PLUGIN_TOML.contains("store.commit.before"));
    assert!(VIEWS_PLUGIN_TOML.contains("distribution = \"external-only\""));
    assert!(VIEWS_PLUGIN_TOML.contains("\"x-section\" = \"plugins.views\""));

    let manifest_tools: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
    let builder_decls = builder.tool_decls();
    let builder_tools: Vec<String> = builder_decls.iter().map(|t| t.name.clone()).collect();
    assert_eq!(manifest_tools, builder_tools);
    assert_eq!(manifest_tools.len(), 32);

    for (mt, bt) in spec.tools.iter().zip(builder_decls.iter()) {
        assert!(mt.door.is_some(), "missing explicit door for {}", mt.name);
        assert_eq!(mt.door, bt.door, "door mismatch for {}", mt.name);
        let expected_door = match mt.name.as_str() {
            TOOL_VIEW_CLASS_LIST
            | TOOL_VIEW_CLASS_GET
            | TOOL_VIEW_CLASS_DELETE_PLAN
            | TOOL_VIEW_INSTANCE_LIST
            | TOOL_VIEW_RECORD_LIST
            | TOOL_VIEW_ANNOTATION_LIST
            | TOOL_VIEW_SAVED_FILTER_LIST
            | TOOL_VIEW_ROLLUP_LIST
            | TOOL_VIEW_TRIGGER_LIST => DoorClass::Read.as_str(),
            TOOL_VIEW_CLASS_DELETE | TOOL_VIEW_CLASS_APPROVE_STAGED => DoorClass::OneWay.as_str(),
            _ => DoorClass::TwoWay.as_str(),
        };
        assert_eq!(
            mt.door.as_deref(),
            Some(expected_door),
            "unexpected door for {}",
            mt.name
        );
        assert_eq!(
            sorted_object_keys(&mt.parameters, "/properties"),
            sorted_object_keys(&bt.parameters, "/properties"),
            "properties mismatch for {}",
            mt.name
        );
        assert_eq!(
            sorted_string_array(&mt.parameters, "/required"),
            sorted_string_array(&bt.parameters, "/required"),
            "required mismatch for {}",
            mt.name
        );
        let props = sorted_object_keys(&mt.parameters, "/properties");
        assert!(
            !props.iter().any(|k| k == "workspace_id" || k == "workspace_scope"),
            "legacy workspace param leaked in {}: {props:?}",
            mt.name
        );
        if matches!(
            mt.name.as_str(),
            TOOL_VIEW_INSTANCE_LIST | TOOL_VIEW_INSTANCE_CREATE | TOOL_VIEW_INSTANCE_MOVE
        ) {
            assert!(
                props.iter().any(|k| k == "workbench_id"),
                "missing workbench_id in {}: {props:?}",
                mt.name
            );
        }
        if matches!(
            mt.name.as_str(),
            TOOL_VIEW_INSTANCE_CREATE | TOOL_VIEW_INSTANCE_MOVE
        ) {
            assert!(
                props.iter().any(|k| k == "workbench_scope"),
                "missing workbench_scope in {}: {props:?}",
                mt.name
            );
        }
        assert_gemini_clean_schema(&mt.parameters, &format!("manifest:{}", mt.name));
        assert_gemini_clean_schema(&bt.parameters, &format!("builder:{}", bt.name));
    }

    let specs = method_specs_by_name(plugin_methods);
    for method in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        METHOD_VIEWS_CLASS_LIST,
        METHOD_VIEWS_CLASS_GET,
        METHOD_VIEWS_CLASS_SAVE,
        METHOD_VIEWS_CLASS_FORK,
        METHOD_VIEWS_CLASS_REVERT,
        METHOD_VIEWS_CLASS_DELETE_PLAN,
        METHOD_VIEWS_CLASS_DELETE,
        METHOD_VIEWS_CLASS_RESTORE,
        METHOD_VIEWS_INSTANCE_LIST,
        METHOD_VIEWS_INSTANCE_CREATE,
        METHOD_VIEWS_INSTANCE_UPDATE,
        METHOD_VIEWS_INSTANCE_MOVE,
        METHOD_VIEWS_INSTANCE_DELETE,
        METHOD_VIEWS_RECORD_LIST,
        METHOD_VIEWS_RECORD_SAVE,
        METHOD_VIEWS_RECORD_DELETE,
        METHOD_VIEWS_RECOVER,
        METHOD_VIEWS_VALIDATE,
    ] {
        assert!(specs.contains_key(method), "missing RPC method `{method}`");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inproc_and_oop_stdio_views_rpc_lifecycle_and_clean_group_disablement() {
    let tmp = TempDir::new().unwrap();
    let sock_path = tmp.path().join("store.sock");
    let ui_dir = tmp.path().join("ui");

    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
        mutable_tag_prefixes: vec!["view:".into(), "view_data_orphaned:".into()],
        ..Default::default()
    });
    let hooks =
        StoreHooks::with_default_policy("store-test", Arc::clone(&backend), pw).expect("hooks");
    hooks
        .register_schema_provider(&ViewsSchemaProvider)
        .expect("register ViewsSchemaProvider");
    for kind in ["task", "workbench"] {
        hooks
            .register_node_schema(NodeSchema::new(NodeKind::new(kind).unwrap()))
            .unwrap();
    }
    hooks.set_require_non_empty_edge_kinds(true).unwrap();
    hooks.set_enforce_registered_schemas(true).unwrap();
    let opener = Arc::new(SharedMemoryOpener {
        backend,
        hooks: Arc::clone(&hooks),
    });

    let sock_srv = sock_path.clone();
    let store_task = tokio::spawn(async move {
        let _ = run_unix_store_server("store-test", Some("0.1.0"), opener, &sock_srv).await;
    });
    for _ in 0..100 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sock_path.exists(), "store unix socket did not come up");

    // 1. In-process `run_plugin_io_with_env` round-trip.
    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (p_r, p_w) = tokio::io::split(plugin_io);
    let (h_r, h_w) = tokio::io::split(host_io);
    let env = BTreeMap::from([
        (
            STORE_SOCKET_ENV.to_string(),
            sock_path.to_string_lossy().into_owned(),
        ),
        ("IMP_STORE_TARGET".into(), "memory".into()),
        ("IMP_PRINCIPAL".into(), "human:owner".into()),
    ]);
    let inproc_task = tokio::spawn(async move { run_plugin_io_with_env(p_r, p_w, &env).await });
    let peer = RpcPeer::spawn(BufReader::new(h_r), h_w, RpcRegistry::new());

    let hello: HelloReply = call_typed(
        &peer,
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "test",
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": HostContext {
                principal: Some("human:owner".into()),
                store_target: Some("memory".into()),
                ..Default::default()
            }
        }),
    )
    .await;
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.tools.len(), 32);
    for decl in &hello.tools {
        assert_gemini_clean_schema(&decl.parameters, &format!("hello:{}", decl.name));
    }

    let listed_tools: Value = call_typed(&peer, METHOD_TOOLS_LIST, json!({})).await;
    assert_gemini_clean_schema(&listed_tools, "tools_list");

    let report: ViewValidationReport = call_typed(
        &peer,
        METHOD_VIEWS_VALIDATE,
        json!({ "payload": sample_rpc_spec() }),
    )
    .await;
    assert!(report.ok, "{report:?}");

    let saved: ViewClassSaveResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({
            "slug": "rpc_pulse",
            "title": "RPC Pulse",
            "spec": sample_rpc_spec(),
            "data_ownership": {
                "shared_reads": [{ "kind": "nodes", "tags": ["task"] }]
            }
        }),
    )
    .await;
    assert_eq!(saved.record.class.id, "vc_rpc_pulse");
    assert!(ui_dir.join("widgets/rpc_pulse.view.json").is_file());

    let legacy_err = peer
        .call(
            METHOD_VIEWS_INSTANCE_CREATE,
            json!({
                "class_id": "vc_rpc_pulse",
                "workspace_id": "wb-rpc",
                "surface": "split"
            }),
            Some(Duration::from_secs(10)),
            None,
        )
        .await;
    assert!(legacy_err.is_err(), "legacy workspace_id RPC param must be rejected");

    let inst: ViewInstanceRecord = call_typed(
        &peer,
        METHOD_VIEWS_INSTANCE_CREATE,
        json!({
            "class_id": "vc_rpc_pulse",
            "workbench_id": "wb-rpc",
            "workbench_scope": "shared",
            "surface": "split",
            "split_ratio": 0.5
        }),
    )
    .await;
    assert_eq!(inst.instance.lifecycle, ViewInstanceLifecycle::Active);
    assert_eq!(inst.instance.placement.workbench_id, "wb-rpc");
    assert_eq!(inst.instance.placement.workbench_scope, Some(WorkbenchScope::Shared));

    let tool_res: ToolCallResult = call_typed(
        &peer,
        METHOD_TOOLS_CALL,
        json!({
            "name": TOOL_VIEW_CLASS_DELETE_PLAN,
            "args": {
                "class_id": "vc_rpc_pulse",
                "instance_policy": "detach_snapshot",
                "data_policy": "trash_then_purge"
            }
        }),
    )
    .await;
    let plan: ClassDeletionPlan =
        serde_json::from_str(tool_res.text.as_deref().expect("tool text")).unwrap();
    assert_eq!(plan.live_instances.len(), 1);

    let del: ViewClassDeleteResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_DELETE,
        json!({
            "class_id": "vc_rpc_pulse",
            "plan_hash": plan.plan_hash,
            "instance_policy": "detach_snapshot",
            "data_policy": "trash_then_purge"
        }),
    )
    .await;
    assert_eq!(del.lifecycle, ViewClassLifecycle::Trashed);
    assert_eq!(del.detached_instance_ids, vec![inst.instance.id]);
    assert!(!ui_dir.join("widgets/rpc_pulse.view.json").exists());

    let restored: ViewClassRestoreResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_RESTORE,
        json!({ "class_id": "vc_rpc_pulse" }),
    )
    .await;
    assert_eq!(restored.record.class.lifecycle, ViewClassLifecycle::Active);
    assert!(ui_dir.join("widgets/rpc_pulse.view.json").is_file());

    // Hot config reload disabling `views` & `views_lifecycle` groups clears exported tools cleanly.
    let disabled_groups = BTreeMap::from([
        (
            GROUP_VIEWS.to_string(),
            GroupConfigEntry {
                enabled: false,
                config: json!({}),
            },
        ),
        (
            GROUP_VIEWS_LIFECYCLE.to_string(),
            GroupConfigEntry {
                enabled: false,
                config: json!({}),
            },
        ),
    ]);
    let reloaded: ConfigReloadResult = call_typed(
        &peer,
        METHOD_CONFIG_RELOAD,
        json!({ "config": {}, "group_configs": disabled_groups }),
    )
    .await;
    assert!(reloaded.ok);
    assert!(reloaded.active_groups.is_empty());
    assert!(reloaded.tools.is_empty());

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    drop(peer);
    inproc_task.await.unwrap().unwrap();

    // 2. Live OOP stdio `impromptu-views` binary sees persisted Store class cleanly.
    let bin = find_views_bin().expect("locate impromptu-views binary");
    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &sock_path)
        .env("IMP_STORE_TARGET", "memory")
        .env("IMP_PRINCIPAL", "human:owner")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-views");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let oop_peer = RpcPeer::spawn(BufReader::new(stdout), stdin, RpcRegistry::new());
    let oop_hello: HelloReply = call_typed(
        &oop_peer,
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": { "principal": "human:owner", "store_target": "memory" }
        }),
    )
    .await;
    assert_eq!(oop_hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(oop_hello.tools.len(), 32);

    let listed_user: ViewClassListResp =
        call_typed(&oop_peer, METHOD_VIEWS_CLASS_LIST, json!({ "origin": "user" })).await;
    assert_eq!(listed_user.classes.len(), 1);
    assert_eq!(listed_user.classes[0].class.slug, "rpc_pulse");
    let listed_all: ViewClassListResp =
        call_typed(&oop_peer, METHOD_VIEWS_CLASS_LIST, json!({})).await;
    assert!(listed_all.classes.iter().any(|r| r.class.id == "vc_rpc_pulse"));
    assert!(listed_all.classes.iter().all(|r| {
        r.class.id == "vc_rpc_pulse"
            || (r.class.origin.is_compiled_builtin()
                && !matches!(
                    r.class.id.as_str(),
                    "views.catalog" | "views.host" | "views.dashboard" | "views.page"
                ))
    }));

    oop_peer
        .notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .unwrap();
    oop_peer.close();
    drop(oop_peer);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());

    store_task.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn inproc_views_rpc_does_not_block_current_thread_runtime() {
    let tmp = TempDir::new().unwrap();
    let sock_path = tmp.path().join("store.sock");
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
        mutable_tag_prefixes: vec!["view:".into(), "view_data_orphaned:".into()],
        ..Default::default()
    });
    let hooks =
        StoreHooks::with_default_policy("store-ct", Arc::clone(&backend), pw).expect("hooks");
    hooks
        .register_schema_provider(&ViewsSchemaProvider)
        .expect("register ViewsSchemaProvider");
    let opener = Arc::new(SharedMemoryOpener { backend, hooks });

    let sock_srv = sock_path.clone();
    let store_task = tokio::spawn(async move {
        let _ = run_unix_store_server("store-ct", Some("0.1.0"), opener, &sock_srv).await;
    });
    for _ in 0..100 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sock_path.exists(), "store unix socket did not come up");

    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (p_r, p_w) = tokio::io::split(plugin_io);
    let (h_r, h_w) = tokio::io::split(host_io);
    let env = BTreeMap::from([
        (STORE_SOCKET_ENV.to_string(), sock_path.to_string_lossy().into_owned()),
        ("IMP_STORE_TARGET".into(), "memory".into()),
        ("IMP_PRINCIPAL".into(), "human:owner".into()),
    ]);
    let inproc_task = tokio::spawn(async move { run_plugin_io_with_env(p_r, p_w, &env).await });
    let peer = RpcPeer::spawn(BufReader::new(h_r), h_w, RpcRegistry::new());

    let hello: HelloReply = call_typed(
        &peer,
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "ct",
            "config": {},
            "group_configs": {},
            "host": { "principal": "human:owner", "store_target": "memory" }
        }),
    )
    .await;
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));

    // If views/* or tools/call blocked the Tokio worker thread on synchronous Store RPC I/O,
    // driving the in-process Store server on the same current_thread runtime would deadlock.
    let (classes, instances): (ViewClassListResp, ViewInstanceListResp) = tokio::join!(
        call_typed(&peer, METHOD_VIEWS_CLASS_LIST, json!({ "include_trashed": true })),
        call_typed(&peer, METHOD_VIEWS_INSTANCE_LIST, json!({})),
    );
    assert!(classes.classes.iter().all(|r| {
        r.class.origin.is_compiled_builtin()
            && !matches!(
                r.class.id.as_str(),
                "views.catalog" | "views.host" | "views.dashboard" | "views.page"
            )
    }));
    assert!(instances.instances.iter().all(|r| {
        r.owner.starts_with("plugin:") && r.instance.surface == ViewSurface::Page
    }));
    let page_class_count = classes.classes.iter().filter(|r| r.class.page.is_some()).count();
    assert_eq!(page_class_count, instances.instances.len());

    let tool_res: ToolCallResult = call_typed(
        &peer,
        METHOD_TOOLS_CALL,
        json!({
            "name": TOOL_VIEW_CLASS_LIST,
            "args": { "origin": "user" },
            "turn": 0,
            "trusted": { "caller": "human:alice", "principal": "human:alice" }
        }),
    )
    .await;
    let parsed: ViewClassListResp =
        serde_json::from_str(tool_res.text.as_deref().expect("tool text")).expect("tool json");
    assert!(parsed.classes.is_empty());

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    drop(peer);
    inproc_task.await.unwrap().unwrap();
    store_task.abort();
}
