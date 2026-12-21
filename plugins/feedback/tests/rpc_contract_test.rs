//! Manifest-vs-builder schema parity and live OOP JSON-RPC stdio contract tests for
//! `impromptu-feedback` (`feedback` agent capability + `feedback_flywheel` store policy).

use impromptu_feedback::{
    feedback_host_methods, feedback_plugin_methods, find_feedback_bin, methods, plugin_builder,
    promoted_task_id_for_feedback, FeedbackListReq, FeedbackPromoteReq, FeedbackResolveReq,
    FeedbackSubmitReq, FeedbackSyncReq, FEEDBACK_CONSUMED_EVENTS, FEEDBACK_FLYWHEEL_NAME,
    FEEDBACK_NODE_KIND, FEEDBACK_PLUGIN_TOML, METHOD_FEEDBACK_LIST, METHOD_FEEDBACK_PROMOTE,
    METHOD_FEEDBACK_RESOLVE, METHOD_FEEDBACK_SUBMIT, METHOD_FEEDBACK_SYNC, PLUGIN_NAME,
    RPC_VERSION,
};
use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    HostContext,
    PluginPolicyConfig,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_STATE_GET,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::validate_hello_methods;
use impromptu_core::rpc::{
    MethodSpec,
    RpcError,
    RpcErrorCode,
    RpcPeer,
    RpcRegistry,
    RPC_METHODS_METHOD,
};
use impromptu_store::{
    run_unix_store_server, Caller, CommitOp, MemoryBackend, NodePutReq, OpenedStore, Precondition,
    Store, StoreAfterCommit, StoreBackend, StoreOpenParams, StoreServerOpener, STORE_SOCKET_ENV,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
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
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    items.sort();
    items
}

