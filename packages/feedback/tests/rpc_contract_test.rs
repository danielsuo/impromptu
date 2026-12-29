//! Manifest-vs-builder schema parity and live OOP JSON-RPC stdio contract tests for
//! `impromptu-feedback` (`feedback` agent capability).

use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_core_hello_methods, validate_hello_surface_methods,
    Capability, EventHandleResult, HostContext, PluginPolicyConfig, METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
use impromptu_core::state::{
    BridgeStoreBackend, Caller, GraphSchemaRegistry, NodeQuery, PluginStoreHost, StoreBackend,
    StoreTarget, TurnRouteRequest, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_READ,
    PERMISSION_DENIED_PREFIX, TRUSTED_TURN_STORE,
};
use impromptu_feedback::{
    feedback_host_methods, feedback_plugin_methods, find_feedback_bin, methods, plugin_builder,
    register_feedback_graph_schemas, run_plugin_io_with_env, run_plugin_io_with_env_and_host,
    set_feedback_status_typed, submit_feedback_with_attachments, FeedbackListReq, FeedbackStatus,
    FeedbackStatusReq, FeedbackSubmitReq, NewFeedback, FEEDBACK_CONSUMED_EVENTS,
    FEEDBACK_PLUGIN_TOML, METHOD_FEEDBACK_LIST, METHOD_FEEDBACK_SUBMIT, PLUGIN_NAME, RPC_VERSION,
};
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_store::{
    exec_store_bridge_rpc, in_memory_store, run_unix_store_server, MemoryBackend, OpenedStore,
    Store, StoreOpenParams, StoreServerOpener, STORE_SOCKET_ENV,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::BufReader;
use tokio::process::Command;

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
fn plugin_toml_matches_builder_tools_callbacks_and_schemas() {
    let plugin_methods = feedback_plugin_methods();
    assert!(feedback_host_methods().is_empty());
    for spec in &methods() {
        spec.validate().unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_core_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &plugin_methods).unwrap();

    let builder = plugin_builder();
    let builder_methods = builder.method_specs().unwrap();
    assert_eq!(method_specs_by_name(builder_methods), method_specs_by_name(plugin_methods.clone()));

    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        FEEDBACK_PLUGIN_TOML,
        Some(&PluginPolicyConfig { grant_manifest: true, ..Default::default() }),
    )
    .expect("parse plugin.toml");

    assert_eq!(spec.name, PLUGIN_NAME);
    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(spec.groups.len(), 1);
    assert!(spec
        .groups
        .iter()
        .any(|g| g.name == PLUGIN_NAME && g.scope.as_deref() == Some("agent")));
    assert!(spec.allowed.allows(Capability::Tools));
    assert!(spec.allowed.allows(Capability::EventsBlocking));
    assert!(spec.allowed.allows(Capability::GraphRead));
    assert!(spec.allowed.allows(Capability::GraphWrite));
    assert!(!spec.allowed.allows(Capability::Tables));
    assert!(!spec.allowed.allows(Capability::EventsEmit));
    assert!(spec.read_tables.is_empty());
    assert!(spec.write_tables.is_empty());

    let mut schema_reg = GraphSchemaRegistry::strict();
    register_feedback_graph_schemas(&mut schema_reg).unwrap();
    register_feedback_graph_schemas(&mut schema_reg).unwrap();
    assert_eq!(schema_reg.node_schemas().len(), 1);

    let manifest_tools: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
    let builder_decls = builder.tool_decls();
    let builder_tools: Vec<String> = builder_decls.iter().map(|t| t.name.clone()).collect();
    assert_eq!(manifest_tools, builder_tools);

    for (mt, bt) in spec.tools.iter().zip(builder_decls.iter()) {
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
    let expected_patterns: BTreeSet<String> =
        FEEDBACK_CONSUMED_EVENTS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(cb_patterns, expected_patterns);

    let specs = method_specs_by_name(plugin_methods);
    for m in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        METHOD_FEEDBACK_SUBMIT,
        METHOD_FEEDBACK_LIST,
    ] {
        assert!(specs.contains_key(m), "missing RPC method spec '{m}'");
    }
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

const FULL_GRANTS: &[&str] = &["tools", "events.blocking", "graph.read", "graph.write"];

#[derive(Default)]
struct BridgeCounts {
    reads: AtomicUsize,
    commits: AtomicUsize,
}

impl BridgeCounts {
    fn snapshot(&self) -> (usize, usize) {
        (self.reads.load(Ordering::SeqCst), self.commits.load(Ordering::SeqCst))
    }
}

fn graph_bridge_registry(store: Store, counts: Arc<BridgeCounts>) -> RpcRegistry {
    let mut reg = RpcRegistry::new();
    for method in [BRIDGE_METHOD_STORE_READ, BRIDGE_METHOD_STORE_COMMIT] {
        let st = store.clone();
        let counts_c = Arc::clone(&counts);
        reg.register_rpc(method, move |params: Value| {
            let st = st.clone();
            let counts_c = Arc::clone(&counts_c);
            async move {
                if method == BRIDGE_METHOD_STORE_READ {
                    counts_c.reads.fetch_add(1, Ordering::SeqCst);
                } else {
                    counts_c.commits.fetch_add(1, Ordering::SeqCst);
                }
                tokio::task::spawn_blocking(move || {
                    exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                })
                .await
                .map_err(|e| {
                    RpcError::new(RpcErrorCode::InternalError, format!("bridge join: {e}"))
                })?
            }
        })
        .unwrap();
    }
    reg
}

fn spawn_feedback_bin() -> Command {
    let bin = find_feedback_bin().expect("impromptu-feedback binary must be discoverable");
    let mut cmd = Command::new(&bin);
    cmd.env_remove(STORE_SOCKET_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_PRINCIPAL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    cmd
}

fn spawn_duplex_with_host(
    env: BTreeMap<String, String>,
    registry: RpcRegistry,
) -> (RpcPeer, tokio::task::JoinHandle<()>) {
    let (host_stream, plugin_stream) = tokio::io::duplex(64 * 1024);
    let (host_r, host_w) = tokio::io::split(host_stream);
    let (plug_r, plug_w) = tokio::io::split(plugin_stream);
    let task = tokio::spawn(async move {
        let _ = run_plugin_io_with_env_and_host(
            BufReader::new(plug_r),
            plug_w,
            &env,
            Arc::new(DefaultPluginStoreHost),
        )
        .await;
    });
    (RpcPeer::spawn(BufReader::new(host_r), host_w, registry), task)
}

fn spawn_duplex_bridged(registry: RpcRegistry) -> (RpcPeer, tokio::task::JoinHandle<()>) {
    let (host_stream, plugin_stream) = tokio::io::duplex(64 * 1024);
    let (host_r, host_w) = tokio::io::split(host_stream);
    let (plug_r, plug_w) = tokio::io::split(plugin_stream);
    let task = tokio::spawn(async move {
        let _ = run_plugin_io_with_env(BufReader::new(plug_r), plug_w, &BTreeMap::new()).await;
    });
    (RpcPeer::spawn(BufReader::new(host_r), host_w, registry), task)
}

#[tokio::test]
async fn oop_stdio_binary_roundtrips_tools_and_feedback_rpcs_over_store_bridge() {
    let store = in_memory_store();
    store.register_graph_schemas(register_feedback_graph_schemas).unwrap();
    let counts = Arc::new(BridgeCounts::default());

    let mut child = spawn_feedback_bin().spawn().expect("spawn impromptu-feedback");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = RpcPeer::spawn(stdout, stdin, graph_bridge_registry(store.clone(), Arc::clone(&counts)));
    let timeout = Some(Duration::from_secs(5));

    // 1. Handshake as agent capability group (`feedback`) with least-privilege grants.
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-fb-test",
                "granted": FULL_GRANTS,
                "config": { "default_scopes": ["ui/**"] },
                "group_configs": {
                    "feedback": { "enabled": true, "config": { "default_scopes": ["ui/**"] } }
                },
                "host": HostContext {
                    store_target: Some("memory".into()),
                    principal: Some("worker-fb-test".into()),
                    ..Default::default()
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("plugin/hello");
    assert_eq!(hello["name"], json!(PLUGIN_NAME));
    assert_eq!(hello["events"].as_array().unwrap().len(), 1);
    assert_eq!(hello["events"][0]["pattern"], json!("turn.start"));
    assert_eq!(hello["tools"].as_array().unwrap().len(), 2);

    // 2. Submit via `tools/call` `feedback_submit` -> persists open feedback as
    //    `agent:plugin.feedback` without creating tasks.
    let submit_res: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_submit",
                "turn": 1,
                "args": serde_json::to_value(FeedbackSubmitReq {
                    title: "Broken drawer animation".into(),
                    body: Some("Flickers on close".into()),
                    scopes: vec!["ui/components/drawer/**".into()],
                    ..Default::default()
                }).unwrap()
            }),
            timeout,
            None,
        )
        .await
        .expect("tools/call feedback_submit");
    let parsed_submit: Value = serde_json::from_str(submit_res["text"].as_str().unwrap()).unwrap();
    let fb_id = parsed_submit["feedback"]["id"].as_str().unwrap().to_string();
    assert_eq!(parsed_submit["feedback"]["status"], json!("open"));
    assert_eq!(parsed_submit["feedback"]["owner"], json!("agent:plugin.feedback"));
    assert!(store
        .node_query(NodeQuery { tags: vec!["task".into()], ..Default::default() })
        .unwrap()
        .is_empty());

    // 3. `feedback/list` returns the open item over `store/read`.
    let list_rpc: Value = peer
        .call(
            METHOD_FEEDBACK_LIST,
            serde_json::to_value(FeedbackListReq {
                status: Some("open".into()),
                ..Default::default()
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .expect("feedback/list");
    assert_eq!(list_rpc["counts"]["open"], json!(1));
    assert_eq!(list_rpc["items"][0]["id"], json!(fb_id));

    // 4. `feedback/submit` RPC applies configured `default_scopes` when explicit scopes are omitted.
    let rpc_sub: Value = peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "Header padding off" }), timeout, None)
        .await
        .expect("feedback/submit");
    assert_eq!(rpc_sub["feedback"]["context"]["file_scopes"], json!(["ui/**"]));
    assert_eq!(rpc_sub["feedback"]["owner"], json!("agent:plugin.feedback"));

    // 5. `turn.start` surfaces active feedback over the reverse-RPC bridge.
    let ev: EventHandleResult = serde_json::from_value(
        peer.call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "turn.start",
                "turn": 2,
                "payload": {},
                "state": { "plugin_state": {} }
            }),
            timeout,
            None,
        )
        .await
        .expect("turn.start over OOP bridge"),
    )
    .unwrap();
    let patch = ev.patch.expect("turn.start patch");
    assert!(patch["append_system"].as_str().is_some_and(|s| s.contains(&fb_id)));
    let (reads, commits) = counts.snapshot();
    assert!(reads > 0 && commits == 2, "reads={reads} commits={commits}");

    let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    peer.close();
    let _ = child.wait().await;
}

