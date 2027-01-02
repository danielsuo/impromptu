//! Manifest-vs-`PluginBuilder` parity, Gemini/OpenAPI schema cleanliness (zero `"const"` or
//! `"oneOf"` across all exported `view_*` tool parameter schemas), clean group disablement,
//! in-process `run_plugin_io_with_env`, and live OOP stdio `impromptu-views` JSON-RPC v1 tests.

use impromptu_core::plugin::{
    build_core_host_registry, parse_plugin_manifest_str, validate_core_hello_methods,
    validate_emit_msg, validate_hello_surface_methods, ActiveStateSlot, Capability,
    ConfigReloadResult, EmitMsg, GroupConfigEntry, HelloReply, HostContext, LayoutDescriptor,
    PluginPolicyConfig, PluginStoreBridge, TableDecl, ToolCallResult, WidgetDescriptor,
    METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
use impromptu_core::state::{
    parse_and_validate_bridge_request, BridgeStoreRequest, CommitOp, NodeKind, NodeSchema,
    StoreBackend, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_READ,
    BRIDGE_METHOD_STORE_TRY_READ_TABLE, BRIDGE_STORE_METHODS, PERMISSION_DENIED_PREFIX,
};
use impromptu_core::tool::DoorClass;
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_store::{
    exec_store_bridge_rpc, run_unix_store_server, CoreSchemaProvider, MemoryBackend, OpenedStore,
    ProtectedWrites, ProtectedWritesRules, Store, StoreHooks, StoreOpenParams, StoreServerOpener,
    STORE_SOCKET_ENV,
};
use impromptu_views::*;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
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

#[derive(Default)]
struct BridgeCounts {
    reads: AtomicUsize,
    try_read_tables: AtomicUsize,
    commits: AtomicUsize,
}

impl BridgeCounts {
    fn snapshot(&self) -> (usize, usize, usize) {
        (
            self.reads.load(Ordering::SeqCst),
            self.try_read_tables.load(Ordering::SeqCst),
            self.commits.load(Ordering::SeqCst),
        )
    }
}

struct CountingStoreBridge {
    store: Store,
    counts: Arc<BridgeCounts>,
}

impl PluginStoreBridge for CountingStoreBridge {
    fn ensure_tables(&self, _plugin: &str, _tables: &[TableDecl]) -> Result<(), String> {
        Ok(())
    }

    fn call_rpc(&self, plugin: &str, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            BRIDGE_METHOD_STORE_READ => {
                self.counts.reads.fetch_add(1, Ordering::SeqCst);
            }
            BRIDGE_METHOD_STORE_TRY_READ_TABLE => {
                self.counts.try_read_tables.fetch_add(1, Ordering::SeqCst);
            }
            BRIDGE_METHOD_STORE_COMMIT => {
                self.counts.commits.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        exec_store_bridge_rpc(&self.store, plugin, None, method, params)
    }

    fn publish_descriptors(
        &self,
        _plugin: &str,
        _widgets: &[WidgetDescriptor],
        _layouts: &[LayoutDescriptor],
    ) -> Result<(), String> {
        Ok(())
    }
}

fn views_bridge_registry(
    store: Store,
    counts: Arc<BridgeCounts>,
    allow_override: Option<Vec<String>>,
) -> RpcRegistry {
    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        VIEWS_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: allow_override.is_none(),
            read_tables: allow_override
                .as_ref()
                .map(|_| vec!["plugins".into(), "store_members".into()]),
            allow: allow_override,
            ..Default::default()
        }),
    )
    .expect("parse views manifest for bridge");
    let bridge: Arc<dyn PluginStoreBridge> = Arc::new(CountingStoreBridge { store, counts });
    let mut reg = build_core_host_registry(
        &spec,
        Some(Arc::clone(&bridge)),
        ActiveStateSlot::default(),
        None,
    )
    .expect("build core host registry");
    for method in BRIDGE_STORE_METHODS {
        let spec_c = spec.clone();
        let bridge_c = Arc::clone(&bridge);
        reg.register_rpc(method, move |params: Value| {
            let (spec_c, bridge_c) = (spec_c.clone(), Arc::clone(&bridge_c));
            async move {
                let allows_tables = spec_c.allowed.allows(Capability::Tables);
                let allows_graph_read =
                    method == BRIDGE_METHOD_STORE_READ && spec_c.allowed.allows(Capability::GraphRead);
                let allows_graph_write = method == BRIDGE_METHOD_STORE_COMMIT
                    && spec_c.allowed.allows(Capability::GraphWrite);
                if !allows_tables && !allows_graph_read && !allows_graph_write {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("plugin '{}': capability 'tables' denied", spec_c.name),
                    ));
                }
                let parsed = parse_and_validate_bridge_request(
                    &spec_c.name,
                    method,
                    params.clone(),
                    |table, write, file| {
                        if !allows_tables {
                            return Err(format!("plugin '{}': capability 'tables' denied", spec_c.name));
                        }
                        if write || file.is_some() || !spec_c.read_tables.iter().any(|t| t == table) {
                            return Err(format!(
                                "plugin '{}': table '{table}' access denied (write={write})",
                                spec_c.name
                            ));
                        }
                        Ok(())
                    },
                )?;
                if let BridgeStoreRequest::Commit(ref c) = parsed {
                    for op in &c.ops {
                        if let CommitOp::EmitEvent { kind, .. } = op {
                            validate_emit_msg(
                                &spec_c.allowed,
                                &spec_c.emit_allow,
                                EmitMsg {
                                    kind: kind.clone(),
                                    payload: Value::Null,
                                    parts: Vec::new(),
                                    priority: 0,
                                    targets: Vec::new(),
                                },
                            )
                            .map_err(|e| {
                                RpcError::new(
                                    RpcErrorCode::Forbidden,
                                    format!("plugin '{}': {e}", spec_c.name),
                                )
                            })?;
                        }
                    }
                }
                let pname = spec_c.name;
                tokio::task::spawn_blocking(move || bridge_c.call_rpc(&pname, method, params))
                    .await
                    .map_err(|e| {
                        RpcError::new(RpcErrorCode::InternalError, format!("bridge join: {e}"))
                    })?
            }
        })
        .expect("register bridge method");
    }
    reg
}

#[cfg(unix)]
fn find_views_host_bin() -> PathBuf {
    let name = "views_host_bin";
    let abs = |p: PathBuf| {
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir().unwrap().join(p)
        }
    };
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(6) {
            for cand in [dir.join(name), dir.join("examples").join(name)] {
                if cand.is_file() {
                    return abs(cand);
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
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some(name) {
                        return abs(p);
                    }
                }
            }
        }
    }
    panic!("could not locate {name} binary");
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
    validate_core_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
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
    .expect("parse packages/views/plugin.toml");

    assert_eq!(spec.name, PLUGIN_NAME);
    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(spec.handshake, Some(true));
    for cap in [
        Capability::Tools,
        Capability::EventsEmit,
        Capability::Tables,
        Capability::GraphRead,
        Capability::GraphWrite,
    ] {
        assert!(spec.allowed.allows(cap), "missing capability {cap:?}");
    }
    assert_eq!(spec.read_tables, vec!["plugins", "store_members"]);
    assert!(spec.write_tables.is_empty());
    assert!(spec.tables.is_empty());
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
        .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
        .expect("register ViewsSchemaProvider");
    for kind in ["task", "workbench"] {
        hooks
            .register_node_schema(NodeSchema::new(NodeKind::new(kind).unwrap()))
            .unwrap();
    }
    hooks.set_require_non_empty_edge_kinds(true).unwrap();
    hooks.set_enforce_registered_schemas(true).unwrap();
    let bridge_store =
        Store::from_backend_unhooked(Arc::clone(&backend)).with_hooks(Arc::clone(&hooks));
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
    let inproc_task = tokio::spawn(async move {
        run_plugin_io_with_env_and_host(p_r, p_w, &env, Arc::new(DefaultPluginStoreHost)).await
    });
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

    // 2. Live OOP stdio `impromptu-views` binary round-trips over the A2 reverse-RPC Store bridge
    //    (zero `IMP_STORE_SOCKET`, zero Store I/O in `plugin/hello`, commits as
    //    `agent:plugin.views`).
    let bin = find_views_bin().expect("locate impromptu-views binary");
    let mut child = Command::new(&bin)
        .env_remove(STORE_SOCKET_ENV)
        .env_remove("IMP_CONFIG_PATH")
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
    let bridge_counts = Arc::new(BridgeCounts::default());
    let oop_peer = RpcPeer::spawn(
        BufReader::new(stdout),
        stdin,
        views_bridge_registry(bridge_store.clone(), Arc::clone(&bridge_counts), None),
    );
    let oop_hello: HelloReply = call_typed(
        &oop_peer,
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "events.emit", "tables", "graph.read", "graph.write"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": { "principal": "human:owner", "store_target": "memory" }
        }),
    )
    .await;
    assert_eq!(oop_hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(oop_hello.tools.len(), 32);
    assert_eq!(bridge_counts.snapshot(), (0, 0, 0), "plugin/hello must do zero Store I/O");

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

    let oop_saved: ViewClassSaveResp = call_typed(
        &oop_peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "slug": "oop_bridge", "title": "OOP Bridge", "spec": sample_rpc_spec() }),
    )
    .await;
    assert_eq!(oop_saved.record.owner, "agent:plugin.views");
    assert!(oop_saved.record.class.disk_mirror_path.is_some());
    assert!(bridge_counts.snapshot().0 > 0 && bridge_counts.snapshot().2 > 0);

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
        .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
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
    let inproc_task = tokio::spawn(async move {
        run_plugin_io_with_env_and_host(p_r, p_w, &env, Arc::new(DefaultPluginStoreHost)).await
    });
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

#[cfg(unix)]
mod turn_store_test_support {
    use super::*;
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::rpc_server::STORE_AUTH_SCOPE_ENV;
    use impromptu_store::{run_io_store_server_with_env, STORE_ADMIN_TOKEN_ENV};
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    pub type SeenTokens = Arc<Mutex<Vec<Option<String>>>>;
    pub type SeenReadOnly = Arc<Mutex<Vec<bool>>>;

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

