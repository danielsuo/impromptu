//! Manifest-vs-builder schema parity and live OOP JSON-RPC stdio contract tests for
//! `impromptu-feedback` (`feedback` agent capability).

use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_hello_surface_methods, HostContext, PluginPolicyConfig,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_feedback::{
    feedback_host_methods, feedback_plugin_methods, find_feedback_bin, methods, plugin_builder,
    FeedbackListReq, FeedbackSubmitReq, FEEDBACK_CONSUMED_EVENTS, FEEDBACK_PLUGIN_TOML,
    METHOD_FEEDBACK_LIST, METHOD_FEEDBACK_SUBMIT, PLUGIN_NAME, RPC_VERSION,
};
use impromptu_store::{
    run_unix_store_server, MemoryBackend, OpenedStore, Store, StoreBackend, StoreOpenParams,
    StoreServerOpener, STORE_SOCKET_ENV,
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
    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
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

    // 2. Submit via `tools/call` `feedback_submit` -> persists open feedback without creating tasks.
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
    assert!(store
        .node_query(impromptu_store::NodeQuery { tags: vec!["task".into()], ..Default::default() })
        .unwrap()
        .is_empty());

    // 3. `feedback/list` returns the open item.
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

    let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
    peer.close();
    let _ = child.wait().await;
    store_task.abort();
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

    // Handshake with bound `store_id="bound-store"` and verify extra unknown group entries in
    // `group_configs` do not bleed into `FeedbackConfig`.
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "worker-iso-test",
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

    // Foreign store_id must fail closed on submit and list.
    for (method, params) in [
        (METHOD_FEEDBACK_SUBMIT, json!({ "title": "Foreign", "store_id": "other-store" })),
        (METHOD_FEEDBACK_LIST, json!({ "store_id": "other-store" })),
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
    assert!(bad_reload.is_err(), "unknown feedback config key must be rejected");

    let _ = peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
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
async fn oop_accepts_reserved_store_host_principal_and_falls_back_to_plugin_agent() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let timeout = Some(Duration::from_secs(5));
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
        .call(METHOD_FEEDBACK_SUBMIT, json!({ "title": "Fallback caller check" }), timeout, None)
        .await
        .expect("feedback/submit with fallback Caller::agent(PLUGIN_NAME)");
    assert_eq!(submit_res["feedback"]["owner"], json!("agent:feedback"));

    let _ = bin_peer.call(METHOD_PLUGIN_SHUTDOWN, json!({}), timeout, None).await;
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

    for (raw_principal, expected_owner) in
        [("lead", "agent:lead"), ("agent:worker1", "agent:worker1"), ("human:owner", "human:owner")]
    {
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
            impromptu_core::rpc::RpcErrorCode::InvalidParams as i64,
            "unexpected error for '{invalid_principal}': {err:?}"
        );
        peer.close();
        let _ = plugin_task.await;
    }

    store_task.abort();
}