#[tokio::test]
async fn foreign_store_id_fails_closed_and_group_configs_stay_isolated() {
    let store = in_memory_store();
    let counts = Arc::new(BridgeCounts::default());
    let mut child = spawn_feedback_bin().spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = RpcPeer::spawn(stdout, stdin, graph_bridge_registry(store, Arc::clone(&counts)));
    let timeout = Some(Duration::from_secs(5));

    // Handshake with bound `store_id="bound-store"` and verify extra unknown group entries in
    // `group_configs` do not bleed into `FeedbackConfig`.
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-iso-test",
                "granted": FULL_GRANTS,
                "config": { "store_id": "bound-store" },
                "group_configs": {
                    "feedback": { "enabled": true, "config": {} },
                    "unrelated_group": { "enabled": true, "config": { "other_key": 1 } }
                },
                "host": HostContext {
                    store_target: Some("memory".into()),
                    ..Default::default()
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("hello must keep feedback group config isolated");
    assert_eq!(hello["tools"].as_array().unwrap().len(), 2);

    // Foreign store_id must fail closed on submit and list before any bridge RPC.
    for (method, params) in [
        (METHOD_FEEDBACK_SUBMIT, json!({ "title": "Foreign", "store_id": "other-store" })),
        (METHOD_FEEDBACK_LIST, json!({ "store_id": "other-store" })),
    ] {
        let err = peer
            .call(method, params, timeout, None)
            .await
            .expect_err("foreign store_id must fail closed");
        assert_eq!(err.code, RpcErrorCode::Forbidden as i64, "{method}: {err:?}");
        assert!(
            err.message.contains("bound to store_id 'bound-store'"),
            "unexpected error for {method}: {err:?}"
        );
    }
    assert_eq!(counts.snapshot(), (0, 0));

    // Unknown config fields must be rejected (deny_unknown_fields).
    let bad_reload = peer
        .call(
            "config/reload",
            json!({
                "config": {},
                "group_configs": {
                    "feedback": { "enabled": true, "config": { "unknown_key": true } }
                }
            }),
            timeout,
            None,
        )
        .await;
    assert!(bad_reload.is_err(), "unknown feedback config key must be rejected");

    let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    peer.close();
    let _ = child.wait().await;
}

async fn spawn_test_store_socket(
    backend: Arc<dyn StoreBackend>,
) -> (TempDir, std::path::PathBuf, tokio::task::JoinHandle<()>) {
    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("store.sock");
    let sock_srv = sock_path.clone();
    let opener = Arc::new(SharedMemoryOpener(backend));
    let store_task = tokio::spawn(async move {
        let _ = run_unix_store_server("store-test", Some("0.1.0"), opener, &sock_srv).await;
    });
    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sock_path.exists(), "store unix socket failed to appear");
    (dir, sock_path, store_task)
}