#[test]
fn plugin_toml_matches_builder_tools_callbacks_and_schemas() {
    let plugin_methods = feedback_plugin_methods();
    assert!(feedback_host_methods().is_empty());
    for spec in &methods() {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &plugin_methods).unwrap();

    let builder = plugin_builder();
    let builder_methods = builder.method_specs().unwrap();
    assert_eq!(
        method_specs_by_name(builder_methods),
        method_specs_by_name(plugin_methods.clone())
    );

    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        FEEDBACK_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse plugin.toml");

    assert_eq!(spec.name, PLUGIN_NAME);
    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(spec.groups.len(), 2);
    assert!(spec
        .groups
        .iter()
        .any(|g| g.name == PLUGIN_NAME && g.scope.as_deref() == Some("agent")));
    assert!(spec
        .groups
        .iter()
        .any(|g| g.name == FEEDBACK_FLYWHEEL_NAME && g.scope.as_deref() == Some("store")));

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
    let mut expected_patterns: BTreeSet<String> = FEEDBACK_CONSUMED_EVENTS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    expected_patterns.insert("store.commit.after".to_string());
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
        METHOD_FEEDBACK_PROMOTE,
        METHOD_FEEDBACK_RESOLVE,
        METHOD_FEEDBACK_SYNC,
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

#[tokio::test]
async fn oop_stdio_binary_roundtrips_tools_and_feedback_rpcs_over_store_socket() {
    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("store.sock");
    let sock_srv = sock_path.clone();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(Arc::clone(&backend));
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

    let bin = find_feedback_bin().expect("impromptu-feedback binary must be discoverable");
    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &sock_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-feedback");

    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());
    let timeout = Some(Duration::from_secs(5));

    // 1. Handshake as agent capability group (`feedback`).
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-fb-test",
                "config": { "auto_promote": true },
                "group_configs": {
                    "feedback": { "enabled": true, "config": { "auto_promote": true } }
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
    assert_eq!(hello["tools"].as_array().unwrap().len(), 4);

    // 2. Submit via `tools/call` `feedback_submit` -> auto-promotes P0 task.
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
    let fb_id = parsed_submit["feedback"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = parsed_submit["promoted_task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(parsed_submit["task_created"], json!(true));
    assert_eq!(task_id, promoted_task_id_for_feedback(&fb_id));

    // 3. `feedback/promote` RPC is idempotent (created = false).
    let promote_rpc: Value = peer
        .call(
            METHOD_FEEDBACK_PROMOTE,
            serde_json::to_value(FeedbackPromoteReq {
                id: fb_id.clone(),
                ..Default::default()
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .expect("feedback/promote");
    assert_eq!(promote_rpc["created"], json!(false));
    assert_eq!(promote_rpc["task_id"], json!(task_id));

    // 4. `feedback/list` returns triaged item.
    let list_rpc: Value = peer
        .call(
            METHOD_FEEDBACK_LIST,
            serde_json::to_value(FeedbackListReq {
                status: Some("triaged".into()),
                ..Default::default()
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .expect("feedback/list");
    assert_eq!(list_rpc["counts"]["triaged"], json!(1));
    assert_eq!(list_rpc["items"][0]["id"], json!(fb_id));

    // 5. Mark task done in the backing Store server, then `feedback/sync` resolves feedback.
    let task_node = store.node_get(&task_id).unwrap().unwrap();
    let mut done_body = task_node.body.clone();
    done_body["status"] = json!("done");
    store
        .commit_as(
            &Caller::human("ui").unwrap(),
            &[Precondition::NodeVersion {
                id: task_id.clone(),
                expected: task_node.version,
            }],
            &[CommitOp::PutNode {
                id: Some(task_id.clone()),
                tags: vec!["task".into(), "status:done".into()],
                owner: task_node.owner.clone(),
                body: done_body,
            }],
        )
        .unwrap();

    let sync_rpc: Value = peer
        .call(
            METHOD_FEEDBACK_SYNC,
            serde_json::to_value(FeedbackSyncReq::default()).unwrap(),
            timeout,
            None,
        )
        .await
        .expect("feedback/sync");
    assert_eq!(sync_rpc["resolved_feedback"], json!([fb_id]));

    let resolved_rpc: Value = peer
        .call(
            METHOD_FEEDBACK_RESOLVE,
            serde_json::to_value(FeedbackResolveReq {
                id: fb_id.clone(),
                triage_note: Some("Verified fixed".into()),
                ..Default::default()
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .expect("feedback/resolve");
    assert_eq!(resolved_rpc["updated"][0]["status"], json!("resolved"));
    assert_eq!(
        resolved_rpc["updated"][0]["triage_note"],
        json!("Verified fixed")
    );

    let _ = peer
        .call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None)
        .await;
    peer.close();
    let _ = child.wait().await;
    store_task.abort();
}

#[tokio::test]
async fn oop_store_scope_feedback_flywheel_promotes_and_resolves_via_host_state_rpc() {
    let store = Arc::new(Store::from_backend_unhooked(Arc::new(MemoryBackend::new())));
    let caller = Caller::human("ui").unwrap();

    // Seed an open feedback node in Store.
    let fb_node = store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("fb-oop-fw-1".into()),
                expected_version: None,
                tags: vec![FEEDBACK_NODE_KIND.into(), "status:open".into()],
                body: json!({
                    "title": "OOP flywheel hook test",
                    "body": "Verify host/state_read roundtrip",
                    "status": "open",
                    "context": { "file_scopes": ["ui/assets/app.js"] },
                }),
            },
        )
        .unwrap();

    // Wire in-memory bidirectional RPC streams between host (serving `host/state_read`) and
    // `impromptu_feedback::run_plugin_io(...)` configured as Store-scope `feedback_flywheel`.
    let (host_stream, plugin_stream) = tokio::io::duplex(64 * 1024);
    let (host_r, host_w) = tokio::io::split(host_stream);
    let (plug_r, plug_w) = tokio::io::split(plugin_stream);

    let plugin_task = tokio::spawn(async move {
        impromptu_feedback::run_plugin_io(BufReader::new(plug_r), plug_w)
            .await
            .unwrap();
    });

    let store_for_host = Arc::clone(&store);
    let mut reg = RpcRegistry::new();
    let _ = reg.register_rpc(METHOD_STATE_GET, move |params: Value| {
        let store = Arc::clone(&store_for_host);
        async move {
            let key = params.get("key").and_then(Value::as_str).unwrap_or("");
            if let Some(id) = key.strip_prefix("node:") {
                let n = store
                    .node_get(id)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                return Ok(json!({ "value": n }));
            }
            if key.starts_with("edges?") {
                let mut src = None;
                let mut dst = None;
                let mut kind = None;
                for pair in key.trim_start_matches("edges?").split('&') {
                    if let Some((k, v)) = pair.split_once('=') {
                        match k {
                            "src" => src = Some(v.to_string()),
                            "dst" => dst = Some(v.to_string()),
                            "kind" => kind = Some(v.to_string()),
                            _ => {}
                        }
                    }
                }
                let edges = store
                    .edge_list_kind(src.as_deref(), dst.as_deref(), kind.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                return Ok(json!({ "value": edges }));
            }
            Ok(json!({ "value": Value::Null }))
        }
    });

    let peer = RpcPeer::spawn(BufReader::new(host_r), host_w, reg);
    let timeout = Some(Duration::from_secs(5));

    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "store",
                "config": {},
                "group_configs": {
                    FEEDBACK_FLYWHEEL_NAME: { "enabled": true, "config": { "default_priority": 0 } }
                },
                "host": HostContext::default(),
            }),
            timeout,
            None,
        )
        .await
        .unwrap();
    assert!(hello["tools"].as_array().unwrap().is_empty());
    assert_eq!(hello["events"].as_array().unwrap().len(), 1);
    assert_eq!(hello["events"][0]["pattern"], json!("store.commit.after"));

    let ev_res: Value = peer
        .call(
            "event/handle",
            json!({
                "kind": "store.commit.after",
                "turn": 0,
                "payload": { "seq": 1, "kind": "node.put", "target": fb_node.id }
            }),
            timeout,
            None,
        )
        .await
        .unwrap();
    let emits = ev_res["emit"].as_array().unwrap();
    assert_eq!(emits.len(), 1);
    assert_eq!(emits[0]["kind"], json!("store.commit.apply"));
    let apply: StoreAfterCommit = serde_json::from_value(emits[0]["payload"].clone()).unwrap();
    store
        .commit_as(&Caller::store(), &apply.preconditions, &apply.ops)
        .unwrap();

    let task_id = promoted_task_id_for_feedback(&fb_node.id);
    let task_node = store.node_get(&task_id).unwrap().expect("task committed");
    assert_eq!(task_node.body["priority"], json!(0));

    let _ = peer
        .call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None)
        .await;
    peer.close();
    let _ = plugin_task.await;
}

#[tokio::test]
async fn foreign_store_id_fails_closed_and_group_configs_stay_isolated() {
    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("store.sock");
    let sock_srv = sock_path.clone();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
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
    assert!(sock_path.exists());

    let bin = find_feedback_bin().expect("impromptu-feedback binary");
    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &sock_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());
    let timeout = Some(Duration::from_secs(5));

    // Handshake with agent-only config under params.config (including store_id="bound-store"):
    // FeedbackFlywheelConfig must NOT fail deny_unknown_fields on agent-group config keys.
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-iso-test",
                "config": { "sync_on_turn_start": false, "store_id": "bound-store" },
                "group_configs": {
                    "feedback": { "enabled": true, "config": {} },
                    "feedback_flywheel": { "enabled": true, "config": { "default_priority": 0 } }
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
        .expect("hello must keep feedback and feedback_flywheel configs isolated");
    assert_eq!(hello["tools"].as_array().unwrap().len(), 4);

    // Foreign store_id must fail closed on submit, list, promote, and resolve.
    for (method, params) in [
        (
            METHOD_FEEDBACK_SUBMIT,
            json!({ "title": "Foreign", "store_id": "other-store" }),
        ),
        (METHOD_FEEDBACK_LIST, json!({ "store_id": "other-store" })),
        (
            METHOD_FEEDBACK_PROMOTE,
            json!({ "id": "fb-1", "store_id": "other-store" }),
        ),
        (
            METHOD_FEEDBACK_RESOLVE,
            json!({ "id": "fb-1", "store_id": "other-store" }),
        ),
    ] {
        let err = peer
            .call(method, params, timeout, None)
            .await
            .expect_err("foreign store_id must fail closed");
        assert!(
            err.message.contains("bound to store_id 'bound-store'"),
            "unexpected error for {method}: {err:?}"
        );
    }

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
    assert!(
        bad_reload.is_err(),
        "unknown feedback config key must be rejected"
    );

    let _ = peer
        .call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None)
        .await;
    peer.close();
    let _ = child.wait().await;
    store_task.abort();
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
async fn oop_store_scope_accepts_reserved_store_host_principal_and_env() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Arc::new(Store::from_backend_unhooked(Arc::clone(&backend)));
    let caller = Caller::human("ui").unwrap();
    let fb_node = store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("fb-oop-store-principal-1".into()),
                expected_version: None,
                tags: vec![FEEDBACK_NODE_KIND.into(), "status:open".into()],
                body: json!({
                    "title": "Store OOP principal=store regression",
                    "body": "Verify host.principal=\"store\" boots and handles store.commit.after",
                    "status": "open",
                    "context": { "file_scopes": ["plugins/feedback/src/lib.rs"] },
                }),
            },
        )
        .unwrap();

    // 1. In-memory duplex host simulating `impromptu-store` sending `host.principal = Some("store")`
    //    alongside `agent_id = "store"` and `feedback_flywheel` enabled.
    let (host_stream, plugin_stream) = tokio::io::duplex(64 * 1024);
    let (host_r, host_w) = tokio::io::split(host_stream);
    let (plug_r, plug_w) = tokio::io::split(plugin_stream);
    let plugin_task = tokio::spawn(async move {
        impromptu_feedback::run_plugin_io(BufReader::new(plug_r), plug_w)
            .await
            .unwrap();
    });

    let store_for_host = Arc::clone(&store);
    let mut reg = RpcRegistry::new();
    let _ = reg.register_rpc(METHOD_STATE_GET, move |params: Value| {
        let store = Arc::clone(&store_for_host);
        async move {
            let key = params.get("key").and_then(Value::as_str).unwrap_or("");
            if let Some(id) = key.strip_prefix("node:") {
                let n = store
                    .node_get(id)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                return Ok(json!({ "value": n }));
            }
            if key.starts_with("edges?") {
                let mut src = None;
                let mut dst = None;
                let mut kind = None;
                for pair in key.trim_start_matches("edges?").split('&') {
                    if let Some((k, v)) = pair.split_once('=') {
                        match k {
                            "src" => src = Some(v.to_string()),
                            "dst" => dst = Some(v.to_string()),
                            "kind" => kind = Some(v.to_string()),
                            _ => {}
                        }
                    }
                }
                let edges = store
                    .edge_list_kind(src.as_deref(), dst.as_deref(), kind.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                return Ok(json!({ "value": edges }));
            }
            Ok(json!({ "value": Value::Null }))
        }
    });

    let peer = RpcPeer::spawn(BufReader::new(host_r), host_w, reg);
    let timeout = Some(Duration::from_secs(5));
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "store",
                "config": {},
                "group_configs": {
                    FEEDBACK_FLYWHEEL_NAME: { "enabled": true, "config": { "default_priority": 0 } }
                },
                "host": HostContext {
                    store_target: Some("default".into()),
                    principal: Some("store".into()),
                    ..Default::default()
                },
            }),
            timeout,
            None,
        )
        .await
        .expect("plugin/hello must accept host.principal=\"store\" for Store OOP plugins");
    assert_eq!(hello["events"].as_array().unwrap().len(), 1);
    assert_eq!(hello["events"][0]["pattern"], json!("store.commit.after"));

    let ev_res: Value = peer
        .call(
            "event/handle",
            json!({
                "kind": "store.commit.after",
                "turn": 0,
                "payload": { "seq": 1, "kind": "node.put", "target": fb_node.id }
            }),
            timeout,
            None,
        )
        .await
        .expect("event/handle store.commit.after");
    let emits = ev_res["emit"].as_array().unwrap();
    assert_eq!(emits.len(), 1);
    assert_eq!(emits[0]["kind"], json!("store.commit.apply"));
    let apply: StoreAfterCommit = serde_json::from_value(emits[0]["payload"].clone()).unwrap();
    store
        .commit_as(&Caller::store(), &apply.preconditions, &apply.ops)
        .unwrap();
    let task_id = promoted_task_id_for_feedback(&fb_node.id);
    assert!(
        store.node_get(&task_id).unwrap().is_some(),
        "flywheel must promote feedback node when booted with host.principal=\"store\""
    );

    let _ = peer
        .call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None)
        .await;
    peer.close();
    let _ = plugin_task.await;

    // 2. Real `impromptu-feedback` binary with `IMP_PRINCIPAL="Store"` and `host.principal=" STORE "`
    //    must fall back to `Caller::agent(PLUGIN_NAME)` ("agent:feedback").
    let (_dir, sock_path, store_task) = spawn_test_store_socket(backend).await;
    let bin = find_feedback_bin().expect("impromptu-feedback binary");
    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &sock_path)
        .env("IMP_PRINCIPAL", "Store")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let bin_peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());
    let bin_hello: Value = bin_peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "store",
                "config": { "auto_promote": false },
                "group_configs": {
                    "feedback": { "enabled": true, "config": { "auto_promote": false } }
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
    assert_eq!(bin_hello["tools"].as_array().unwrap().len(), 4);

    let submit_res: Value = bin_peer
        .call(
            METHOD_FEEDBACK_SUBMIT,
            json!({ "title": "Fallback caller check", "promote": false }),
            timeout,
            None,
        )
        .await
        .expect("feedback/submit with fallback Caller::agent(PLUGIN_NAME)");
    assert_eq!(submit_res["feedback"]["owner"], json!("agent:feedback"));

    let _ = bin_peer
        .call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None)
        .await;
    bin_peer.close();
    let _ = child.wait().await;
    store_task.abort();
}