    pub fn make_views_opener(name: &str) -> (Arc<dyn StoreBackend>, Arc<dyn StoreServerOpener>) {
        let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            mutable_tag_prefixes: vec!["view:".into(), "view_data_orphaned:".into()],
            ..Default::default()
        });
        let hooks = StoreHooks::with_default_policy(name, Arc::clone(&backend), pw).unwrap();
        hooks
            .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
            .unwrap();
        for kind in ["task", "workbench"] {
            hooks
                .register_node_schema(NodeSchema::new(NodeKind::new(kind).unwrap()))
                .unwrap();
        }
        hooks.set_require_non_empty_edge_kinds(true).unwrap();
        hooks.set_enforce_registered_schemas(true).unwrap();
        let op: Arc<dyn StoreServerOpener> = Arc::new(SharedMemoryOpener {
            backend: Arc::clone(&backend),
            hooks,
        });
        (backend, op)
    }

    pub fn spawn_armed(
        sock: &std::path::Path,
        secret: [u8; 32],
        anchor: &str,
        opener: Arc<dyn StoreServerOpener>,
        reject_ro: bool,
    ) -> (SeenTokens, SeenReadOnly, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::UnixListener::bind(sock).expect("bind unix store");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        let seen_ro = Arc::new(Mutex::new(Vec::new()));
        let opener: Arc<dyn StoreServerOpener> = Arc::new(RecordingOpener {
            inner: opener,
            seen_ro: Arc::clone(&seen_ro),
            reject_ro,
        });
        let hex_secret: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let env = BTreeMap::from([
            (STORE_ADMIN_TOKEN_ENV.to_string(), hex_secret),
            ("IMP_STORE_TARGET".to_string(), anchor.to_string()),
            ("IMP_STORE_PATH".to_string(), String::new()),
            ("IMP_CONFIG_PATH".to_string(), String::new()),
            ("IMP_STORE_PLUGIN_ROOTS".to_string(), String::new()),
            (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
        ]);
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

    pub async fn call_env(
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
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn views_turn_store_scope_contract_matrix_and_token_isolation() {
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::{
        mint_store_auth_token, Store, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
        STORE_SOCKET_BACKEND_ENV,
    };
    use turn_store_test_support::{call_env, make_views_opener, spawn_armed};

    let bin = crate::find_views_host_bin();
    let tmp = TempDir::new().unwrap();
    let ui_dir = tmp.path().join("ui");
    let p_sock = tmp.path().join("p.sock");
    let t_sock = tmp.path().join("t.sock");
    let p_sec = [0x11u8; 32];
    let t_sec = [0x22u8; 32];
    let p_tok = mint_store_auth_token(&p_sec, None, "agent:alice-personal").unwrap();
    let t_tok = mint_store_auth_token(&t_sec, None, "agent:alice--lead").unwrap();
    let (p_be, p_op) = make_views_opener("personal");
    let (t_be, t_op) = make_views_opener("team-a");
    let p_store = Store::from_backend_unhooked(Arc::clone(&p_be));
    let t_store = Store::from_backend_unhooked(Arc::clone(&t_be));
    let t_uid = t_store.sync_meta().unwrap().store_uid;
    let (_p_seen, _p_ro, p_srv) = spawn_armed(&p_sock, p_sec, "memory", p_op, false);
    let (t_seen, t_ro, t_srv) = spawn_armed(&t_sock, t_sec, "memory", t_op, false);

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
        .expect("spawn impromptu-views");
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
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": HostContext {
                principal: Some("agent:alice-personal".into()),
                store_target: Some("memory".into()),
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

    // 1. Shared team-a wake: store: None routes to team-a as agent:alice--lead; args unmodified
    //    and personal ui_dir mirror stays untouched.
    let save_args = json!({
        "slug": "team_board",
        "title": "Team Board",
        "spec": sample_rpc_spec(),
    });
    let saved = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &save_args,
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a view_class_save with store: None");
    assert!(save_args.get("store").is_none());
    let cid = saved["record"]["class"]["id"].as_str().unwrap().to_string();
    assert_eq!(cid, "vc_team_board");
    assert_eq!(p_store.head_seq().unwrap(), 0, "personal must stay untouched");
    assert!(!ui_dir.join("widgets/team_board.view.json").exists());
    assert_eq!(t_store.node_get(&cid).unwrap().unwrap().owner, "agent:alice--lead");

    // 2. Explicit store: Some("team-a") succeeds.
    call_env(
        &peer,
        TOOL_VIEW_CLASS_GET,
        &json!({ "class_id": cid, "store": "team-a" }),
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a explicit get");

    // 3. Shared team-a wake: store: Some("personal") read & write both fail closed.
    for (tool, args) in [
        (TOOL_VIEW_CLASS_LIST, json!({ "store": "personal" })),
        (TOOL_VIEW_CLASS_GET, json!({ "class_id": cid, "store": "personal" })),
        (
            TOOL_VIEW_CLASS_SAVE,
            json!({ "slug": "leak", "title": "Leak", "spec": sample_rpc_spec(), "store": "personal" }),
        ),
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

    // 4. Raw path/URI overrides rejected with URI password redacted.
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
            BTreeMap::from([
                ("caller".to_string(), json!("agent:evil")),
                ("principal".to_string(), json!("agent:evil")),
            ]),
        ] {
            let err = call_env(&peer, TOOL_VIEW_CLASS_LIST, &json!({ "store": bad }), trusted)
                .await
                .expect_err("raw path/URI store must fail closed");
            assert!(err.contains("permission denied"), "{bad}: {err}");
            assert!(!err.contains("secret"), "{bad}: leaked password in {err}");
        }
    }

    // 5. mode = "ro" on team-a: all 9 read tools pass, all 23 write tools fail closed.
    let team_seq_before = t_store.head_seq().unwrap();
    t_ro.lock().unwrap().clear();
    let ro_trusted = make_trusted(team_scope.clone(), stores_map("ro", Some(&t_tok), true));
    for (tool, args) in [
        (TOOL_VIEW_CLASS_LIST, json!({ "origin": "user" })),
        (TOOL_VIEW_CLASS_GET, json!({ "class_id": cid })),
        (TOOL_VIEW_CLASS_DELETE_PLAN, json!({ "class_id": cid })),
        (TOOL_VIEW_INSTANCE_LIST, json!({})),
        (TOOL_VIEW_RECORD_LIST, json!({ "class_id": cid })),
        (TOOL_VIEW_ANNOTATION_LIST, json!({ "class_id": cid })),
        (TOOL_VIEW_SAVED_FILTER_LIST, json!({ "class_id": cid })),
        (TOOL_VIEW_ROLLUP_LIST, json!({ "class_id": cid })),
        (TOOL_VIEW_TRIGGER_LIST, json!({ "class_id": cid })),
    ] {
        call_env(&peer, tool, &args, ro_trusted.clone())
            .await
            .unwrap_or_else(|e| panic!("ro read {tool} failed: {e}"));
    }
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory ro reads pool with read_only");
    for (tool, args) in [
        (
            TOOL_VIEW_CLASS_SAVE,
            json!({ "slug": "nope", "title": "Nope", "spec": sample_rpc_spec() }),
        ),
        (TOOL_VIEW_CLASS_FORK, json!({ "source_class_id": cid, "new_slug": "forked" })),
        (TOOL_VIEW_CLASS_REVERT, json!({ "class_id": cid })),
        (TOOL_VIEW_CLASS_DELETE, json!({ "class_id": cid, "plan_hash": "h" })),
        (TOOL_VIEW_CLASS_RESTORE, json!({ "class_id": cid })),
        (
            TOOL_VIEW_CLASS_APPROVE_STAGED,
            json!({ "class_id": cid, "staged_version": 2 }),
        ),
        (TOOL_VIEW_INSTANCE_CREATE, json!({ "class_id": cid, "workbench_id": "wb-1" })),
        (TOOL_VIEW_INSTANCE_UPDATE, json!({ "instance_id": "vi-1" })),
        (TOOL_VIEW_INSTANCE_MOVE, json!({ "instance_id": "vi-1", "workbench_id": "wb-1" })),
        (TOOL_VIEW_INSTANCE_DELETE, json!({ "instance_id": "vi-1" })),
        (TOOL_VIEW_INSTANCE_SELECT, json!({ "instance_id": "vi-1" })),
        (
            TOOL_VIEW_RECORD_SAVE,
            json!({ "class_id": cid, "collection": "items", "data": {} }),
        ),
        (TOOL_VIEW_RECORD_DELETE, json!({ "class_id": cid, "record_id": "vr-1" })),
        (TOOL_VIEW_ANNOTATION_SAVE, json!({ "class_id": cid, "target_id": "t-1" })),
        (TOOL_VIEW_ANNOTATION_DELETE, json!({ "class_id": cid, "annotation_id": "va-1" })),
        (
            TOOL_VIEW_SAVED_FILTER_SAVE,
            json!({ "class_id": cid, "name": "f", "filters": {} }),
        ),
        (TOOL_VIEW_SAVED_FILTER_DELETE, json!({ "class_id": cid, "filter_id": "vf-1" })),
        (
            TOOL_VIEW_ROLLUP_SAVE,
            json!({ "class_id": cid, "name": "r", "source_query": { "tags": ["task"], "limit": 10 } }),
        ),
        (TOOL_VIEW_ROLLUP_DELETE, json!({ "class_id": cid, "rollup_id": "vru-1" })),
        (
            TOOL_VIEW_TRIGGER_SAVE,
            json!({
                "class_id": cid,
                "name": "tr",
                "budget": { "min_interval_ms": 60000, "max_runs_per_day": 10, "max_tokens_per_run": 100 }
            }),
        ),
        (
            TOOL_VIEW_TRIGGER_PRESENCE,
            json!({ "instance_id": "vi-1", "client_id": "c-1", "subscribed": true }),
        ),
        (TOOL_VIEW_TRIGGER_DELETE, json!({ "trigger_id": "vt-1" })),
        (TOOL_VIEW_RECOVER, json!({})),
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
    call_env(
        &peer,
        TOOL_VIEW_CLASS_GET,
        &json!({ "class_id": cid, "store": "team-a" }),
        p_trusted.clone(),
    )
    .await
    .expect("personal -> team-a read");
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory cross-store read sets read_only");
    let err = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "cross", "title": "Cross", "spec": sample_rpc_spec(), "store": "team-a" }),
        p_trusted.clone(),
    )
    .await
    .expect_err("personal -> team-a bare write denied");
    assert!(err.contains("allowed_write"), "{err}");
    call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "mine_board", "title": "Mine", "spec": sample_rpc_spec() }),
        p_trusted,
    )
    .await
    .expect("personal store: None save");
    assert_eq!(
        p_store.node_get("vc_mine_board").unwrap().unwrap().owner,
        "agent:alice-personal"
    );
    assert_eq!(t_store.head_seq().unwrap(), team_seq_before);

    // 7. Token isolation: prior calls sent only t_tok (never p_tok); omitted team-a auth_token
    //    sends None; omitted socket fails closed.
    {
        let mut prior = t_seen.lock().unwrap();
        assert!(!prior.is_empty(), "expected recorded team-a handshakes");
        assert!(prior.iter().all(|t| t.as_deref() == Some(t_tok.as_str())), "{prior:?}");
        assert!(!prior.iter().any(|t| t.as_deref() == Some(p_tok.as_str())));
        prior.clear();
    }
    let _ = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "unauth", "title": "Unauth", "spec": sample_rpc_spec() }),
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
            TOOL_VIEW_CLASS_LIST,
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
        json!({ "origin_alias": "team-a", "allowed_read": false }),
    ] {
        let err = call_env(
            &peer,
            TOOL_VIEW_CLASS_LIST,
            &json!({}),
            BTreeMap::from([(TRUSTED_TURN_STORE.to_string(), bad_scope.clone())]),
        )
        .await
        .expect_err("malformed turn_store must fail closed");
        assert!(err.contains("permission denied"), "{bad_scope}: {err}");
        assert!(!err.contains("secret"), "{bad_scope}: leaked password in {err}");
    }
    call_env(&peer, TOOL_VIEW_CLASS_GET, &json!({ "class_id": "vc_mine_board" }), BTreeMap::new())
        .await
        .expect("absent turn_store reads primary");

    // 9. SingleUser primary PostgreSQL (origin_remote=true, origin_profile="shared", no cfg path)
    //    and PostgreSQL team-a UDS reads (opener rejects StoreOpenParams.read_only == true).
    let pg_target = "postgres://app:<redacted>@127.0.0.1:5432/main";
    let pg_sock = tmp.path().join("pg.sock");
    let pg_sec = [0x33u8; 32];
    let pg_tok = mint_store_auth_token(&pg_sec, None, "agent:lead").unwrap();
    let (pg_be, pg_op) = make_views_opener("pg");
    let pg_store = Store::from_backend_unhooked(Arc::clone(&pg_be));
    let (_pg_seen, pg_ro, pg_srv) = spawn_armed(&pg_sock, pg_sec, pg_target, pg_op, true);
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
        .expect("spawn pg views");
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
                "config": {},
                "host": HostContext {
                    principal: Some("agent:lead".into()),
                    store_target: Some(pg_target.into()),
                    config_path: Some(pg_cfg),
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
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "pg_board", "title": "PG", "spec": sample_rpc_spec() }),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&pg_scope).unwrap(),
        )]),
    )
    .await
    .expect("pg primary write without trusted.stores");
    call_env(
        &pg_peer,
        TOOL_VIEW_CLASS_GET,
        &json!({ "class_id": "vc_pg_board" }),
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
        TOOL_VIEW_CLASS_GET,
        &json!({ "class_id": "vc_pg_board" }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect("pg team-a mode=ro read");
    let err = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "pg_nope", "title": "Nope", "spec": sample_rpc_spec() }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect_err("pg team-a mode=ro write denied");
    assert!(err.contains("mode=ro"), "{err}");
    call_env(
        &peer,
        TOOL_VIEW_CLASS_GET,
        &json!({ "class_id": "vc_pg_board", "store": "team-a" }),
        make_trusted(personal_scope.clone(), pg_team_stores("rw")),
    )
    .await
    .expect("pg personal -> team-a mode=rw read");
    let err = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "pg_cross", "title": "Cross", "spec": sample_rpc_spec(), "store": "team-a" }),
        make_trusted(personal_scope, pg_team_stores("rw")),
    )
    .await
    .expect_err("pg personal -> team-a write denied");
    assert!(err.contains("allowed_write"), "{err}");
    assert_eq!(pg_ro.lock().unwrap().as_slice(), &[false]);
    assert_eq!(pg_store.head_seq().unwrap(), pg_seq_before);

    // Host-only views/class_list resolves store: "default" to the single-store primary.
    let def_listed: ViewClassListResp = call_typed(
        &pg_peer,
        METHOD_VIEWS_CLASS_LIST,
        json!({ "store": "default", "origin": "user" }),
    )
    .await;
    assert!(def_listed.classes.iter().any(|r| r.class.id == "vc_pg_board"));

    // SQLite file-path UDS reads still send read_only = true.
    let sq_db = tmp.path().join("team.db").to_string_lossy().into_owned();
    let sq_sock = tmp.path().join("sq.sock");
    let (_sq_be, sq_op) = make_views_opener("sq");
    let (_sq_seen, sq_ro, sq_srv) = spawn_armed(&sq_sock, t_sec, &sq_db, sq_op, false);
    let mut sq_stores = stores_map("ro", Some(&t_tok), false);
    sq_stores["team-a"]["path"] = json!(sq_db);
    sq_stores["team-a"]["socket"] = json!(sq_sock.to_string_lossy());
    sq_stores["team-a"]["store_uid"] = json!("");
    call_env(
        &peer,
        TOOL_VIEW_CLASS_LIST,
        &json!({ "origin": "user" }),
        make_trusted(team_scope, sq_stores),
    )
    .await
    .expect("sqlite team-a mode=ro read");
    assert_eq!(sq_ro.lock().unwrap().as_slice(), &[true], "sqlite ro read sets read_only");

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
async fn views_non_primary_turn_suppresses_personal_ui_dir_projection() {
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::{
        mint_store_auth_token, Store, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
        STORE_SOCKET_BACKEND_ENV,
    };
    use turn_store_test_support::{call_env, make_views_opener, spawn_armed};

    let bin = crate::find_views_host_bin();
    for explicit_cfg_ui_dir in [true, false] {
        let tmp = TempDir::new().unwrap();
        let builtin_root = tmp.path().join("builtins");
        for name in ["onmod", "offmod"] {
            let d = builtin_root.join(name);
            std::fs::create_dir_all(d.join("ui/dist")).unwrap();
            std::fs::write(d.join("ui/dist/index.js"), "export {};\n").unwrap();
            std::fs::write(
                d.join("plugin.toml"),
                format!(
                    "name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
                     [capabilities]\nallow = [\"widgets\"]\n\
                     [[ui.pages]]\nid = \"{name}\"\ntitle = \"{name}\"\nicon = \"box\"\nnav = \"none\"\n\
                     mode = \"module\"\nlayout = \"pane\"\nwidget = \"{name}.main\"\n"
                ),
            )
            .unwrap();
        }
        let ui_dir = if explicit_cfg_ui_dir {
            tmp.path().join("custom_ui")
        } else {
            tmp.path().join("ui")
        };
        let cfg_path = tmp.path().join("config.toml");
        let cfg_toml = if explicit_cfg_ui_dir {
            format!(
                "[plugins.views]\nui_dir = {:?}\n[plugins.offmod]\nenabled = false\n",
                ui_dir.to_string_lossy()
            )
        } else {
            "[plugins.offmod]\nenabled = false\n".to_string()
        };
        std::fs::write(&cfg_path, cfg_toml).unwrap();
        let hello_cfg = if explicit_cfg_ui_dir {
            json!({ "ui_dir": ui_dir.to_string_lossy() })
        } else {
            json!({})
        };

        let p_sock = tmp.path().join("p.sock");
        let t_sock = tmp.path().join("t.sock");
        let p_sec = [0x51u8; 32];
        let t_sec = [0x52u8; 32];
        let p_tok = mint_store_auth_token(&p_sec, None, "agent:alice-personal").unwrap();
        let t_tok = mint_store_auth_token(&t_sec, None, "agent:alice--lead").unwrap();
        let (_p_be, p_op) = make_views_opener("personal-mirror");
        let (t_be, t_op) = make_views_opener("team-mirror");
        let t_store = Store::from_backend_unhooked(Arc::clone(&t_be));
        let (_p_seen, _p_ro, p_srv) = spawn_armed(&p_sock, p_sec, "memory", p_op, false);
        let (_t_seen, _t_ro, t_srv) = spawn_armed(&t_sock, t_sec, "memory", t_op, false);

        let mut child = Command::new(&bin)
            .env(STORE_SOCKET_ENV, &p_sock)
            .env(STORE_AUTH_TOKEN_ENV, &p_tok)
            .env("IMP_BUILTIN_PLUGIN_ROOTS", &builtin_root)
            .env_remove("IMP_PLUGIN_ROOTS")
            .env_remove(STORE_ADMIN_TOKEN_ENV)
            .env_remove(STORE_SOCKET_BACKEND_ENV)
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_CONFIG_PATH")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn impromptu-views");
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
                "config": hello_cfg,
                "group_configs": {},
                "host": HostContext {
                    principal: Some("agent:alice-personal".into()),
                    store_target: Some("memory".into()),
                    config_path: Some(cfg_path),
                    ..Default::default()
                }
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("hello");

        let stores = json!({
            "personal": {
                "path": "memory",
                "socket": p_sock.to_string_lossy(),
                "auth_token": p_tok,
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
                "mode": "rw",
                "remote": true,
            },
        });
        let p_trusted = BTreeMap::from([
            ("principal".to_string(), json!("agent:alice-personal")),
            ("stores".to_string(), stores.clone()),
            (
                TRUSTED_TURN_STORE.to_string(),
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
        let t_trusted = BTreeMap::from([
            ("principal".to_string(), json!("agent:alice-personal")),
            ("stores".to_string(), stores),
            (
                TRUSTED_TURN_STORE.to_string(),
                serde_json::to_value(TurnStoreScope {
                    origin_alias: "team-a".into(),
                    origin_profile: "shared".into(),
                    origin_remote: true,
                    allowed_read: vec!["team-a".into()],
                    allowed_write: vec!["team-a".into()],
                    ..Default::default()
                })
                .unwrap(),
            ),
        ]);

        // Save a personal user ViewClass (mirrored to <ui_dir>/widgets/) plus a disk-only widget.
        let mut private_spec = sample_rpc_spec();
        private_spec["title"] = json!("Personal Canary View");
        call_env(
            &peer,
            TOOL_VIEW_CLASS_SAVE,
            &json!({ "slug": "personal_note", "title": "Personal Note", "spec": private_spec }),
            p_trusted.clone(),
        )
        .await
        .expect("save personal mirrored view");
        let mirror_path = ui_dir.join("widgets/personal_note.view.json");
        assert!(mirror_path.is_file(), "expected mirror at {}", mirror_path.display());
        let mirror_bytes = std::fs::read(&mirror_path).unwrap();
        let mut disk_spec = sample_rpc_spec();
        disk_spec["id"] = json!("disk_only");
        disk_spec["title"] = json!("Disk Only Canary");
        std::fs::write(
            ui_dir.join("widgets/disk_only.view.json"),
            serde_json::to_vec(&disk_spec).unwrap(),
        )
        .unwrap();

        // Warm the catalog cache on personal (when explicit_cfg_ui_dir == false, both personal and
        // team-a have ctx.ui_dir == None, exercising suppress_ui_dir cache-key separation).
        let list_ids = |val: &Value| -> Vec<String> {
            val["classes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["class"]["id"].as_str().unwrap().to_string())
                .collect()
        };
        let p_list = call_env(&peer, TOOL_VIEW_CLASS_LIST, &json!({ "limit": 200 }), p_trusted.clone())
            .await
            .expect("personal list");
        let p_ids = list_ids(&p_list);
        assert!(p_ids.iter().any(|id| id == "vc_personal_note"), "{p_ids:?}");
        assert!(p_ids.iter().any(|id| id == "vc_disk_only"), "{p_ids:?}");

        // team-a must not enumerate, read, or fork personal's mirrored/disk-only views, while
        // still honoring host plugin enable/disable policy from config.toml.
        let t_list = call_env(&peer, TOOL_VIEW_CLASS_LIST, &json!({ "limit": 200 }), t_trusted.clone())
            .await
            .expect("team-a list");
        let t_ids = list_ids(&t_list);
        assert!(
            !t_ids.iter().any(|id| id == "vc_personal_note" || id == "vc_disk_only"),
            "explicit_cfg_ui_dir={explicit_cfg_ui_dir}: leaked personal views in {t_ids:?}"
        );
        assert!(t_ids.iter().any(|id| id == "onmod.onmod"), "{t_ids:?}");
        assert!(!t_ids.iter().any(|id| id == "offmod.offmod"), "{t_ids:?}");

        for target in ["vc_personal_note", "personal_note", "vc_disk_only", "disk_only"] {
            let get_err = call_env(
                &peer,
                TOOL_VIEW_CLASS_GET,
                &json!({ "class_id": target }),
                t_trusted.clone(),
            )
            .await
            .expect_err("team-a must not read personal mirrored view");
            assert!(get_err.contains("not found"), "{target}: {get_err}");
            let fork_err = call_env(
                &peer,
                TOOL_VIEW_CLASS_FORK,
                &json!({ "source_class_id": target, "new_slug": "stolen_copy" }),
                t_trusted.clone(),
            )
            .await
            .expect_err("team-a must not fork personal mirrored view");
            assert!(fork_err.contains("not found"), "{target}: {fork_err}");
        }
        assert!(t_store.node_get("vc_stolen_copy").unwrap().is_none());

        // team-a can save & fork onto the same slug without collision or overwriting personal disk.
        let saved_team = call_env(
            &peer,
            TOOL_VIEW_CLASS_SAVE,
            &json!({ "slug": "team_base", "title": "Team Base", "spec": sample_rpc_spec() }),
            t_trusted.clone(),
        )
        .await
        .expect("team-a save team_base");
        assert!(saved_team["record"]["class"]["disk_mirror_path"].is_null());
        call_env(
            &peer,
            TOOL_VIEW_CLASS_FORK,
            &json!({ "source_class_id": "vc_team_base", "new_slug": "personal_note" }),
            t_trusted,
        )
        .await
        .expect("team-a fork must not collide with personal mirrored slug");
        assert_eq!(std::fs::read(&mirror_path).unwrap(), mirror_bytes);
        assert!(!ui_dir.join("widgets/team_base.view.json").exists());

        // personal cache slot remains intact after team-a's suppressed catalog load.
        let p_after = call_env(&peer, TOOL_VIEW_CLASS_LIST, &json!({ "limit": 200 }), p_trusted)
            .await
            .expect("personal list after team-a");
        assert!(list_ids(&p_after).iter().any(|id| id == "vc_disk_only"));

        let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
        peer.close();
        let _ = child.wait().await;
        p_srv.abort();
        t_srv.abort();
    }
}

#[cfg(unix)]
mod m1_3f_test_support {
    use super::*;
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_core::state::{ColSpec, ColType, CommitOp, SqlVal, TableSpec};
    use impromptu_store::{
        STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_BACKEND_ENV,
    };
    use std::path::Path;
    use std::sync::Mutex;

    pub fn write_frame_plugin(dir: &Path, name: &str, title: &str) {
        std::fs::create_dir_all(dir.join("ui/dist")).unwrap();
        std::fs::write(dir.join("ui/dist/frame.js"), "export {};\n").unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!(
                "name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
                 [capabilities]\nallow = [\"widgets\"]\n\
                 [[ui.pages]]\nid = \"{name}\"\ntitle = \"{title}\"\nicon = \"box\"\nnav = \"none\"\n\
                 mode = \"frame\"\nlayout = \"pane\"\nframe_entry = \"ui/dist/frame.js\"\n"
            ),
        )
        .unwrap();
    }

    pub fn write_module_plugin(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir.join("ui/dist")).unwrap();
        std::fs::write(dir.join("ui/dist/index.js"), "export {};\n").unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            format!(
                "name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
                 [capabilities]\nallow = [\"widgets\"]\n\
                 [[ui.pages]]\nid = \"{name}\"\ntitle = \"{name}\"\nicon = \"box\"\nnav = \"none\"\n\
                 mode = \"module\"\nlayout = \"pane\"\nwidget = \"{name}.main\"\n"
            ),
        )
        .unwrap();
    }

    pub fn seed_plugin_rows(
        backend: &dyn StoreBackend,
        rows: &[(&str, &str, &str, bool, bool)],
    ) {
        backend
            .ensure_table_spec(&TableSpec {
                name: "plugins".into(),
                primary_key: "name".into(),
                columns: vec![
                    ColSpec::new("name", ColType::Text),
                    ColSpec::new("path", ColType::Text),
                    ColSpec::new("source", ColType::Text),
                    ColSpec::new("enabled", ColType::Bool),
                    ColSpec::new("removed", ColType::Bool),
                ],
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();
        let ops: Vec<CommitOp> = rows
            .iter()
            .map(|&(name, path, source, enabled, removed)| CommitOp::TablePut {
                table: "plugins".into(),
                pk: SqlVal::Text(name.into()),
                values: BTreeMap::from([
                    ("name".into(), SqlVal::Text(name.into())),
                    ("path".into(), SqlVal::Text(path.into())),
                    ("source".into(), SqlVal::Text(source.into())),
                    ("enabled".into(), SqlVal::Bool(enabled)),
                    ("removed".into(), SqlVal::Bool(removed)),
                ]),
                actor: "human:owner".into(),
                silent: true,
            })
            .collect();
        backend.commit(&[], &ops).unwrap();
    }

    pub fn class_titles(val: &Value) -> BTreeMap<String, String> {
        val["classes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["class"]["id"].as_str().unwrap().to_string(),
                    r["class"]["title"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    pub struct RoutingOpener {
        routes: BTreeMap<String, Arc<dyn StoreServerOpener>>,
        pub opens: Arc<Mutex<Vec<(String, bool)>>>,
        reject_ro_uri: bool,
    }

    impl RoutingOpener {
        pub fn new(
            routes: BTreeMap<String, Arc<dyn StoreServerOpener>>,
            reject_ro_uri: bool,
        ) -> Self {
            Self {
                routes,
                opens: Arc::default(),
                reject_ro_uri,
            }
        }
    }

    pub fn norm_key(raw: &str) -> String {
        if raw.contains("://") || raw == "memory" {
            return raw.to_string();
        }
        std::fs::canonicalize(raw)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| raw.to_string())
    }

    impl StoreServerOpener for RoutingOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            let key = norm_key(&params.target);
            self.opens.lock().unwrap().push((key.clone(), params.read_only));
            if self.reject_ro_uri && params.target.contains("://") && params.read_only {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "postgres store does not support read_only store/open mode",
                ));
            }
            let inner = self.routes.get(&key).ok_or_else(|| {
                RpcError::new(RpcErrorCode::NotFound, format!("unknown test target: {key}"))
            })?;
            let mut opened = inner.open(params)?;
            if key != "memory" {
                opened.path = Some(key);
            }
            Ok(opened)
        }
    }

    pub async fn start_unix_router(
        sock: &Path,
        opener: Arc<RoutingOpener>,
    ) -> tokio::task::JoinHandle<()> {
        let listener = tokio::net::UnixListener::bind(sock).expect("bind views router sock");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let sd = impromptu_core::CancellationToken::new();
                let reg = impromptu_store::build_store_registry_with_auth(
                    "views-test",
                    Some("0.1.0"),
                    Arc::clone(&opener) as Arc<dyn StoreServerOpener>,
                    impromptu_store::StoreServerAuth::unarmed(),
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

    pub struct SpawnViewsOpts<'a> {
        pub sock: &'a Path,
        pub sock_backend: Option<&'a str>,
        pub auth_token: Option<&'a str>,
        pub builtin_root: &'a Path,
        pub plugin_root: Option<&'a Path>,
        pub principal: &'a str,
        pub store_target: Option<&'a str>,
        pub config_path: Option<&'a Path>,
        pub config: Value,
    }

    pub async fn spawn_views(opts: SpawnViewsOpts<'_>) -> (tokio::process::Child, RpcPeer) {
        let bin = crate::find_views_host_bin();
        let mut cmd = Command::new(&bin);
        cmd.env(STORE_SOCKET_ENV, opts.sock)
            .env("IMP_BUILTIN_PLUGIN_ROOTS", opts.builtin_root)
            .env_remove(STORE_ADMIN_TOKEN_ENV)
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_CONFIG_PATH")
            .env_remove("IMP_POSTGRES_URL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match opts.sock_backend {
            Some(b) => cmd.env(STORE_SOCKET_BACKEND_ENV, b),
            None => cmd.env_remove(STORE_SOCKET_BACKEND_ENV),
        };
        match opts.auth_token {
            Some(t) => cmd.env(STORE_AUTH_TOKEN_ENV, t),
            None => cmd.env_remove(STORE_AUTH_TOKEN_ENV),
        };
        match opts.plugin_root {
            Some(p) => cmd.env("IMP_PLUGIN_ROOTS", p),
            None => cmd.env_remove("IMP_PLUGIN_ROOTS"),
        };
        let mut child = cmd.spawn().expect("spawn impromptu-views");
        let peer = RpcPeer::spawn(
            BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
            RpcRegistry::new(),
        );
        peer.call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": opts.principal,
                "config": opts.config,
                "group_configs": {},
                "host": HostContext {
                    principal: Some(opts.principal.into()),
                    store_target: opts.store_target.map(str::to_string),
                    config_path: opts.config_path.map(Path::to_path_buf),
                    ..Default::default()
                }
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("views hello");
        (child, peer)
    }

    pub async fn stop_views(mut child: tokio::process::Child, peer: RpcPeer) -> String {
        use tokio::io::AsyncReadExt;
        let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
        peer.close();
        let mut stderr = String::new();
        if let Some(mut err) = child.stderr.take() {
            let _ = err.read_to_string(&mut stderr).await;
        }
        let _ = child.wait().await;
        stderr
    }

    pub fn make_save_req(slug: &str, title: &str) -> ViewClassSaveReq {
        serde_json::from_value(json!({
            "slug": slug,
            "title": title,
            "spec": sample_rpc_spec(),
        }))
        .unwrap()
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn views_suppresses_untrusted_store_plugin_paths_and_isolates_catalog_cache() {
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::mint_store_auth_token;
    use impromptu_store::tools::TurnStoreScope;
    use m1_3f_test_support::{
        class_titles, seed_plugin_rows, spawn_views, stop_views, write_frame_plugin,
        write_module_plugin, SpawnViewsOpts,
    };
    use turn_store_test_support::{call_env, make_views_opener, spawn_armed};

    let tmp = TempDir::new().unwrap();
    let builtin_root = tmp.path().join("builtins");
    let plugin_root = tmp.path().join("host_plugins");
    let outside = tmp.path().join("outside");
    for name in ["onmod", "dismod", "remmod"] {
        write_module_plugin(&builtin_root.join(name), name);
    }
    write_frame_plugin(&builtin_root.join("dgframe"), "dgframe", "Builtin DG");
    write_frame_plugin(&builtin_root.join("dgskip"), "dgskip", "Builtin Skip");
    write_frame_plugin(&plugin_root.join("hostext"), "hostext", "Host Ext");
    write_frame_plugin(&outside.join("extleak"), "extleak", "Leaked Host Plugin");
    write_frame_plugin(&outside.join("dg_override"), "dgframe", "Override DG");

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.hostext]\ngrant_manifest = true\n\
         [plugins.extleak]\ngrant_manifest = true\n\
         [plugins.dgframe]\ncmd = [\"/bin/true\"]\ngrant_manifest = true\n\
         [plugins.dgskip]\ncmd = [\"/bin/true\"]\ngrant_manifest = true\n",
    )
    .unwrap();

    let extleak_mf = outside.join("extleak/plugin.toml").to_string_lossy().into_owned();
    let dg_override_dir = outside.join("dg_override").to_string_lossy().into_owned();
    let dg_missing_dir = outside.join("does_not_exist").to_string_lossy().into_owned();
    let rows = [
        ("extleak", extleak_mf.as_str(), "local", true, false),
        ("dgframe", dg_override_dir.as_str(), "local", true, false),
        ("dgskip", dg_missing_dir.as_str(), "local", true, false),
        ("dismod", "", "builtin", false, false),
        ("remmod", "", "builtin", true, true),
    ];

    let p_sock = tmp.path().join("p.sock");
    let t_sock = tmp.path().join("t.sock");
    let p_sec = [0x61u8; 32];
    let t_sec = [0x62u8; 32];
    let p_tok = mint_store_auth_token(&p_sec, None, "agent:alice-personal").unwrap();
    let t_tok = mint_store_auth_token(&t_sec, None, "agent:alice--lead").unwrap();
    let (p_be, p_op) = make_views_opener("p-rows");
    let (t_be, t_op) = make_views_opener("t-rows");
    seed_plugin_rows(p_be.as_ref(), &rows);
    seed_plugin_rows(t_be.as_ref(), &rows);
    let (_ps, _pr, p_srv) = spawn_armed(&p_sock, p_sec, "memory", p_op, false);
    let (_ts, _tr, t_srv) = spawn_armed(&t_sock, t_sec, "memory", t_op, false);

    let (child, peer) = spawn_views(SpawnViewsOpts {
        sock: &p_sock,
        sock_backend: None,
        auth_token: Some(&p_tok),
        builtin_root: &builtin_root,
        plugin_root: Some(&plugin_root),
        principal: "agent:alice-personal",
        store_target: Some("memory"),
        config_path: Some(&cfg_path),
        config: json!({}),
    })
    .await;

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
            "mode": "rw",
            "remote": true,
        },
    });
    let mk_trusted = |scope: TurnStoreScope| {
        BTreeMap::from([
            ("principal".to_string(), json!("agent:alice-personal")),
            ("stores".to_string(), stores.clone()),
            (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(scope).unwrap()),
        ])
    };
    let p_trusted = mk_trusted(TurnStoreScope {
        origin_alias: "personal".into(),
        origin_profile: "personal".into(),
        allowed_read: vec!["personal".into(), "team-a".into()],
        allowed_write: vec!["personal".into()],
        ..Default::default()
    });
    let t_trusted = mk_trusted(TurnStoreScope {
        origin_alias: "team-a".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["team-a".into()],
        allowed_write: vec!["team-a".into()],
        ..Default::default()
    });
    let p_shared_trusted = mk_trusted(TurnStoreScope {
        origin_alias: "personal".into(),
        origin_profile: "shared".into(),
        allowed_read: vec!["personal".into()],
        allowed_write: vec!["personal".into()],
        ..Default::default()
    });

    let assert_unsuppressed = |titles: &BTreeMap<String, String>, label: &str| {
        assert_eq!(titles.get("extleak.extleak").map(String::as_str), Some("Leaked Host Plugin"), "{label}: {titles:?}");
        assert_eq!(titles.get("dgframe.dgframe").map(String::as_str), Some("Override DG"), "{label}: {titles:?}");
        assert!(!titles.contains_key("dgskip.dgskip"), "{label}: {titles:?}");
        assert!(!titles.contains_key("dismod.dismod"), "{label}: {titles:?}");
        assert!(!titles.contains_key("remmod.remmod"), "{label}: {titles:?}");
        assert!(titles.contains_key("onmod.onmod"), "{label}: {titles:?}");
        assert!(titles.contains_key("hostext.hostext"), "{label}: {titles:?}");
    };
    let assert_suppressed = |titles: &BTreeMap<String, String>, label: &str| {
        assert!(!titles.contains_key("extleak.extleak"), "{label}: leaked extleak in {titles:?}");
        assert_eq!(titles.get("dgframe.dgframe").map(String::as_str), Some("Builtin DG"), "{label}: {titles:?}");
        assert_eq!(titles.get("dgskip.dgskip").map(String::as_str), Some("Builtin Skip"), "{label}: {titles:?}");
        assert!(!titles.contains_key("dismod.dismod"), "{label}: store_disabled lost in {titles:?}");
        assert!(!titles.contains_key("remmod.remmod"), "{label}: removed lost in {titles:?}");
        assert!(titles.contains_key("onmod.onmod"), "{label}: {titles:?}");
        assert!(titles.contains_key("hostext.hostext"), "{label}: {titles:?}");
    };

    // Warm CATALOG_CACHE on personal primary (identical store_rows and ctx.ui_dir == None).
    let p_first = call_env(&peer, TOOL_VIEW_CLASS_LIST, &json!({ "limit": 200 }), p_trusted.clone())
        .await
        .expect("personal list");
    assert_unsuppressed(&class_titles(&p_first), "personal-warm");

    // team-a wake, personal -> team-a read, and primary origin_profile="shared" all suppress row.path.
    let t_wake = call_env(&peer, TOOL_VIEW_CLASS_LIST, &json!({ "limit": 200 }), t_trusted)
        .await
        .expect("team-a wake list");
    assert_suppressed(&class_titles(&t_wake), "team-a-wake");

    let cross = call_env(
        &peer,
        TOOL_VIEW_CLASS_LIST,
        &json!({ "store": "team-a", "limit": 200 }),
        p_trusted.clone(),
    )
    .await
    .expect("personal -> team-a list");
    assert_suppressed(&class_titles(&cross), "personal-to-team-a");

    let p_shared = call_env(
        &peer,
        TOOL_VIEW_CLASS_LIST,
        &json!({ "limit": 200 }),
        p_shared_trusted.clone(),
    )
    .await
    .expect("primary shared list");
    assert_suppressed(&class_titles(&p_shared), "primary-shared");

    // Even with shared_execution = true (suppress_ui_dir = false, matching personal-warm),
    // suppress_store_plugin_paths stays true and must not cross-hit CATALOG_CACHE.
    let mut p_shared_exec = p_shared_trusted;
    p_shared_exec.get_mut("stores").unwrap()["personal"]["shared_execution"] = json!(true);
    let p_exec_list = call_env(&peer, TOOL_VIEW_CLASS_LIST, &json!({ "limit": 200 }), p_shared_exec)
        .await
        .expect("primary shared_execution list");
    assert_suppressed(&class_titles(&p_exec_list), "primary-shared-exec");

    // Unsuppressed personal cache slot must not be poisoned by suppressed loads.
    let p_after = call_env(&peer, TOOL_VIEW_CLASS_LIST, &json!({ "limit": 200 }), p_trusted)
        .await
        .expect("personal list after");
    assert_unsuppressed(&class_titles(&p_after), "personal-after");

    let _ = stop_views(child, peer).await;
    p_srv.abort();
    t_srv.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn views_host_rpc_enforces_ro_uid_and_suppresses_non_primary_and_shared_ui_dir() {
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::state::{Caller, NodePutReq};
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::Store;
    use m1_3f_test_support::{
        class_titles, make_save_req, norm_key, seed_plugin_rows, spawn_views, start_unix_router,
        stop_views, write_frame_plugin, RoutingOpener, SpawnViewsOpts,
    };
    use turn_store_test_support::{call_env, make_views_opener};

    let tmp = TempDir::new().unwrap();
    let builtin_root = tmp.path().join("builtins");
    std::fs::create_dir_all(&builtin_root).unwrap();
    let outside = tmp.path().join("outside");
    write_frame_plugin(&outside.join("extleak"), "extleak", "Leaked");
    let extleak_mf = outside.join("extleak/plugin.toml").to_string_lossy().into_owned();

    let p_db = tmp.path().join("primary.db");
    let p_link = tmp.path().join("primary_link.db");
    let team_db = tmp.path().join("team.db");
    let ro_db = tmp.path().join("archive.db");
    let ro_link = tmp.path().join("archive_link.db");
    let other_db = tmp.path().join("other.db");
    let shared_db = tmp.path().join("shared.db");
    let meta_db = tmp.path().join("meta.db");
    for p in [&p_db, &team_db, &ro_db, &other_db, &shared_db, &meta_db] {
        std::fs::write(p, b"").unwrap();
    }
    std::os::unix::fs::symlink(&p_db, &p_link).unwrap();
    std::os::unix::fs::symlink(&ro_db, &ro_link).unwrap();
    let pg_target = "postgres://app:<redacted>@127.0.0.1:5432/main";

    let (p_be, p_op) = make_views_opener("p");
    let (team_be, team_op) = make_views_opener("team");
    let (ro_be, ro_op) = make_views_opener("ro");
    let (_other_be, other_op) = make_views_opener("other");
    let (shared_be, shared_op) = make_views_opener("shared");
    let (meta_be, meta_op) = make_views_opener("meta");
    let (_pg_be, pg_op) = make_views_opener("pg");
    seed_plugin_rows(team_be.as_ref(), &[("extleak", &extleak_mf, "local", true, false)]);

    let owner = Caller::new("human:owner");
    let ui_dir = tmp.path().join("ui");
    std::fs::create_dir_all(ui_dir.join("widgets")).unwrap();
    let mut disk_spec = sample_rpc_spec();
    disk_spec["id"] = json!("personal_disk");
    disk_spec["title"] = json!("Personal Disk");
    std::fs::write(
        ui_dir.join("widgets/personal_disk.view.json"),
        serde_json::to_vec(&disk_spec).unwrap(),
    )
    .unwrap();
    let keep_path = ui_dir.join("widgets/personal_keep.view.json");
    let keep_bytes = b"{\"canary\":\"keep-me\"}".to_vec();
    std::fs::write(&keep_path, &keep_bytes).unwrap();

    // Seed an incomplete StoreApplied deletion journal on ro_db and shared_db.
    let seed_crash_journal = |be: &Arc<dyn StoreBackend>, slug: &str| -> std::path::PathBuf {
        let st = Arc::new(Store::from_backend_unhooked(Arc::clone(be)));
        let eng = ViewsEngine::new(st);
        let cfg = ViewsConfig::default();
        eng.class_save(&owner, &cfg, Some(&ui_dir), &make_save_req(slug, "Crash")).unwrap();
        let cid = format!("vc_{slug}");
        let plan = eng
            .class_delete_plan(
                &cfg,
                Some(&ui_dir),
                &ViewClassDeletePlanReq {
                    store: None,
                    class_id: cid.clone(),
                    instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                    data_policy: Some(DataDeletionPolicy::TrashThenPurge),
                    trash_ttl_ms: Some(60_000),
                },
            )
            .unwrap();
        eng.class_delete_with_fault(
            &owner,
            &cfg,
            Some(&ui_dir),
            &ViewClassDeleteReq {
                store: None,
                class_id: cid,
                plan_hash: plan.plan_hash,
                instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                data_policy: Some(DataDeletionPolicy::TrashThenPurge),
                confirm_slug: None,
                trash_ttl_ms: Some(60_000),
                include_other_principals: None,
                offline: None,
                tainted: None,
                expected_version: None,
            },
            Some(DeleteStopAfter::StoreApplied),
        )
        .unwrap();
        let mf = ui_dir.join(format!("widgets/{slug}.view.json"));
        assert!(mf.is_file());
        mf
    };
    let ro_crash_file = seed_crash_journal(&ro_be, "ro_crash");
    let shared_crash_file = seed_crash_journal(&shared_be, "shared_crash");

    let p_store = Store::from_backend_unhooked(Arc::clone(&p_be));
    let ro_store = Store::from_backend_unhooked(Arc::clone(&ro_be));
    let meta_store = Store::from_backend_unhooked(Arc::clone(&meta_be));
    meta_store.seed_owner("human:alice").unwrap();
    meta_store.seed_owner("human:bob").unwrap();
    meta_store
        .node_put(
            &owner,
            NodePutReq {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["meta".into()],
                body: json!({ "multi_user": true }),
                expected_version: None,
            },
        )
        .unwrap();
    let p_uid = p_store.sync_meta().unwrap().store_uid;
    let ro_uid = ro_store.sync_meta().unwrap().store_uid;
    let wrong_uid = "00000000000000000000000000000000";
    assert_ne!(p_uid, wrong_uid);
    assert_ne!(ro_uid, wrong_uid);

    let router = Arc::new(RoutingOpener::new(
        BTreeMap::from([
            (norm_key(&p_db.to_string_lossy()), p_op),
            (norm_key(&team_db.to_string_lossy()), team_op),
            (norm_key(&ro_db.to_string_lossy()), ro_op),
            (norm_key(&other_db.to_string_lossy()), other_op),
            (norm_key(&shared_db.to_string_lossy()), shared_op),
            (norm_key(&meta_db.to_string_lossy()), meta_op),
            (pg_target.to_string(), pg_op),
        ]),
        true,
    ));
    let sock = tmp.path().join("router.sock");
    let srv = start_unix_router(&sock, Arc::clone(&router)).await;
    let cfg_path = tmp.path().join("config.toml");
    let ui_cfg = json!({ "ui_dir": ui_dir.to_string_lossy() });

    // 1. mode = "ro" primary (effective == None): skips startup recovery, opens ro, denies writes.
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"archive\"\npath = {:?}\nprimary = true\nmode = \"ro\"\nstore_uid = {:?}\n",
            ro_db.to_string_lossy(),
            ro_uid
        ),
    )
    .unwrap();
    let ro_seq = ro_store.head_seq().unwrap();
    let (child, peer) = spawn_views(SpawnViewsOpts {
        sock: &sock,
        sock_backend: None,
        auth_token: None,
        builtin_root: &builtin_root,
        plugin_root: None,
        principal: "human:owner",
        store_target: Some(&ro_db.to_string_lossy()),
        config_path: Some(&cfg_path),
        config: ui_cfg.clone(),
    })
    .await;
    let _: ViewClassListResp = call_typed(&peer, METHOD_VIEWS_CLASS_LIST, json!({})).await;
    assert_eq!(ro_store.head_seq().unwrap(), ro_seq, "ro primary must skip startup recovery");
    assert!(ro_crash_file.is_file(), "ro primary recovery must not move crash mirror");
    assert!(!ui_dir.join(".trash").exists(), "ro primary recovery must not create .trash");
    assert!(
        router.opens.lock().unwrap().iter().all(|(_, ro)| *ro),
        "ro primary sqlite open must set read_only=true: {:?}",
        router.opens.lock().unwrap()
    );
    let err = peer
        .call(
            METHOD_VIEWS_CLASS_SAVE,
            json!({ "slug": "nope", "title": "Nope", "spec": sample_rpc_spec() }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("ro primary write denied");
    assert!(err.message.contains("mode=ro"), "{}", err.message);
    // Mismatched pinned store_uid on effective == None primary fails closed.
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"archive\"\npath = {:?}\nprimary = true\nmode = \"ro\"\nstore_uid = {:?}\n",
            ro_db.to_string_lossy(),
            wrong_uid
        ),
    )
    .unwrap();
    let err = peer
        .call(METHOD_VIEWS_CLASS_LIST, json!({}), Some(Duration::from_secs(5)), None)
        .await
        .expect_err("mismatched primary store_uid denied");
    assert!(err.message.contains("store_uid mismatch"), "{}", err.message);
    let _ = stop_views(child, peer).await;

    // 2. Multi-store host RPCs: ro alias/direct/symlink, uid mismatch on direct path, and all 9
    //    ui_dir-taking views/* RPCs suppressed on non-primary alias/direct/unmatched paths.
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins.extleak]\ngrant_manifest = true\n\
             [[stores]]\nalias = \"personal\"\npath = {:?}\nprimary = true\nmode = \"rw\"\nstore_uid = {:?}\n\
             [[stores]]\nalias = \"team-a\"\npath = {:?}\nmode = \"rw\"\n\
             [[stores]]\nalias = \"archive\"\npath = {:?}\nmode = \"ro\"\nstore_uid = {:?}\n",
            p_db.to_string_lossy(),
            p_uid,
            team_db.to_string_lossy(),
            ro_db.to_string_lossy(),
            wrong_uid
        ),
    )
    .unwrap();
    let (child, peer) = spawn_views(SpawnViewsOpts {
        sock: &sock,
        sock_backend: None,
        auth_token: None,
        builtin_root: &builtin_root,
        plugin_root: None,
        principal: "human:owner",
        store_target: Some(&p_db.to_string_lossy()),
        config_path: Some(&cfg_path),
        config: ui_cfg.clone(),
    })
    .await;
    for target in [
        "archive".to_string(),
        ro_db.to_string_lossy().into_owned(),
        ro_link.to_string_lossy().into_owned(),
    ] {
        let w_err = peer
            .call(
                METHOD_VIEWS_CLASS_SAVE,
                json!({ "store": target, "slug": "nope", "title": "N", "spec": sample_rpc_spec() }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err("ro write denied");
        assert!(w_err.message.contains("mode=ro"), "{target}: {}", w_err.message);
        let r_err = peer
            .call(METHOD_VIEWS_CLASS_LIST, json!({ "store": target }), Some(Duration::from_secs(5)), None)
            .await
            .expect_err("mismatched store_uid denied");
        assert!(r_err.message.contains("store_uid mismatch"), "{target}: {}", r_err.message);
    }
    assert_eq!(ro_store.head_seq().unwrap(), ro_seq);

    for (idx, target) in [
        "team-a".to_string(),
        team_db.to_string_lossy().into_owned(),
        other_db.to_string_lossy().into_owned(),
    ]
    .into_iter()
    .enumerate()
    {
        let listed: Value =
            call_typed(&peer, METHOD_VIEWS_CLASS_LIST, json!({ "store": target, "limit": 200 })).await;
        let titles = class_titles(&listed);
        assert!(!titles.contains_key("vc_personal_disk"), "{target}: {titles:?}");
        assert!(!titles.contains_key("extleak.extleak"), "{target}: {titles:?}");
        assert!(peer
            .call(
                METHOD_VIEWS_CLASS_GET,
                json!({ "store": target, "class_id": "vc_personal_disk" }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .is_err());
        if idx == 0 {
            let saved: ViewClassSaveResp = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_SAVE,
                json!({ "store": target, "slug": "personal_keep", "title": "T1", "spec": sample_rpc_spec() }),
            )
            .await;
            assert!(saved.record.class.disk_mirror_path.is_none());
            let got: ViewClassGetResp = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_GET,
                json!({ "store": target, "class_id": "vc_personal_keep" }),
            )
            .await;
            assert_eq!(got.mirror_state, MirrorSyncState::Disabled);
            let _: Value = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_FORK,
                json!({ "store": target, "source_class_id": "vc_personal_keep", "new_slug": "team_fork" }),
            )
            .await;
            assert!(!ui_dir.join("widgets/team_fork.view.json").exists());
            let mut v2_spec = sample_rpc_spec();
            v2_spec["title"] = json!("T2");
            let _: ViewClassSaveResp = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_SAVE,
                json!({ "store": target, "slug": "personal_keep", "title": "T2", "spec": v2_spec }),
            )
            .await;
            let _: Value = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_REVERT,
                json!({ "store": target, "class_id": "vc_personal_keep", "target_version": 1 }),
            )
            .await;
            let staged: ViewClassSaveResp = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_SAVE,
                json!({
                    "store": target,
                    "slug": "personal_keep",
                    "title": "T3",
                    "spec": v2_spec,
                    "capabilities": { "capabilities": ["ui.read", "state.read:task", "state.write:view_record"] },
                }),
            )
            .await;
            assert!(staged.staged_for_approval);
            let sv = staged.record.class.staged_version.unwrap();
            let _: Value = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_APPROVE_STAGED,
                json!({ "store": target, "class_id": "vc_personal_keep", "staged_version": sv }),
            )
            .await;
            let plan: ClassDeletionPlan = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_DELETE_PLAN,
                json!({
                    "store": target,
                    "class_id": "vc_personal_keep",
                    "data_policy": "trash_then_purge",
                    "trash_ttl_ms": 60_000,
                }),
            )
            .await;
            assert!(plan.owned_data_summary.disk_mirror_path.is_none());
            let _: ViewClassDeleteResp = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_DELETE,
                json!({
                    "store": target,
                    "class_id": "vc_personal_keep",
                    "plan_hash": plan.plan_hash,
                    "data_policy": "trash_then_purge",
                    "trash_ttl_ms": 60_000,
                }),
            )
            .await;
            assert!(!ui_dir.join(".trash").exists());
            let _: Value = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_RESTORE,
                json!({ "store": target, "class_id": "vc_personal_keep" }),
            )
            .await;
            let rec: ViewRecoverResp = call_typed(
                &peer,
                METHOD_VIEWS_RECOVER,
                json!({ "store": target, "reconcile_mirrors": true }),
            )
            .await;
            assert!(rec.reconciled_mirror_slugs.is_empty());
        } else {
            let slug = format!("np_{idx}");
            let saved: ViewClassSaveResp = call_typed(
                &peer,
                METHOD_VIEWS_CLASS_SAVE,
                json!({ "store": target, "slug": slug, "title": "NP", "spec": sample_rpc_spec() }),
            )
            .await;
            assert!(saved.record.class.disk_mirror_path.is_none(), "{target}");
            assert!(!ui_dir.join(format!("widgets/{slug}.view.json")).exists());
        }
        assert_eq!(std::fs::read(&keep_path).unwrap(), keep_bytes);
    }

    // turn=0 tools/call without turn_store/stores rejects raw paths, symlinks, memory, and URIs
    // for human callers and exact primary paths for non-human callers, with zero writes/mirrors.
    let team_store = Store::from_backend_unhooked(Arc::clone(&team_be));
    let p_seq_before = p_store.head_seq().unwrap();
    let team_seq_before = team_store.head_seq().unwrap();
    let opens_before = router.opens.lock().unwrap().len();
    let widgets_snapshot = || -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(ui_dir.join("widgets"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let widgets_before = widgets_snapshot();
    let human_trusted = BTreeMap::from([
        ("caller".into(), json!("human:alice")),
        ("principal".into(), json!("human:alice")),
    ]);
    let raw_cases = [
        ("human:alice", team_db.to_string_lossy().into_owned(), "raw_team"),
        ("human:alice", ro_db.to_string_lossy().into_owned(), "raw_ro"),
        ("human:alice", ro_link.to_string_lossy().into_owned(), "raw_ro_link"),
        ("human:alice", p_link.to_string_lossy().into_owned(), "raw_p_link"),
        ("human:alice", "memory".to_string(), "raw_memory"),
        ("human:alice", "postgres://user:s3cr3t@host/db".to_string(), "raw_pg"),
        ("agent:w1", p_db.to_string_lossy().into_owned(), "raw_agent_pri"),
    ];
    for (caller, raw_target, slug) in raw_cases {
        let raw_env = ToolCallEnvelope {
            name: TOOL_VIEW_CLASS_SAVE.into(),
            args: json!({
                "store": raw_target,
                "slug": slug,
                "title": "Denied",
                "spec": sample_rpc_spec(),
            }),
            turn: 0,
            trusted: BTreeMap::from([
                ("caller".into(), json!(caller)),
                ("principal".into(), json!(caller)),
            ]),
        };
        let err = peer
            .call(
                METHOD_TOOLS_CALL,
                serde_json::to_value(raw_env).unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err("turn=0 raw-target tools/call must fail closed");
        assert!(err.message.contains("permission denied"), "{slug}: {}", err.message);
        assert!(!err.message.contains("mode=ro"), "{slug} bypassed alias check: {}", err.message);
        assert!(!err.message.contains("s3cr3t"), "{slug} leaked password: {}", err.message);
        assert!(!ui_dir.join(format!("widgets/{slug}.view.json")).exists(), "{slug}");
    }
    assert_eq!(p_store.head_seq().unwrap(), p_seq_before);
    assert_eq!(team_store.head_seq().unwrap(), team_seq_before);
    assert_eq!(ro_store.head_seq().unwrap(), ro_seq);
    assert_eq!(
        router.opens.lock().unwrap().len(),
        opens_before,
        "rejected turn=0 raw-target tools/call must not open any store"
    );
    assert_eq!(widgets_snapshot(), widgets_before);
    assert_eq!(std::fs::read(&keep_path).unwrap(), keep_bytes);

    // turn=0 tools/call with omitted store still succeeds, and canonical non-primary alias via
    // trusted["stores"] (primary: false) still suppresses the disk mirror.
    let omitted_env = ToolCallEnvelope {
        name: TOOL_VIEW_CLASS_LIST.into(),
        args: json!({ "origin": "user" }),
        turn: 0,
        trusted: human_trusted,
    };
    let omitted_raw = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(omitted_env).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("turn=0 omitted-store list succeeds");
    let omitted_res: ToolCallResult = serde_json::from_value(omitted_raw).unwrap();
    let _: ViewClassListResp = serde_json::from_str(omitted_res.text.as_deref().unwrap()).unwrap();

    let alias_env = ToolCallEnvelope {
        name: TOOL_VIEW_CLASS_SAVE.into(),
        args: json!({
            "store": "team-a",
            "slug": "alias_np",
            "title": "AliasNP",
            "spec": sample_rpc_spec(),
        }),
        turn: 0,
        trusted: BTreeMap::from([
            ("caller".into(), json!("human:alice")),
            ("principal".into(), json!("human:alice")),
            (
                "stores".into(),
                json!({
                    "personal": {
                        "path": p_db.to_string_lossy(),
                        "primary": true,
                        "mode": "rw",
                    },
                    "team-a": {
                        "path": team_db.to_string_lossy(),
                        "socket": sock.to_string_lossy(),
                        "primary": false,
                        "mode": "rw",
                        "principal": "human:alice",
                    },
                }),
            ),
        ]),
    };
    let raw = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(alias_env).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("turn=0 canonical non-primary alias save");
    let res: ToolCallResult = serde_json::from_value(raw).unwrap();
    let val: Value = serde_json::from_str(res.text.as_deref().unwrap()).unwrap();
    assert!(val["record"]["class"]["disk_mirror_path"].is_null());
    assert!(!ui_dir.join("widgets/alias_np.view.json").exists());

    // Primary direct path (via symlink) still mirrors.
    let p_saved: ViewClassSaveResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "store": p_link.to_string_lossy(), "slug": "pri_ok", "title": "P", "spec": sample_rpc_spec() }),
    )
    .await;
    assert!(p_saved.record.class.disk_mirror_path.is_some());
    assert!(ui_dir.join("widgets/pri_ok.view.json").is_file());
    let _ = stop_views(child, peer).await;

    // 3. HostDirect ([plugins.views].store_id = team_db) suppresses mirror.
    let (child, peer) = spawn_views(SpawnViewsOpts {
        sock: &sock,
        sock_backend: None,
        auth_token: None,
        builtin_root: &builtin_root,
        plugin_root: None,
        principal: "human:owner",
        store_target: Some(&p_db.to_string_lossy()),
        config_path: Some(&cfg_path),
        config: json!({ "ui_dir": ui_dir.to_string_lossy(), "store_id": team_db.to_string_lossy() }),
    })
    .await;
    let hd = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "host_direct_np", "title": "HD", "spec": sample_rpc_spec() }),
        BTreeMap::new(),
    )
    .await
    .expect("HostDirect save");
    assert!(hd["record"]["class"]["disk_mirror_path"].is_null());
    assert!(!ui_dir.join("widgets/host_direct_np.view.json").exists());
    let _ = stop_views(child, peer).await;

    // 4. Single-store primary_target = None matching [store].path stays primary and mirrors.
    std::fs::write(&cfg_path, format!("[store]\npath = {:?}\n", p_db.to_string_lossy())).unwrap();
    let (child, peer) = spawn_views(SpawnViewsOpts {
        sock: &sock,
        sock_backend: None,
        auth_token: None,
        builtin_root: &builtin_root,
        plugin_root: None,
        principal: "human:owner",
        store_target: None,
        config_path: Some(&cfg_path),
        config: ui_cfg.clone(),
    })
    .await;
    let p_none: ViewClassSaveResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "store": p_db.to_string_lossy(), "slug": "pri_cfg_ok", "title": "P", "spec": sample_rpc_spec() }),
    )
    .await;
    assert!(p_none.record.class.disk_mirror_path.is_some());
    let _ = stop_views(child, peer).await;

    // 5. Shared primary via single-store [store] profile = "shared" (atts.is_empty() fallback):
    //    startup recovery leaves ui_dir/.trash untouched; host RPC & Primary/Opened suppress
    //    mirror unless shared_execution = true.
    std::fs::write(&cfg_path, "[store]\nprofile = \"shared\"\n").unwrap();
    let (child, peer) = spawn_views(SpawnViewsOpts {
        sock: &sock,
        sock_backend: None,
        auth_token: None,
        builtin_root: &builtin_root,
        plugin_root: None,
        principal: "human:owner",
        store_target: Some(&shared_db.to_string_lossy()),
        config_path: Some(&cfg_path),
        config: ui_cfg.clone(),
    })
    .await;
    let sh_list: Value = call_typed(&peer, METHOD_VIEWS_CLASS_LIST, json!({ "limit": 200 })).await;
    assert!(!class_titles(&sh_list).contains_key("vc_personal_disk"));
    assert!(shared_crash_file.is_file(), "shared primary recovery must not touch ui_dir");
    assert!(!ui_dir.join(".trash").exists(), "shared primary recovery must not create .trash");
    let sh_rpc: ViewClassSaveResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "slug": "sh_rpc", "title": "S", "spec": sample_rpc_spec() }),
    )
    .await;
    assert!(sh_rpc.record.class.disk_mirror_path.is_none());
    let sh_tool = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "sh_tool", "title": "S", "spec": sample_rpc_spec() }),
        BTreeMap::new(),
    )
    .await
    .expect("shared primary tool save");
    assert!(sh_tool["record"]["class"]["disk_mirror_path"].is_null());
    let sh_scope = serde_json::to_value(TurnStoreScope {
        origin_alias: "default".into(),
        origin_profile: "shared".into(),
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        ..Default::default()
    })
    .unwrap();
    let sh_opened_clamped = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "sh_open_no", "title": "S", "spec": sample_rpc_spec() }),
        BTreeMap::from([
            (TRUSTED_TURN_STORE.into(), sh_scope.clone()),
            (
                "stores".into(),
                json!({ "default": { "path": shared_db.to_string_lossy(), "socket": sock.to_string_lossy(), "primary": true, "profile": "shared", "mode": "rw" } }),
            ),
        ]),
    )
    .await
    .expect("shared opened save");
    assert!(sh_opened_clamped["record"]["class"]["disk_mirror_path"].is_null());
    let sh_exec_ok = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "sh_exec_ok", "title": "S", "spec": sample_rpc_spec() }),
        BTreeMap::from([
            (TRUSTED_TURN_STORE.into(), sh_scope),
            (
                "stores".into(),
                json!({ "default": { "path": shared_db.to_string_lossy(), "primary": true, "profile": "shared", "mode": "rw", "shared_execution": true } }),
            ),
        ]),
    )
    .await
    .expect("shared_execution primary save");
    assert!(sh_exec_ok["record"]["class"]["disk_mirror_path"].is_string());
    // Malformed config.toml fails closed to Shared with password redacted when trusted.stores routes.
    std::fs::write(&cfg_path, "[store]\nprofile = \"postgres://u:s3cr3t_cfg@h/db\"\n").unwrap();
    let bad_cfg_save = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "bad_cfg_no", "title": "B", "spec": sample_rpc_spec() }),
        BTreeMap::from([(
            "stores".into(),
            json!({ "default": { "path": shared_db.to_string_lossy(), "primary": true, "mode": "rw" } }),
        )]),
    )
    .await
    .expect("malformed cfg save");
    assert!(bad_cfg_save["record"]["class"]["disk_mirror_path"].is_null());
    let stderr = stop_views(child, peer).await;
    assert!(!stderr.contains("s3cr3t_cfg"), "stderr leaked password: {stderr}");

    // 6. store:meta multi_user = true primary suppresses mirror without [store] profile.
    std::fs::write(&cfg_path, "").unwrap();
    let (child, peer) = spawn_views(SpawnViewsOpts {
        sock: &sock,
        sock_backend: None,
        auth_token: None,
        builtin_root: &builtin_root,
        plugin_root: None,
        principal: "human:alice",
        store_target: Some(&meta_db.to_string_lossy()),
        config_path: Some(&cfg_path),
        config: ui_cfg.clone(),
    })
    .await;
    let meta_saved: ViewClassSaveResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "slug": "meta_no", "title": "M", "spec": sample_rpc_spec() }),
    )
    .await;
    assert!(meta_saved.record.class.disk_mirror_path.is_none());
    let _ = stop_views(child, peer).await;

    // 7. SingleUser loopback PostgreSQL primary stays Personal and mirrors.
    std::fs::write(&cfg_path, "[store]\nbackend = \"postgres\"\n").unwrap();
    let (child, peer) = spawn_views(SpawnViewsOpts {
        sock: &sock,
        sock_backend: Some("postgres"),
        auth_token: None,
        builtin_root: &builtin_root,
        plugin_root: None,
        principal: "human:owner",
        store_target: Some(pg_target),
        config_path: Some(&cfg_path),
        config: ui_cfg,
    })
    .await;
    let pg_personal = call_env(
        &peer,
        TOOL_VIEW_CLASS_SAVE,
        &json!({ "slug": "pg_personal_ok", "title": "PG", "spec": sample_rpc_spec() }),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.into(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "default".into(),
                origin_profile: "personal".into(),
                origin_remote: true,
                allowed_read: vec!["default".into()],
                allowed_write: vec!["default".into()],
                ..Default::default()
            })
            .unwrap(),
        )]),
    )
    .await
    .expect("loopback pg personal save");
    assert!(pg_personal["record"]["class"]["disk_mirror_path"].is_string());
    assert!(ui_dir.join("widgets/pg_personal_ok.view.json").is_file());
    let _ = stop_views(child, peer).await;

    srv.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn standalone_bridge_capability_gating_fail_closed_and_cross_owner() {
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::state::{Caller, CommitOp, OMITTED_ACTOR};
    use impromptu_store::adapter::TRUSTED_TURN_STORE;

    let tmp = TempDir::new().unwrap();
    let ui_dir = tmp.path().join("ui");
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
        mutable_tag_prefixes: vec!["view:".into(), "view_data_orphaned:".into()],
        ..Default::default()
    });
    let hooks = StoreHooks::with_default_policy("bridge-test", Arc::clone(&backend), pw).unwrap();
    hooks
        .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
        .unwrap();
    for kind in ["task", "workbench"] {
        hooks
            .register_node_schema(NodeSchema::new(NodeKind::new(kind).unwrap()))
            .unwrap();
    }
    hooks.set_require_non_empty_edge_kinds(true).unwrap();
    hooks.set_enforce_registered_schemas(true).unwrap();
    let store = Arc::new(Store::from_backend_unhooked(backend).with_hooks(hooks));

    // Seed a human-owned view_class (for cross-owner OMITTED_ACTOR update) and an expired
    // `soft_closed` view_instance owned by `agent:plugin.views` (so startup recovery commits
    // once `graph.write` is granted, and stays untouched while `graph.write` is withheld).
    let alice = Caller::new("human:alice");
    let seed_eng = ViewsEngine::new(store.clone());
    let alice_saved = seed_eng
        .class_save(
            &alice,
            &ViewsConfig::default(),
            None,
            &serde_json::from_value(json!({
                "slug": "alice_view",
                "title": "Alice v1",
                "spec": sample_rpc_spec()
            }))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(alice_saved.record.owner, "human:alice");
    let bridge_caller = Caller::raw("agent:plugin.views");
    let expired_inst = seed_eng
        .instance_create(
            &bridge_caller,
            &serde_json::from_value(json!({
                "class_id": alice_saved.record.class.id,
                "workbench_id": "wb-main"
            }))
            .unwrap(),
        )
        .unwrap();
    let expired_id = expired_inst.instance.id.clone();
    seed_eng
        .instance_delete(
            &bridge_caller,
            &ViewsConfig::default(),
            &serde_json::from_value(json!({ "instance_id": expired_id })).unwrap(),
        )
        .unwrap();
    let mut expired_node = store.node_get(&expired_id).unwrap().unwrap();
    assert!(expired_node.has_tag("status:soft_closed"));
    expired_node.body["soft_close_expires_ms"] = json!(1);
    store
        .commit_as(
            &bridge_caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(expired_id.clone()),
                tags: expired_node.tags,
                owner: OMITTED_ACTOR.into(),
                body: expired_node.body,
            }],
        )
        .unwrap();

    let spawn_bridged = |reg: RpcRegistry| {
        let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
        let (p_r, p_w) = tokio::io::split(plugin_io);
        let (h_r, h_w) = tokio::io::split(host_io);
        let env = BTreeMap::new();
        let task = tokio::spawn(async move { run_plugin_io_with_env(p_r, p_w, &env).await });
        let peer = RpcPeer::spawn(BufReader::new(h_r), h_w, reg);
        (peer, task)
    };
    async fn hello_call(peer: &RpcPeer, params: Value) -> Result<Value, RpcError> {
        peer.call(METHOD_PLUGIN_HELLO, params, Some(Duration::from_secs(5)), None)
            .await
    }
    async fn rpc_err(peer: &RpcPeer, method: &str, params: Value) -> Result<Value, RpcError> {
        peer.call(method, params, Some(Duration::from_secs(5)), None)
            .await
    }

    // Use a full-grant host registry so `counts` observes any RPC the plugin itself fails to gate.
    let counts = Arc::new(BridgeCounts::default());
    let (peer, task) = spawn_bridged(views_bridge_registry(
        (*store).clone(),
        Arc::clone(&counts),
        None,
    ));

    // 1. plugin/hello rejects invalid principal, accepts case-insensitive "STORE" fallback, 0 I/O.
    let bad_hello = hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "graph.read"],
            "config": {},
            "group_configs": {},
            "host": { "principal": "role:admin", "store_target": "memory" }
        }),
    )
    .await
    .expect_err("invalid principal rejected");
    assert_eq!(bad_hello.code, RpcErrorCode::InvalidParams.code());
    assert_eq!(counts.snapshot(), (0, 0, 0));

    // 2. Noop target stays storeless with zero bridge RPCs.
    hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "events.emit", "tables", "graph.read", "graph.write"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": { "principal": "STORE", "store_target": "noop" }
        }),
    )
    .await
    .expect("noop hello with STORE principal fallback");
    let noop_err = rpc_err(&peer, METHOD_VIEWS_CLASS_LIST, json!({}))
        .await
        .expect_err("noop target stays storeless");
    assert_eq!(noop_err.code, RpcErrorCode::InvalidParams.code());
    assert_eq!(counts.snapshot(), (0, 0, 0));

    // 3. Withheld graph.read denies reads with Forbidden and zero bridge RPCs.
    hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": { "principal": "human:alice", "store_target": "memory" }
        }),
    )
    .await
    .unwrap();
    let no_read = rpc_err(&peer, METHOD_VIEWS_CLASS_LIST, json!({}))
        .await
        .expect_err("withheld graph.read denied");
    assert_eq!(no_read.code, RpcErrorCode::Forbidden.code());
    assert!(no_read.message.starts_with(PERMISSION_DENIED_PREFIX), "{}", no_read.message);
    assert_eq!(counts.snapshot(), (0, 0, 0));

    // 4. graph.read only (withheld graph.write & tables): reads pass, startup recovery suppressed
    //    (0 commits), store_members probe skipped (0 try_read_table), writes return Forbidden.
    hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "graph.read"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": { "principal": "human:alice", "store_target": "memory" }
        }),
    )
    .await
    .unwrap();
    let listed: ViewClassListResp =
        call_typed(&peer, METHOD_VIEWS_CLASS_LIST, json!({ "origin": "user" })).await;
    assert_eq!(listed.classes.len(), 1);
    assert_eq!(counts.snapshot().1, 0, "withheld tables must skip store_members probe");
    assert_eq!(counts.snapshot().2, 0, "withheld graph.write must suppress startup recovery");
    assert!(store
        .node_get(&expired_id)
        .unwrap()
        .unwrap()
        .has_tag("status:soft_closed"));
    let no_write = rpc_err(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "slug": "blocked", "title": "B", "spec": sample_rpc_spec() }),
    )
    .await
    .expect_err("withheld graph.write denied");
    assert_eq!(no_write.code, RpcErrorCode::Forbidden.code());
    assert_eq!(counts.snapshot().2, 0);

    // 5. graph.read + graph.write without tables: fails closed to Shared (no ui_dir mirror,
    //    0 try_read_table probes).
    hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "events.emit", "graph.read", "graph.write"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": { "principal": "human:alice", "store_target": "memory" }
        }),
    )
    .await
    .unwrap();
    let no_tbl_save: ViewClassSaveResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "slug": "no_tbl", "title": "No Tbl", "spec": sample_rpc_spec() }),
    )
    .await;
    assert!(no_tbl_save.record.class.disk_mirror_path.is_none());
    assert_eq!(counts.snapshot().1, 0, "withheld tables must skip store_members probe");
    assert!(store
        .node_get(&expired_id)
        .unwrap()
        .unwrap()
        .has_tag("status:closed"));

    // 6. Remote-origin bridged target without explicit profile="personal" fails closed to Shared.
    hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "events.emit", "tables", "graph.read", "graph.write"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": {
                "principal": "human:alice",
                "store_target": "postgres://app:pw@127.0.0.1:5432/db"
            }
        }),
    )
    .await
    .unwrap();
    let remote_save: ViewClassSaveResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "slug": "remote_bridged", "title": "Remote", "spec": sample_rpc_spec() }),
    )
    .await;
    assert!(remote_save.record.class.disk_mirror_path.is_none());
    assert_eq!(counts.snapshot().1, 0, "remote bridged target defaults to Shared without probe");

    // 7. Full grants on memory: cross-owner update preserves human:alice via OMITTED_ACTOR,
    //    human-gated approve_staged fails closed under agent:plugin.views, and multi-store /
    //    turn_store / delegated-caller routing fails closed with redacted URI passwords.
    hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "events.emit", "tables", "graph.read", "graph.write"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": { "principal": "human:alice", "store_target": "memory" }
        }),
    )
    .await
    .unwrap();
    let updated: ViewClassSaveResp = call_typed(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({
            "slug": "alice_view",
            "title": "Alice v2",
            "expected_version": alice_saved.record.node_version,
            "spec": sample_rpc_spec()
        }),
    )
    .await;
    assert_eq!(updated.record.owner, "human:alice");
    assert_eq!(store.node_get("vc_alice_view").unwrap().unwrap().owner, "human:alice");
    assert_eq!(updated.record.class.title, "Alice v2");
    assert!(updated.record.class.disk_mirror_path.is_some());

    let approve_err = rpc_err(
        &peer,
        METHOD_VIEWS_CLASS_APPROVE_STAGED,
        json!({ "class_id": "vc_alice_view", "staged_version": 2 }),
    )
    .await
    .expect_err("approve_staged must reject agent:plugin.views");
    assert_eq!(approve_err.code, RpcErrorCode::Forbidden.code());

    for bad_store in ["team-b", "/tmp/other.db", "postgres://u:s3cr3t@h/db"] {
        let err = rpc_err(&peer, METHOD_VIEWS_CLASS_LIST, json!({ "store": bad_store }))
            .await
            .expect_err("non-primary/direct store denied in bridged mode");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{bad_store}: {err:?}");
        assert!(err.message.starts_with(PERMISSION_DENIED_PREFIX), "{}", err.message);
        assert!(!err.message.contains("s3cr3t"), "leaked password: {}", err.message);
    }
    let bad_envs = [
        ToolCallEnvelope {
            name: TOOL_VIEW_CLASS_LIST.into(),
            args: json!({}),
            turn: 1,
            trusted: BTreeMap::from([(
                TRUSTED_TURN_STORE.into(),
                json!({ "origin_alias": "default", "allowed_read": ["default"] }),
            )]),
        },
        ToolCallEnvelope {
            name: TOOL_VIEW_CLASS_LIST.into(),
            args: json!({}),
            turn: 1,
            trusted: BTreeMap::from([(
                "stores".into(),
                json!({ "default": { "path": "memory", "primary": true } }),
            )]),
        },
        ToolCallEnvelope {
            name: TOOL_VIEW_CLASS_LIST.into(),
            args: json!({ "store": "postgres://u:s3cr3t@h/db" }),
            turn: 0,
            trusted: BTreeMap::from([("caller".into(), json!("human:alice"))]),
        },
        ToolCallEnvelope {
            name: TOOL_VIEW_CLASS_LIST.into(),
            args: json!({}),
            turn: 0,
            trusted: BTreeMap::from([("caller".into(), json!("human:alice"))]),
        },
    ];
    for (idx, env) in bad_envs.into_iter().enumerate() {
        let err = rpc_err(&peer, METHOD_TOOLS_CALL, serde_json::to_value(env).unwrap())
            .await
            .expect_err("bridged scoped/delegated tool call denied");
        assert!(
            err.message.starts_with(PERMISSION_DENIED_PREFIX),
            "case {idx}: {}",
            err.message
        );
        assert!(!err.message.contains("s3cr3t"), "case {idx} leaked: {}", err.message);
    }

    // 8. Standalone [stores.archive] mode="ro" denies writes with Forbidden; config/reload to a
    //    non-primary store_id fails closed; re-hello to noop clears cached engine.
    let cfg_path = tmp.path().join("bridge_cfg.toml");
    std::fs::write(
        &cfg_path,
        "[stores.archive]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\n",
    )
    .unwrap();
    hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "events.emit", "tables", "graph.read", "graph.write"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": {
                "principal": "human:alice",
                "store_target": "memory",
                "config_path": cfg_path.to_string_lossy()
            }
        }),
    )
    .await
    .unwrap();
    let _: ViewClassListResp =
        call_typed(&peer, METHOD_VIEWS_CLASS_LIST, json!({ "store": "archive" })).await;
    let ro_err = rpc_err(
        &peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "slug": "ro_no", "title": "No", "spec": sample_rpc_spec() }),
    )
    .await
    .expect_err("standalone ro primary denies write");
    assert_eq!(ro_err.code, RpcErrorCode::Forbidden.code());
    assert!(ro_err.message.contains("mode=ro"), "{}", ro_err.message);

    let _: ConfigReloadResult = call_typed(
        &peer,
        METHOD_CONFIG_RELOAD,
        json!({ "config": { "store_id": "other" }, "group_configs": {} }),
    )
    .await;
    let reloaded_err = rpc_err(&peer, METHOD_VIEWS_CLASS_LIST, json!({}))
        .await
        .expect_err("reloaded non-primary store_id denied");
    assert_eq!(reloaded_err.code, RpcErrorCode::Forbidden.code());

    let before_noop = counts.snapshot();
    hello_call(
        &peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "events.emit", "tables", "graph.read", "graph.write"],
            "config": {},
            "group_configs": {},
            "host": { "principal": "human:alice", "store_target": "noop" }
        }),
    )
    .await
    .unwrap();
    assert!(rpc_err(&peer, METHOD_VIEWS_CLASS_LIST, json!({})).await.is_err());
    assert_eq!(counts.snapshot(), before_noop, "re-hello to noop must not touch bridge");

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    drop(peer);
    task.await.unwrap().unwrap();

    // 9. Host-enforced withheld `tables` & `events.emit`: `class_list` gracefully returns without
    //    `plugins` table rows, and `class_save` maps bridge `Forbidden` on `EmitEvent` to
    //    `RpcErrorCode::Forbidden`.
    let strict_counts = Arc::new(BridgeCounts::default());
    let (strict_peer, strict_task) = spawn_bridged(views_bridge_registry(
        (*store).clone(),
        Arc::clone(&strict_counts),
        Some(vec!["tools".into(), "graph.read".into(), "graph.write".into()]),
    ));
    hello_call(
        &strict_peer,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "oop",
            "granted": ["tools", "graph.read", "graph.write"],
            "config": { "ui_dir": ui_dir.to_string_lossy() },
            "group_configs": {},
            "host": { "principal": "human:alice", "store_target": "memory" }
        }),
    )
    .await
    .unwrap();
    let _: ViewClassListResp = call_typed(&strict_peer, METHOD_VIEWS_CLASS_LIST, json!({})).await;
    let emit_err = rpc_err(
        &strict_peer,
        METHOD_VIEWS_CLASS_SAVE,
        json!({ "slug": "no_emit", "title": "No Emit", "spec": sample_rpc_spec() }),
    )
    .await
    .expect_err("withheld events.emit must fail closed");
    assert_eq!(emit_err.code, RpcErrorCode::Forbidden.code(), "{emit_err:?}");
    assert_eq!(strict_counts.snapshot().2, 0);
    let _ = strict_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    strict_peer.close();
    drop(strict_peer);
    strict_task.await.unwrap().unwrap();
}