#[tokio::test]
async fn oop_accepts_reserved_store_host_principal_and_falls_back_to_plugin_agent() {
    let timeout = Some(Duration::from_secs(5));
    let bridge_store = in_memory_store();
    let counts = Arc::new(BridgeCounts::default());
    let mut child = spawn_feedback_bin().env("IMP_PRINCIPAL", "Store").spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let bin_peer = RpcPeer::spawn(stdout, stdin, graph_bridge_registry(bridge_store, counts));
    let bin_hello: Value = bin_peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "store",
                "granted": FULL_GRANTS,
                "config": {},
                "group_configs": {
                    "feedback": { "enabled": true, "config": {} }
                },
                "host": HostContext {
                    store_target: Some("memory".into()),
                    principal: Some(" STORE ".into()),
                    ..Default::default()
                },
            }),
            timeout,
            None,
        )
        .await
        .expect(
            "plugin/hello must filter case-insensitive store on host.principal and IMP_PRINCIPAL",
        );
    assert_eq!(bin_hello["tools"].as_array().unwrap().len(), 2);

    let submit_res: Value = bin_peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "Bridge caller check" }), timeout, None)
        .await
        .expect("feedback/submit over bridge");
    assert_eq!(submit_res["feedback"]["owner"], json!("agent:plugin.feedback"));

    let _ = bin_peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    bin_peer.close();
    let _ = child.wait().await;

    // In-proc with DefaultPluginStoreHost falls back to `Caller::agent(PLUGIN_NAME)`.
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let (_dir, sock_path, store_task) = spawn_test_store_socket(backend).await;
    let env =
        BTreeMap::from([(STORE_SOCKET_ENV.to_string(), sock_path.to_string_lossy().into_owned())]);
    let (host_peer, host_task) = spawn_duplex_with_host(env, RpcRegistry::new());
    let _: Value = host_peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "store",
                "config": {},
                "group_configs": { "feedback": { "enabled": true, "config": {} } },
                "host": HostContext {
                    store_target: Some("memory".into()),
                    principal: Some(" STORE ".into()),
                    ..Default::default()
                },
            }),
            timeout,
            None,
        )
        .await
        .expect("in-proc plugin/hello");
    let inproc_sub: Value = host_peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "Fallback caller check" }), timeout, None)
        .await
        .expect("feedback/submit with fallback Caller::agent(PLUGIN_NAME)");
    assert_eq!(inproc_sub["feedback"]["owner"], json!("agent:feedback"));
    let _ = host_peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    host_peer.close();
    let _ = host_task.await;
    store_task.abort();
}