#[tokio::test]
async fn hello_preserves_valid_principals_and_rejects_invalid_principals() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let (_dir, sock_path, store_task) = spawn_test_store_socket(backend).await;
    let bin = find_feedback_bin().expect("impromptu-feedback binary");
    let timeout = Some(Duration::from_secs(5));

    for (raw_principal, expected_owner) in [
        ("lead", "agent:lead"),
        ("agent:worker1", "agent:worker1"),
        ("human:owner", "human:owner"),
    ] {
        let mut child = Command::new(&bin)
            .env(STORE_SOCKET_ENV, &sock_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());

        let _: Value = peer
            .call(
                METHOD_PLUGIN_HELLO,
                json!({
                    "rpc_version": RPC_VERSION,
                    "agent_id": "store",
                    "config": { "auto_promote": false },
                    "group_configs": {
                        "feedback": { "enabled": true, "config": { "auto_promote": false } }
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
                json!({ "title": format!("Check {raw_principal}"), "promote": false }),
                timeout,
                None,
            )
            .await
            .unwrap();
        assert_eq!(submit_res["feedback"]["owner"], json!(expected_owner));

        let _ = peer
            .call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None)
            .await;
        peer.close();
        let _ = child.wait().await;
    }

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
            RpcErrorCode::InvalidParams as i64,
            "unexpected error for '{invalid_principal}': {err:?}"
        );
        peer.close();
        let _ = plugin_task.await;
    }

    store_task.abort();
}