#[tokio::test]
async fn hello_preserves_valid_principals_and_rejects_invalid_principals() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let (_dir, sock_path, store_task) = spawn_test_store_socket(backend).await;
    let timeout = Some(Duration::from_secs(5));
    let env =
        BTreeMap::from([(STORE_SOCKET_ENV.to_string(), sock_path.to_string_lossy().into_owned())]);

    for (raw_principal, expected_owner) in
        [("lead", "agent:lead"), ("agent:worker1", "agent:worker1"), ("human:owner", "human:owner")]
    {
        let (peer, task) = spawn_duplex_with_host(env.clone(), RpcRegistry::new());

        let _: Value = peer
            .call(
                METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": RPC_VERSION,
                    "agent_id": "store",
                    "config": {},
                    "group_configs": {
                        "feedback": { "enabled": true, "config": {} }
                    },
                    "host": HostContext {
                        store_target: Some("memory".into()),
                        principal: Some(raw_principal.into()),
                        ..Default::default()
                    },
                }),
                timeout,
                None,
            )
            .await
            .unwrap_or_else(|e| {
                panic!("hello failed for valid principal '{raw_principal}': {e:?}")
            });

        let submit_res: Value = peer
            .call(
                METHOD_FEEDBACK_SUBMIT,
                json!({ "title": format!("Check {raw_principal}") }),
                timeout,
                None,
            )
            .await
            .unwrap();
        assert_eq!(submit_res["feedback"]["owner"], json!(expected_owner));

        let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
        peer.close();
        let _ = task.await;
    }

    // Standalone OOP over the A2 bridge accepts `human:owner` in hello but never spoofs it on
    // `store/commit`, stamping `agent:plugin.feedback`.
    let bridge_store = in_memory_store();
    let mut child = spawn_feedback_bin().spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let oop_peer = RpcPeer::spawn(
        stdout,
        stdin,
        graph_bridge_registry(bridge_store, Arc::new(BridgeCounts::default())),
    );
    let _: Value = oop_peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "store",
                "granted": FULL_GRANTS,
                "config": {},
                "group_configs": { "feedback": { "enabled": true, "config": {} } },
                "host": HostContext {
                    store_target: Some("memory".into()),
                    principal: Some("human:owner".into()),
                    ..Default::default()
                },
            }),
            timeout,
            None,
        )
        .await
        .unwrap();
    let oop_sub: Value = oop_peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "No spoof" }), timeout, None)
        .await
        .unwrap();
    assert_eq!(oop_sub["feedback"]["owner"], json!("agent:plugin.feedback"));
    let _ = oop_peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    oop_peer.close();
    let _ = child.wait().await;

    for invalid_principal in ["bad space", "bad\nctrl", "human", "role:owner"] {
        let (host_stream, plugin_stream) = tokio::io::duplex(16 * 1024);
        let (host_r, host_w) = tokio::io::split(host_stream);
        let (plug_r, plug_w) = tokio::io::split(plugin_stream);
        let plugin_task = tokio::spawn(async move {
            let _ = impromptu_feedback::run_plugin_io(BufReader::new(plug_r), plug_w).await;
        });
        let peer = RpcPeer::spawn(BufReader::new(host_r), host_w, RpcRegistry::new());
        let err = peer
            .call(
                METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": RPC_VERSION,
                    "agent_id": "worker-1",
                    "config": {},
                    "group_configs": {
                        "feedback": { "enabled": true, "config": {} }
                    },
                    "host": HostContext {
                        principal: Some(invalid_principal.into()),
                        ..Default::default()
                    },
                }),
                timeout,
                None,
            )
            .await
            .expect_err("invalid principal must be rejected");
        assert_eq!(
            err.code,
            impromptu_core::rpc::RpcErrorCode::InvalidParams as i64,
            "unexpected error for '{invalid_principal}': {err:?}"
        );
        peer.close();
        let _ = plugin_task.await;
    }

    store_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inproc_host_feedback_enforces_turn_store_ro_mode_and_redacts_store_id() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(Arc::clone(&backend));
    let (dir, sock_path, store_task) = spawn_test_store_socket(backend).await;

    let env =
        BTreeMap::from([(STORE_SOCKET_ENV.to_string(), sock_path.to_string_lossy().into_owned())]);
    let (peer, plugin_task) = spawn_duplex_with_host(env, RpcRegistry::new());
    let timeout = Some(Duration::from_secs(5));

    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-fb",
                "config": { "store_id": "personal" },
                "group_configs": { "feedback": { "enabled": true, "config": {} } },
                "host": HostContext {
                    store_target: Some("memory".into()),
                    principal: Some("worker-fb".into()),
                    ..Default::default()
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("plugin/hello");

    let personal_scope = json!({
        "origin_alias": "personal",
        "origin_profile": "personal",
        "origin_remote": true,
        "allowed_read": ["personal", "team-a"],
        "allowed_write": ["personal"],
        "provenance": "directive",
    });
    let _: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_submit",
                "turn": 1,
                "args": { "title": "OOP_PERSONAL_CANARY" },
                "trusted": { TRUSTED_TURN_STORE: personal_scope }
            }),
            timeout,
            None,
        )
        .await
        .expect("matching personal origin submit");
    let seq_before = store.head_seq().unwrap();

    // Cross-store origin_alias denied on tools/call and suppressed on turn.start.
    let team_a_scope = json!({
        "origin_alias": "team-a",
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "provenance": "request",
    });
    for (name, args) in [
        ("feedback_submit", json!({ "title": "cross" })),
        ("feedback_list", json!({})),
        ("feedback_list", json!({ "store_id": "personal" })),
    ] {
        let err = peer
            .call(
                METHOD_TOOLS_CALL,
                json!({
                    "name": name,
                    "turn": 2,
                    "args": args,
                    "trusted": { TRUSTED_TURN_STORE: team_a_scope }
                }),
                timeout,
                None,
            )
            .await
            .expect_err(&format!("{name} must reject cross-store origin_alias"));
        assert!(err.message.contains("permission denied"), "{name}: {err:?}");
    }
    let ev_res: Value = peer
        .call(
            METHOD_EVENT_HANDLE,
            json!({
                "kind": "turn.start",
                "turn": 2,
                "payload": {},
                "state": { "plugin_state": {} },
                "trusted": { TRUSTED_TURN_STORE: team_a_scope }
            }),
            timeout,
            None,
        )
        .await
        .expect("cross-store turn.start");
    assert!(
        !ev_res.to_string().contains("OOP_PERSONAL_CANARY"),
        "OOP turn.start leaked personal feedback: {ev_res}"
    );

    // Raw path/URI store_id rejected with password redaction on both tools/call and typed RPCs.
    let cred_uri = "postgres://alice:s3cr3t_pw@127.0.0.1:5432/evil";
    for (method, params) in [
        (METHOD_FEEDBACK_SUBMIT, json!({ "title": "x", "store_id": cred_uri })),
        (METHOD_FEEDBACK_LIST, json!({ "store_id": cred_uri })),
        (
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_list",
                "turn": 3,
                "args": { "store_id": cred_uri },
                "trusted": { TRUSTED_TURN_STORE: personal_scope }
            }),
        ),
        (
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_submit",
                "turn": 3,
                "args": { "title": "x", "store_id": "/tmp/evil.db" },
                "trusted": { TRUSTED_TURN_STORE: personal_scope }
            }),
        ),
        (
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_list",
                "turn": 3,
                "args": {},
                "trusted": { TRUSTED_TURN_STORE: cred_uri }
            }),
        ),
    ] {
        let err = peer.call(method, params, timeout, None).await.expect_err("must reject raw/bad");
        assert!(err.message.contains("permission denied"), "{method}: {err:?}");
        assert!(!err.message.contains("s3cr3t_pw"), "{method} leaked password: {err:?}");
    }

    // mode = "ro" in trusted["stores"] rejects submit and allows list.
    let ro_trusted = json!({
        TRUSTED_TURN_STORE: personal_scope,
        "stores": { "personal": { "primary": true, "mode": "ro", "profile": "personal" } }
    });
    let ro_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_submit",
                "turn": 4,
                "args": { "title": "ro-write" },
                "trusted": ro_trusted
            }),
            timeout,
            None,
        )
        .await
        .expect_err("mode=ro must reject feedback_submit");
    assert!(
        ro_err.message.contains("permission denied") && ro_err.message.contains("read-only"),
        "{ro_err:?}"
    );
    let _: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "feedback_list", "turn": 4, "args": {}, "trusted": ro_trusted }),
            timeout,
            None,
        )
        .await
        .expect("mode=ro allows feedback_list");

    // Also verify config.toml `[stores.personal] mode = "ro"` rejects typed RPC submit.
    let ro_cfg = dir.path().join("ro.toml");
    std::fs::write(&ro_cfg, "[stores.personal]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\n").unwrap();
    let env2 =
        BTreeMap::from([(STORE_SOCKET_ENV.to_string(), sock_path.to_string_lossy().into_owned())]);
    let (peer2, pt2) = spawn_duplex_with_host(env2, RpcRegistry::new());
    let _: Value = peer2
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-fb-ro",
                "config": {},
                "group_configs": { "feedback": { "enabled": true, "config": {} } },
                "host": HostContext {
                    store_target: Some("memory".into()),
                    config_path: Some(ro_cfg),
                    principal: Some("worker-fb-ro".into()),
                    ..Default::default()
                }
            }),
            timeout,
            None,
        )
        .await
        .expect("ro plugin/hello");
    let cfg_ro_err = peer2
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "cfg-ro-no" }), timeout, None)
        .await
        .expect_err("config mode=ro must reject feedback/submit");
    assert_eq!(cfg_ro_err.code, RpcErrorCode::Forbidden as i64, "{cfg_ro_err:?}");
    assert!(
        cfg_ro_err.message.contains("permission denied") && cfg_ro_err.message.contains("read-only"),
        "{cfg_ro_err:?}"
    );
    let _: Value = peer2
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_list",
                "turn": 1,
                "args": {},
                "trusted": { TRUSTED_TURN_STORE: personal_scope }
            }),
            timeout,
            None,
        )
        .await
        .expect("config primary alias personal allows read");
    assert_eq!(store.head_seq().unwrap(), seq_before);

    // Transient `open_ro && !cache_ro` on a fresh session must not stick across turns:
    // turn 1 opens read-only via trusted `mode = "ro"`, turn 2 opens read-write and succeeds.
    let env3 =
        BTreeMap::from([(STORE_SOCKET_ENV.to_string(), sock_path.to_string_lossy().into_owned())]);
    let (peer3, pt3) = spawn_duplex_with_host(env3, RpcRegistry::new());
    let _: Value = peer3
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-fb-transient",
                "config": { "store_id": "personal" },
                "group_configs": { "feedback": { "enabled": true, "config": {} } },
                "host": HostContext {
                    store_target: Some("memory".into()),
                    principal: Some("worker-fb-transient".into()),
                    ..Default::default()
                }
            }),
            timeout,
            None,
        )
        .await
        .unwrap();
    let _: Value = peer3
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "feedback_list", "turn": 1, "args": {}, "trusted": ro_trusted }),
            timeout,
            None,
        )
        .await
        .expect("transient ro list");
    let _: Value = peer3
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_submit",
                "turn": 2,
                "args": { "title": "after-transient-ro" },
                "trusted": { TRUSTED_TURN_STORE: personal_scope }
            }),
            timeout,
            None,
        )
        .await
        .expect("subsequent rw submit must not reuse transient ro open");
    assert!(store.head_seq().unwrap() > seq_before);

    let _ = peer3.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    peer3.close();
    let _ = pt3.await;
    let _ = peer2.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    peer2.close();
    let _ = pt2.await;
    let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    peer.close();
    let _ = plugin_task.await;
    store_task.abort();
}

#[tokio::test]
async fn duplex_bridge_grants_noop_cross_owner_and_turn_start() {
    let store = in_memory_store();
    store.register_graph_schemas(register_feedback_graph_schemas).unwrap();
    let timeout = Some(Duration::from_secs(5));

    // Pre-seed a `human:alice`-owned feedback item and verify cross-owner status update via
    // `BridgeStoreBackend` + `exec_store_bridge_rpc` preserves `human:alice` using `OMITTED_ACTOR`.
    let alice = Caller::human("alice").unwrap();
    let seeded = submit_feedback_with_attachments(
        store.as_hooked_backend().as_ref(),
        &alice,
        "default",
        NewFeedback {
            title: "Alice spotted overlap",
            body: "On narrow pane",
            context: json!({}),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(seeded.owner, "human:alice");

    let store_for_bridge = store.clone();
    let seeded_id = seeded.id.clone();
    let updated = tokio::task::spawn_blocking(move || {
        let bridge = BridgeStoreBackend::new(Arc::new(move |method, params| {
            exec_store_bridge_rpc(&store_for_bridge, PLUGIN_NAME, None, method, params)
        }));
        set_feedback_status_typed(
            &bridge,
            &Caller::raw("agent:plugin.feedback"),
            "default",
            &seeded_id,
            &FeedbackStatusReq {
                status: "triaged".into(),
                triage_note: Some("reproduced".into()),
                ..Default::default()
            },
        )
    })
    .await
    .unwrap()
    .expect("cross-owner status update over bridge");
    assert_eq!(updated.feedback.status, FeedbackStatus::Triaged);
    assert_eq!(updated.feedback.owner, "human:alice");
    assert_eq!(store.node_get(&seeded.id).unwrap().unwrap().owner, "human:alice");

    let counts = Arc::new(BridgeCounts::default());
    let (peer, task) =
        spawn_duplex_bridged(graph_bridge_registry(store.clone(), Arc::clone(&counts)));
    let hello_with = |granted: &[&str], target: &str| {
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "worker-bridge",
            "granted": granted,
            "config": {},
            "group_configs": { "feedback": { "enabled": true, "config": {} } },
            "host": HostContext {
                store_target: Some(target.into()),
                principal: Some("worker-bridge".into()),
                ..Default::default()
            }
        })
    };
    let turn_start_req = |turn: u64| {
        json!({
            "kind": "turn.start",
            "turn": turn,
            "payload": {},
            "state": { "plugin_state": {} }
        })
    };

    // 1. No graph grants: everything fails closed (turn.start returns empty) with 0 bridge RPCs.
    let _: Value = peer
        .call(METHOD_PLUGIN_HELLO, hello_with(&["tools", "events.blocking"], "memory"), timeout, None)
        .await
        .unwrap();
    for (method, params, cap) in [
        (METHOD_FEEDBACK_LIST, json!({}), "graph.read"),
        (METHOD_FEEDBACK_SUBMIT, json!({ "title": "no-grant" }), "graph.write"),
    ] {
        let err = peer.call(method, params, timeout, None).await.unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden as i64, "{method}: {err:?}");
        assert!(
            err.message.starts_with(PERMISSION_DENIED_PREFIX) && err.message.contains(cap),
            "{method}: {err:?}"
        );
    }
    for (name, args, cap) in [
        ("feedback_list", json!({}), "graph.read"),
        ("feedback_submit", json!({ "title": "no-grant" }), "graph.write"),
    ] {
        let err = peer
            .call(METHOD_TOOLS_CALL, json!({ "name": name, "turn": 1, "args": args }), timeout, None)
            .await
            .unwrap_err();
        assert!(
            err.message.starts_with(PERMISSION_DENIED_PREFIX) && err.message.contains(cap),
            "{name}: {err:?}"
        );
    }
    let ev_none: EventHandleResult = serde_json::from_value(
        peer.call(METHOD_EVENT_HANDLE, turn_start_req(1), timeout, None).await.unwrap(),
    )
    .unwrap();
    assert!(ev_none.patch.is_none());
    assert_eq!(counts.snapshot(), (0, 0));

    // 2. `graph.read` only: `feedback/list` + `turn.start` succeed; writes denied with 0 commits.
    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            hello_with(&["tools", "events.blocking", "graph.read"], "memory"),
            timeout,
            None,
        )
        .await
        .unwrap();
    let listed: Value = peer.call(METHOD_FEEDBACK_LIST, json!({}), timeout, None).await.unwrap();
    assert_eq!(listed["counts"]["triaged"], json!(1));
    assert_eq!(listed["items"][0]["id"], json!(seeded.id));
    assert_eq!(listed["items"][0]["owner"], json!("human:alice"));
    let ev_ro: EventHandleResult = serde_json::from_value(
        peer.call(METHOD_EVENT_HANDLE, turn_start_req(2), timeout, None).await.unwrap(),
    )
    .unwrap();
    assert!(ev_ro
        .patch
        .expect("turn.start surfaces triaged item")["append_system"]
        .as_str()
        .is_some_and(|s| s.contains(&seeded.id) && s.contains("Alice spotted overlap")));
    let before_deny = counts.snapshot();
    assert!(before_deny.0 > 0 && before_deny.1 == 0);
    let sub_err = peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "ro-deny" }), timeout, None)
        .await
        .unwrap_err();
    assert_eq!(sub_err.code, RpcErrorCode::Forbidden as i64);
    let tool_sub_err = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "feedback_submit", "turn": 2, "args": { "title": "ro-deny" } }),
            timeout,
            None,
        )
        .await
        .unwrap_err();
    assert!(tool_sub_err.message.starts_with(PERMISSION_DENIED_PREFIX));
    assert_eq!(counts.snapshot(), before_deny);

    // 3. `graph.write` only: `feedback/submit` succeeds with 0 reads; reads denied.
    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            hello_with(&["tools", "events.blocking", "graph.write"], "memory"),
            timeout,
            None,
        )
        .await
        .unwrap();
    let before_wo = counts.snapshot();
    let wo_sub: Value = peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "write-only ok" }), timeout, None)
        .await
        .unwrap();
    assert_eq!(wo_sub["feedback"]["owner"], json!("agent:plugin.feedback"));
    assert_eq!(counts.snapshot(), (before_wo.0, before_wo.1 + 1));
    let list_err = peer.call(METHOD_FEEDBACK_LIST, json!({}), timeout, None).await.unwrap_err();
    assert_eq!(list_err.code, RpcErrorCode::Forbidden as i64);
    let ev_wo: EventHandleResult = serde_json::from_value(
        peer.call(METHOD_EVENT_HANDLE, turn_start_req(3), timeout, None).await.unwrap(),
    )
    .unwrap();
    assert!(ev_wo.patch.is_none());
    assert_eq!(counts.snapshot(), (before_wo.0, before_wo.1 + 1));

    // 4. Re-handshake with `noop` target clears cached bridge and issues 0 RPCs.
    let _: Value =
        peer.call(METHOD_PLUGIN_HELLO, hello_with(FULL_GRANTS, "noop"), timeout, None).await.unwrap();
    let before_noop = counts.snapshot();
    for (method, params) in [
        (METHOD_FEEDBACK_LIST, json!({})),
        (METHOD_FEEDBACK_SUBMIT, json!({ "title": "noop" })),
    ] {
        let err = peer.call(method, params, timeout, None).await.unwrap_err();
        assert!(err.message.contains("missing store_target"), "{method}: {err:?}");
    }
    let ev_noop: EventHandleResult = serde_json::from_value(
        peer.call(METHOD_EVENT_HANDLE, turn_start_req(4), timeout, None).await.unwrap(),
    )
    .unwrap();
    assert!(ev_noop.patch.is_none());
    assert_eq!(counts.snapshot(), before_noop);

    let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    peer.close();
    let _ = task.await;

    // 5. Missing bridge handlers on the host fail closed rather than hanging or succeeding.
    let (empty_peer, empty_task) = spawn_duplex_bridged(RpcRegistry::new());
    let _: Value = empty_peer
        .call(METHOD_PLUGIN_HELLO, hello_with(FULL_GRANTS, "memory"), timeout, None)
        .await
        .unwrap();
    assert!(empty_peer.call(METHOD_FEEDBACK_LIST, json!({}), timeout, None).await.is_err());
    assert!(empty_peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "no-bridge" }), timeout, None)
        .await
        .is_err());
    let _ = empty_peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    empty_peer.close();
    let _ = empty_task.await;
}

#[tokio::test]
async fn standalone_bridge_attachment_modes_and_transient_ro() {
    let dir = TempDir::new().unwrap();
    let store = in_memory_store();
    let counts = Arc::new(BridgeCounts::default());
    let (peer, task) =
        spawn_duplex_bridged(graph_bridge_registry(store.clone(), Arc::clone(&counts)));
    let timeout = Some(Duration::from_secs(5));

    let hello_cfg = |cfg_path: Option<std::path::PathBuf>, plugin_cfg: Value| {
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "worker-cfg",
            "granted": FULL_GRANTS,
            "config": plugin_cfg,
            "group_configs": { "feedback": { "enabled": true, "config": {} } },
            "host": HostContext {
                store_target: Some("memory".into()),
                config_path: cfg_path,
                principal: Some("worker-cfg".into()),
                ..Default::default()
            }
        })
    };

    // 1. `[stores.personal]` table-map `mode = "ro"` rejects submit with 0 commits and allows read.
    let map_cfg = dir.path().join("map_ro.toml");
    std::fs::write(&map_cfg, "[stores.personal]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\n")
        .unwrap();
    let _: Value = peer.call(METHOD_PLUGIN_HELLO, hello_cfg(Some(map_cfg), json!({})), timeout, None).await.unwrap();
    let err = peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "map-ro-no" }), timeout, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden as i64, "{err:?}");
    assert!(err.message.contains("read-only"), "{err:?}");
    assert_eq!(counts.snapshot().1, 0);
    let _: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_list",
                "turn": 1,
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
        .expect("standalone primary alias personal allows read");

    // 2. `[[stores]]` with non-primary `archive` RO blocks submit, then `config/reload` to `main`
    //    allows submit.
    let arr_cfg = dir.path().join("arr.toml");
    std::fs::write(
        &arr_cfg,
        "[[stores]]\nalias = \"main\"\npath = \"memory\"\nprimary = true\nmode = \"rw\"\n\n\
         [[stores]]\nalias = \"archive\"\npath = \"memory\"\nmode = \"ro\"\n",
    )
    .unwrap();
    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            hello_cfg(Some(arr_cfg), json!({ "store_id": "archive" })),
            timeout,
            None,
        )
        .await
        .unwrap();
    let arch_err = peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "archive-no" }), timeout, None)
        .await
        .unwrap_err();
    assert_eq!(arch_err.code, RpcErrorCode::Forbidden as i64);
    assert!(arch_err.message.contains("read-only"));
    assert_eq!(counts.snapshot().1, 0);
    let _: Value = peer
        .call(
            "config/reload",
            json!({ "config": { "store_id": "main" }, "group_configs": {} }),
            timeout,
            None,
        )
        .await
        .unwrap();
    let _: Value = peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "main-ok" }), timeout, None)
        .await
        .unwrap();
    assert_eq!(counts.snapshot().1, 1);

    // 3. `[store].path` + `[[store.attachments]]` keeps `default` primary RW and `ro_att` RO.
    let att_cfg = dir.path().join("att.toml");
    std::fs::write(
        &att_cfg,
        "[store]\npath = \"memory\"\n\n\
         [[store.attachments]]\nalias = \"ro_att\"\npath = \"memory\"\nmode = \"ro\"\n",
    )
    .unwrap();
    let _: Value = peer
        .call(METHOD_PLUGIN_HELLO, hello_cfg(Some(att_cfg.clone()), json!({})), timeout, None)
        .await
        .unwrap();
    let _: Value = peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "default-ok", "store_id": "default" }), timeout, None)
        .await
        .unwrap();
    assert_eq!(counts.snapshot().1, 2);
    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            hello_cfg(Some(att_cfg), json!({ "store_id": "ro_att" })),
            timeout,
            None,
        )
        .await
        .unwrap();
    let att_err = peer
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "ro-att-no" }), timeout, None)
        .await
        .unwrap_err();
    assert_eq!(att_err.code, RpcErrorCode::Forbidden as i64);
    assert_eq!(counts.snapshot().1, 2);

    // 4. Malformed configs fail closed in `plugin/hello` with URI password redaction.
    let bad_configs = [
        "[stores.a]\npath = \"memory\"\nmode = \"read_only\"\n",
        "[stores.a]\npath = \"memory\"\nmode = \"RO\"\n",
        "[stores.a]\npath = \"memory\"\nmode = \"postgres://u:s3cr3t_pw@h/db\"\n",
        "[stores.a]\nalias = \"b\"\npath = \"memory\"\n",
        "[stores.Foo]\npath = \"memory\"\n[stores.foo]\npath = \"memory\"\n",
        "[store]\npath = \"memory\"\n[stores.default]\npath = \"memory\"\n",
        "[stores.a]\npath = \"memory\"\nprimary = true\n[stores.b]\npath = \"memory\"\nprimary = true\n",
        "[[stores]]\nalias = \"bad/alias\"\npath = \"memory\"\n",
        "[stores.a]\nmode = \"ro\"\n",
        "stores = \"bad\"\n",
    ];
    for (idx, body) in bad_configs.iter().enumerate() {
        let p = dir.path().join(format!("bad_{idx}.toml"));
        std::fs::write(&p, body).unwrap();
        let err = match peer
            .call(METHOD_PLUGIN_HELLO, hello_cfg(Some(p.clone()), json!({})), timeout, None)
            .await
        {
            Err(e) => e,
            Ok(v) => panic!("bad config #{idx} must fail closed: {body} (got {v})"),
        };
        assert_eq!(err.code, RpcErrorCode::InvalidParams as i64, "bad #{idx}: {err:?}");
        assert!(!err.message.contains("s3cr3t_pw"), "bad #{idx} leaked password: {err:?}");
        // Verify 1:1 fail-closed parity and URI password redaction with DefaultPluginStoreHost.
        let host_err = DefaultPluginStoreHost
            .load_store_attachment_modes(Some(&p), Some(&StoreTarget::Memory))
            .unwrap_err();
        assert!(!host_err.contains("s3cr3t_pw"), "host bad #{idx} leaked password: {host_err}");
    }
    let bad_target = StoreTarget::Uri("unknown://alice:s3cr3t_pw@127.0.0.1:1/db".into());
    let fb_caller = Caller::raw("agent:feedback");
    let ro_open_err = DefaultPluginStoreHost
        .open_primary_read_only(
            "default",
            &bad_target,
            &TurnRouteRequest {
                label: PLUGIN_NAME,
                cfg_path: None,
                primary_target: Some(&bad_target),
                primary_socket: None,
                cfg_store_id: None,
                preconfigured: false,
                fallback_caller: &fb_caller,
            },
        )
        .err()
        .expect("unknown scheme read-only open must fail");
    assert!(!ro_open_err.contains("s3cr3t_pw"), "open_primary_read_only leaked: {ro_open_err}");

    // 5. Transient `open_ro && !cache_ro` on bridged OOP rejects write before `store/commit`,
    //    allows read, and allows a subsequent RW turn.
    let _: Value =
        peer.call(METHOD_PLUGIN_HELLO, hello_cfg(None, json!({})), timeout, None).await.unwrap();
    let scope = json!({
        "origin_alias": "default",
        "allowed_read": ["default"],
        "allowed_write": ["default"]
    });
    let ro_trusted = json!({
        TRUSTED_TURN_STORE: scope,
        "stores": { "default": { "primary": true, "mode": "ro" } }
    });
    let commits_before = counts.snapshot().1;
    let ro_sub = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_submit",
                "turn": 1,
                "args": { "title": "transient-ro-no" },
                "trusted": ro_trusted
            }),
            timeout,
            None,
        )
        .await
        .unwrap_err();
    assert!(ro_sub.message.starts_with(PERMISSION_DENIED_PREFIX) && ro_sub.message.contains("read-only"));
    assert_eq!(counts.snapshot().1, commits_before);
    let _: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": "feedback_list", "turn": 1, "args": {}, "trusted": ro_trusted }),
            timeout,
            None,
        )
        .await
        .unwrap();
    let _: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({
                "name": "feedback_submit",
                "turn": 2,
                "args": { "title": "transient-rw-ok" },
                "trusted": {
                    TRUSTED_TURN_STORE: scope,
                    "stores": { "default": { "primary": true, "mode": "rw" } }
                }
            }),
            timeout,
            None,
        )
        .await
        .unwrap();
    assert_eq!(counts.snapshot().1, commits_before + 1);

    let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    peer.close();
    let _ = task.await;
}
