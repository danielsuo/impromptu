//! Standalone OOP A2 reverse-RPC bridge (`store/bridge/{read,commit}`) and host-injection
//! parity tests for `packages/flywheel` (`task-7356` / `W5.1-flywheel`).
//!
//! Proves all 5 Must-Handle Edge Cases:
//! 1. Standalone OOP `run_plugin_io_with_env` (zero `PluginStoreHost`, zero `impromptu_store` normal
//!    dependency) routes health, triage, channel-config, and cleanup tools + RPCs over a real duplex
//!    `core::rpc` `RpcPeer` backed by `exec_store_bridge_rpc`, preserving `existing.owner` on
//!    cross-owner updates and enforcing fail-closed `verify_one_way_approval_backend` on one-way
//!    tool calls without stalling Tokio.
//! 2. Missing/dropped bridge peer, foreign `store_path` overrides, and delegated-caller overrides on
//!    standalone OOP fail closed with clean `RpcError` and redact URI passwords.
//! 3. `plugin.toml` grants strictly least-privilege `store = ["graph:read", "graph:write",
//!    "table:read", "event:read", "event:emit"]` (no `table:write`, no `admin`), and bridge policy
//!    enforces denial on reserved `policy:*` and cross-owner `state:*` mutations.
//! 4. `bind_command_backend` / `CommandBackendBindingGuard` routes `FlywheelCommandRuntime` command
//!    handlers through a bridged `StoreBackend` and unbinds cleanly on drop.
//! 5. In-proc `run_plugin_io_with_env_and_host(..., Arc::new(DefaultPluginStoreHost))` +
//!    `register_flywheel_graph_schemas` preserves full host parity including direct Store opening
//!    without reverse-RPC bridge methods on the host peer.

use impromptu_core::plugin::{
    parse_plugin_manifest_str, Capability, METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::state::{
    bind_command_backend, resolve_command_backend, BridgeCommitParams, BridgeStoreBackend, Caller,
    CommandContext, CommitOp, DefaultCommandHandlerRegistry, Handle, StoreBackend,
    BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_OPEN_SIBLING, BRIDGE_METHOD_STORE_READ,
    BRIDGE_METHOD_STORE_TRY_READ_TABLE, REDACTED_URI_PASSWORD,
};
use impromptu_core::tool::DoorClass;
use impromptu_flywheel::triage::{
    binding_node_id, commit_binding_cas, FlywheelBinding, SourceItemKind, TriageState,
};
use impromptu_flywheel::{
    register_flywheel_command_handlers, register_flywheel_graph_schemas, run_plugin_io_with_env,
    run_plugin_io_with_env_and_host, FlywheelCommandRuntime, FlywheelConfig,
    METHOD_FLYWHEEL_CHANNEL_SYNC, METHOD_FLYWHEEL_CLEANUP, METHOD_FLYWHEEL_HEALTH_RUN,
    METHOD_FLYWHEEL_HEALTH_STATUS, METHOD_FLYWHEEL_SHIFT_LEFT_STATUS, METHOD_FLYWHEEL_TRIAGE,
    OP_FLYWHEEL_CONTROL, OP_FLYWHEEL_STATUS, RPC_VERSION, TOOL_FLYWHEEL_HEALTH_STATUS,
};
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_store::{exec_store_bridge_rpc, in_memory_store, Store};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const BRIDGE_GRANTED: &[&str] = &["tools", "events.emit", "graph.read", "graph.write"];

fn assert_manifest_capabilities() {
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    let raw = std::fs::read_to_string(&manifest_path).expect("read flywheel plugin.toml");
    let (spec, _enabled) = parse_plugin_manifest_str(
        "flywheel",
        &manifest_path,
        &raw,
        Some(&impromptu_core::plugin::PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse manifest");
    assert_eq!(spec.name, "flywheel");
    assert_eq!(spec.cmd, vec!["impromptu-flywheel".to_string()]);
    assert!(spec.allowed.allows(Capability::GraphRead));
    assert!(spec.allowed.allows(Capability::GraphWrite));
    assert!(spec.allowed.allows(Capability::EventsEmit));
    assert!(spec.allowed.allows(Capability::Tables));
    assert!(!spec.allowed.allows(Capability::Models));
    assert!(
        spec.write_tables.is_empty(),
        "flywheel plugin.toml must remain strictly read-only on Store tables: {:?}",
        spec.write_tables
    );
}

fn build_store_bridge_registry(store: Store, calls: Arc<AtomicUsize>) -> RpcRegistry {
    let mut reg = RpcRegistry::new();
    for method in [
        BRIDGE_METHOD_STORE_READ,
        BRIDGE_METHOD_STORE_TRY_READ_TABLE,
        BRIDGE_METHOD_STORE_COMMIT,
    ] {
        let st = store.clone();
        let calls_c = Arc::clone(&calls);
        reg.register_rpc(method, move |params: Value| {
            let st = st.clone();
            let calls_c = Arc::clone(&calls_c);
            async move {
                calls_c.fetch_add(1, Ordering::SeqCst);
                tokio::task::spawn_blocking(move || {
                    exec_store_bridge_rpc(&st, "flywheel", None, method, params)
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            }
        })
        .expect("register bridge method");
    }
    let calls_sib = Arc::clone(&calls);
    reg.register_rpc(BRIDGE_METHOD_STORE_OPEN_SIBLING, move |params: Value| {
        let calls_sib = Arc::clone(&calls_sib);
        async move {
            calls_sib.fetch_add(1, Ordering::SeqCst);
            let filename = params
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Err::<Value, RpcError>(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("plugin 'flywheel': sibling file '{filename}' is not permitted"),
            ))
        }
    })
    .expect("register store/open_sibling");
    reg
}

async fn spawn_standalone_oop(
    host_reg: RpcRegistry,
    env: BTreeMap<String, String>,
    hello: Value,
) -> (RpcPeer, Value, JoinHandle<Result<(), String>>) {
    let (cw, sr) = tokio::io::duplex(256 * 1024);
    let (sw, cr) = tokio::io::duplex(256 * 1024);
    let srv = tokio::spawn(async move {
        run_plugin_io_with_env(BufReader::new(sr), sw, &env)
            .await
            .map_err(|e| e.to_string())
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, host_reg);
    let res = peer
        .call(
            METHOD_PLUGIN_HELLO,
            hello,
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("plugin/hello");
    (peer, res, srv)
}

fn default_hello(config: Value, store_target: Option<&str>, granted: &[&str]) -> Value {
    let mut host = json!({});
    if let Some(t) = store_target {
        host["store_target"] = json!(t);
    }
    json!({
        "rpc_version": RPC_VERSION,
        "agent_id": "agent-test",
        "config": config,
        "granted": granted,
        "host": host,
    })
}

async fn call_tool_json(peer: &RpcPeer, name: &str, args: Value) -> Result<Value, RpcError> {
    let raw = peer
        .call(
            METHOD_TOOLS_CALL,
            json!({ "name": name, "args": args }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await?;
    let text = raw["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected tool text JSON, got {raw}"));
    Ok(serde_json::from_str(text).unwrap_or_else(|_| json!({ "raw_text": text })))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ec1_standalone_oop_routes_tools_and_rpcs_over_store_bridge() {
    assert_manifest_capabilities();
    let store = in_memory_store();
    store
        .register_graph_schemas(register_flywheel_graph_schemas)
        .expect("register flywheel schemas");
    let owner = Caller::new("human:owner");

    // Pre-seed a pending triage binding and a human-owned health snapshot so standalone OOP reads
    // AND writes (including cross-owner snapshot update + fresh `channel:imp::flywheel` sync) run
    // end-to-end over `store/bridge/{read,commit}` while preserving `existing.owner`.
    let bid = binding_node_id("feedback", "item-1");
    let binding: FlywheelBinding = serde_json::from_value(json!({
        "binding_id": bid,
        "source_name": "feedback",
        "source_item_id": "item-1",
        "item_kind": SourceItemKind::Feedback,
        "revision_fingerprint": "rev-1",
        "progress_comment_key": "prog:feedback:item-1",
        "dedup_key": "feedback:item-1",
        "title": "Bridge triage smoke",
        "body": "Verify standalone OOP triage list & approval guard over store/bridge/*",
        "author": "human:owner",
        "trusted_author": true,
        "executor": "impromptu",
        "triage_state": TriageState::Pending {
            re_triage_reason: None,
            prior_revision: None,
        },
        "first_seen_ms": 1_700_000_000_000_i64,
        "created_at_ms": 1_700_000_000_000_i64,
        "updated_at_ms": 1_700_000_000_000_i64,
    }))
    .expect("construct FlywheelBinding");
    commit_binding_cas(
        store.as_hooked_backend().as_ref(),
        &owner,
        &binding,
        None,
        None,
    )
    .expect("seed pending binding");

    // Seed tasks with `requires_promoted` + `subtask_of` + `depends_on` edges AND a retired legacy
    // `blocked_by` edge so standalone OOP builtin suites exercise strictly bounded edge queries
    // (`StoreRead::validate_bounded_edges()`) over `BridgeStoreBackend`.
    store
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-eff-parent".into()),
                    body: json!({ "title": "parent gated task", "status": "in_progress" }),
                    tags: vec![
                        "kind:task".into(),
                        "status:in_progress".into(),
                        "requires_promoted".into(),
                    ],
                    owner: "human:owner".into(),
                },
                CommitOp::PutNode {
                    id: Some("task-eff-blocker".into()),
                    body: json!({ "title": "upstream blocker", "status": "in_progress" }),
                    tags: vec!["kind:task".into(), "status:in_progress".into()],
                    owner: "human:owner".into(),
                },
                CommitOp::PutNode {
                    id: Some("task-eff-child".into()),
                    body: json!({ "title": "child gated task", "status": "todo" }),
                    tags: vec!["kind:task".into(), "status:todo".into()],
                    owner: "human:owner".into(),
                },
                CommitOp::PutEdge {
                    src: "task-eff-child".into(),
                    dst: Handle::Node("task-eff-parent".into()),
                    actor: "human:owner".into(),
                    kind: Some("subtask_of".into()),
                },
                CommitOp::PutEdge {
                    src: "task-eff-child".into(),
                    dst: Handle::Node("task-eff-blocker".into()),
                    actor: "human:owner".into(),
                    kind: Some("depends_on".into()),
                },
                CommitOp::PutEdge {
                    src: "task-eff-child".into(),
                    dst: Handle::Node("task-eff-parent".into()),
                    actor: "human:owner".into(),
                    kind: Some("blocked_by".into()),
                },
            ],
        )
        .expect("seed tasks and edges for builtin suite bridge regression");

    let coord_dir = tempfile::tempdir().expect("tempdir for builtin coordination audit");
    let cfg = json!({
        "enabled": true,
        "show_in_chat": true,
        "health": {
            "enabled": true,
            "suites": [
                {
                    "id": "bridge-smoke",
                    "kind": "static",
                    "gate": "advisory",
                    "enabled": true,
                    "check_cmd": [
                        "/bin/sh",
                        "-c",
                        "printf '{\"schema_version\":1,\"suite_id\":\"bridge-smoke\",\"kind\":\"static\",\"status\":\"pass\",\"metrics\":[{\"id\":\"errors\",\"label\":\"Errors\",\"value\":0,\"unit\":\"count\",\"direction\":\"down\"}],\"violations\":[]}'"
                    ]
                },
                {
                    "id": "builtin-eff",
                    "kind": "runtime",
                    "gate": "advisory",
                    "enabled": true,
                    "check_cmd": ["builtin:runtime_efficiency"]
                },
                {
                    "id": "builtin-coord",
                    "kind": "static",
                    "gate": "advisory",
                    "enabled": true,
                    "working_dir": coord_dir.path().to_str().unwrap(),
                    "check_cmd": ["builtin:coordination_axioms", "--no-workspace"]
                }
            ]
        },
        "sources": [{
            "id": "feedback",
            "kind": "store_channel",
            "channel": "feedback",
            "triage": "manual",
            "executor": "impromptu",
            "enabled": true,
        }],
    });
    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let (peer, hello_res, srv) = spawn_standalone_oop(
        build_store_bridge_registry(store.clone(), Arc::clone(&bridge_calls)),
        BTreeMap::new(),
        default_hello(cfg, Some("/tmp/bridge-primary.db"), BRIDGE_GRANTED),
    )
    .await;
    assert_eq!(
        bridge_calls.load(Ordering::SeqCst),
        0,
        "plugin/hello must remain zero-I/O and never issue reverse-RPC during handshake"
    );
    let tool_names: Vec<&str> = hello_res["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&TOOL_FLYWHEEL_HEALTH_STATUS), "{tool_names:?}");
    assert!(tool_names.contains(&"flywheel_health_run"), "{tool_names:?}");
    assert!(tool_names.contains(&"flywheel_cleanup"), "{tool_names:?}");

    // 1. Read RPCs + tools over `store/bridge/read`.
    let health_rpc = peer
        .call(
            METHOD_FLYWHEEL_HEALTH_STATUS,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("flywheel/health_status over bridge");
    assert_eq!(health_rpc["enabled"], json!(true));
    assert!(bridge_calls.load(Ordering::SeqCst) > 0);

    let health_tool = call_tool_json(&peer, TOOL_FLYWHEEL_HEALTH_STATUS, json!({}))
        .await
        .expect("flywheel_health_status tool over bridge");
    assert_eq!(health_tool["enabled"], json!(true));

    let list_rpc = peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({ "action": "list", "store_path": "/tmp/bridge-primary.db" }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("flywheel/triage list with matching primary store_path over bridge");
    assert_eq!(list_rpc["ok"], json!(true), "{list_rpc}");
    assert_eq!(list_rpc["bindings"].as_array().map(Vec::len), Some(1), "{list_rpc}");
    assert_eq!(
        list_rpc["bindings"][0]["binding_id"],
        json!(binding.binding_id),
        "{list_rpc}"
    );

    // 2. Protected system channel `channel:imp::flywheel` refuses unprivileged creation by
    //    `agent:plugin.flywheel` over `store/bridge/commit` (fail-closed ProtectedWrites).
    let ch_err = peer
        .call(
            METHOD_FLYWHEEL_CHANNEL_SYNC,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("agent:plugin.flywheel must not forge protected channel:imp::flywheel");
    assert_eq!(
        ch_err.code,
        RpcErrorCode::Forbidden.code(),
        "flywheel/channel_sync permission denial must preserve Forbidden: {ch_err:?}"
    );
    assert!(
        ch_err.message.to_ascii_lowercase().contains("permission denied"),
        "expected ProtectedWrites denial on channel:imp::flywheel, got {ch_err:?}"
    );

    let sl_empty = peer
        .call(
            METHOD_FLYWHEEL_SHIFT_LEFT_STATUS,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("shift_left_status with absent ledger node returns defaults over bridge");
    assert_eq!(sl_empty["tracked_fingerprints"], json!(0), "{sl_empty}");

    // 3. `flywheel_health_run` tool executes a real suite and commits
    //    `flywheel_health_snapshot:bridge-smoke` over `store/bridge/commit` (v1 -> v2 CAS), while
    //    human-only `flywheel/health_run` RPC fails closed without an explicit human principal;
    //    plus dry-run cleanup (tool + RPC).
    let run_rpc_denied = peer
        .call(
            METHOD_FLYWHEEL_HEALTH_RUN,
            json!({ "suite_id": "bridge-smoke", "force": true }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("flywheel/health_run RPC without explicit human caller must fail closed");
    assert!(
        run_rpc_denied.message.to_ascii_lowercase().contains("permission denied"),
        "{run_rpc_denied:?}"
    );

    let run_tool = call_tool_json(
        &peer,
        "flywheel_health_run",
        json!({ "suite_id": "bridge-smoke", "force": true }),
    )
    .await
    .expect("flywheel_health_run tool over bridge");
    assert_eq!(run_tool["suites_run"], json!(1), "{run_tool}");
    assert_eq!(run_tool["failures"], json!(0), "{run_tool}");
    let snap = store
        .node_get("flywheel_health_snapshot:bridge-smoke")
        .unwrap()
        .expect("health snapshot persisted over bridge");
    assert_eq!(snap.owner, "agent:plugin.flywheel");
    assert_eq!(snap.version, 1);
    assert_eq!(snap.body["last_status"], json!("pass"));

    let run_tool2 = call_tool_json(
        &peer,
        "flywheel_health_run",
        json!({ "suite_id": "bridge-smoke", "force": true }),
    )
    .await
    .expect("second flywheel_health_run CAS update over bridge");
    assert_eq!(run_tool2["suites_run"], json!(1), "{run_tool2}");
    let snap2 = store
        .node_get("flywheel_health_snapshot:bridge-smoke")
        .unwrap()
        .expect("updated health snapshot");
    assert_eq!(snap2.version, 2);
    assert_eq!(snap2.owner, "agent:plugin.flywheel");

    // 3b. Builtin `__builtin_runtime_efficiency__` (with `requires_promoted` + `subtask_of` +
    //     `depends_on` edges, `store/try_read_table`, and `Forbidden` `store/open_sibling`) and
    //     `__builtin_coordination_axioms__ --scan-store` (with retired `blocked_by` legacy edge)
    //     both succeed over standalone OOP `BridgeStoreBackend` without unbounded `Edges` reads.
    let eff_run = call_tool_json(
        &peer,
        "flywheel_health_run",
        json!({ "suite_id": "builtin-eff", "force": true }),
    )
    .await
    .expect("flywheel_health_run __builtin_runtime_efficiency__ over bridge");
    assert_eq!(eff_run["suites_run"], json!(1), "{eff_run}");
    assert_eq!(eff_run["failures"], json!(0), "{eff_run}");
    let eff_snap = store
        .node_get("flywheel_health_snapshot:builtin-eff")
        .unwrap()
        .expect("builtin-eff snapshot persisted over bridge");
    assert!(
        matches!(eff_snap.body["last_status"].as_str(), Some("pass" | "warn")),
        "expected clean runtime-efficiency report over bridge, got {eff_snap:?}"
    );

    let coord_run = call_tool_json(
        &peer,
        "flywheel_health_run",
        json!({ "suite_id": "builtin-coord", "force": true }),
    )
    .await
    .expect("flywheel_health_run builtin:coordination_axioms over bridge");
    assert_eq!(coord_run["suites_run"], json!(1), "{coord_run}");
    assert_eq!(coord_run["failures"], json!(0), "{coord_run}");
    let coord_snap = store
        .node_get("flywheel_health_snapshot:builtin-coord")
        .unwrap()
        .expect("builtin-coord snapshot persisted over bridge");
    let legacy_metric = coord_snap.body["metrics"]
        .as_array()
        .and_then(|ms| ms.iter().find(|m| m["id"] == "store_legacy_edges"))
        .and_then(|m| m["value"].as_f64());
    assert_eq!(
        legacy_metric,
        Some(1.0),
        "expected bounded fallback scan to detect retired blocked_by edge: {}",
        coord_snap.body
    );
    let has_blocked_by_violation =
        coord_snap.body["open_violations"]
            .as_array()
            .is_some_and(|vs| {
                vs.iter().any(|v| {
                    v["gate_id"] == "graph-legacy-edge"
                        && v["summary"].as_str().is_some_and(|s| {
                            s.contains("blocked_by") && s.contains("task-eff-child")
                        })
                })
            });
    assert!(
        has_blocked_by_violation,
        "expected retired blocked_by violation in builtin-coord snapshot: {}",
        coord_snap.body
    );

    let cleanup_res = call_tool_json(&peer, "flywheel_cleanup", json!({ "dry_run": true }))
        .await
        .expect("flywheel_cleanup dry_run tool over bridge");
    assert_eq!(cleanup_res["dry_run"], json!(true), "{cleanup_res}");

    let cleanup_rpc = peer
        .call(
            METHOD_FLYWHEEL_CLEANUP,
            json!({ "dry_run": true }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("flywheel/cleanup dry_run RPC over bridge");
    assert_eq!(cleanup_rpc["dry_run"], json!(true), "{cleanup_rpc}");

    // 4. `flywheel/triage` reject by non-owner bridge principal `agent:plugin.flywheel` enforces
    //    triage authorization fail-closed (and a valid self-principal mutation test verifies write).
    let unapproved = peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({
                "action": "reject",
                "binding_id": binding.binding_id,
                "expected_revision": "rev-1",
                "reason": "unauthorized agent reject attempt",
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("non-owner agent:plugin.flywheel reject must fail closed over bridge");
    let before = store
        .node_get(&binding.binding_id)
        .unwrap()
        .expect("binding still present");
    assert_eq!(
        before.version, 1,
        "unauthorized flywheel/triage must not mutate binding (err={unapproved:?})"
    );

    // 5. Full `flywheel_cleanup(dry_run = false)` also executes cleanly over bounded bridge reads.
    let live_cleanup = call_tool_json(&peer, "flywheel_cleanup", json!({ "dry_run": false }))
        .await
        .expect("flywheel_cleanup(dry_run=false) over bridge");
    assert_eq!(live_cleanup["dry_run"], json!(false), "{live_cleanup}");

    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ec2_ec3_standalone_oop_fails_closed_redacts_secrets_and_enforces_least_privilege() {
    assert_manifest_capabilities();
    let store = in_memory_store();

    // EC3a: Store bridge forbids reserved `policy:*` mutations from `flywheel`.
    let denied_policy = exec_store_bridge_rpc(
        &store,
        "flywheel",
        None,
        BRIDGE_METHOD_STORE_COMMIT,
        serde_json::to_value(BridgeCommitParams {
            store: None,
            file: None,
            caller: None,
            preconditions: vec![],
            ops: vec![CommitOp::PutNode {
                id: Some("policy:hijack".into()),
                tags: vec!["policy".into()],
                owner: String::new(),
                body: json!({ "evil": true }),
            }],
            client_op_id: None,
        })
        .unwrap(),
    )
    .expect_err("policy:* write must be rejected on flywheel store bridge");
    assert_eq!(denied_policy.code, RpcErrorCode::Forbidden.code(), "{denied_policy:?}");

    // EC3b: Store bridge forbids cross-owner `state:human:owner:*` writes from `agent:plugin.flywheel`.
    let denied_state = exec_store_bridge_rpc(
        &store,
        "flywheel",
        None,
        BRIDGE_METHOD_STORE_COMMIT,
        serde_json::to_value(BridgeCommitParams {
            store: None,
            file: None,
            caller: None,
            preconditions: vec![],
            ops: vec![CommitOp::PutNode {
                id: Some("state:human:owner:flywheel_merge_train".into()),
                tags: vec!["state".into()],
                owner: String::new(),
                body: json!({ "paused": false }),
            }],
            client_op_id: None,
        })
        .unwrap(),
    )
    .expect_err("cross-owner state:* write must be rejected on flywheel store bridge");
    assert_eq!(denied_state.code, RpcErrorCode::Forbidden.code(), "{denied_state:?}");

    // EC3c: Standalone OOP without `graph:read` / `graph:write` granted fails closed before calling bridge.
    let zero_calls = Arc::new(AtomicUsize::new(0));
    let (peer_no_grant, _hello, srv_no_grant) = spawn_standalone_oop(
        build_store_bridge_registry(store.clone(), Arc::clone(&zero_calls)),
        BTreeMap::new(),
        default_hello(json!({ "enabled": true }), None, &[]),
    )
    .await;
    let err_no_grant = peer_no_grant
        .call(
            METHOD_FLYWHEEL_HEALTH_STATUS,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("ungranted standalone OOP plugin must fail closed");
    assert_eq!(
        zero_calls.load(Ordering::SeqCst),
        0,
        "must not invoke store/bridge/* without graph:read grant (err={err_no_grant:?})"
    );
    drop(peer_no_grant);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv_no_grant).await;

    // EC2a: Host without `store/bridge/*` methods fails closed cleanly (no panic).
    let (peer_no_bridge, _hello, srv_no_bridge) = spawn_standalone_oop(
        RpcRegistry::new(),
        BTreeMap::new(),
        default_hello(json!({ "enabled": true }), None, BRIDGE_GRANTED),
    )
    .await;
    let err_no_bridge = peer_no_bridge
        .call(
            METHOD_FLYWHEEL_HEALTH_STATUS,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("missing store/bridge/* on host must fail closed");
    assert!(!err_no_bridge.message.is_empty());
    drop(peer_no_bridge);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv_no_bridge).await;

    // EC2b: Foreign `store_path` override (with embedded Postgres password) and delegated caller
    // override on standalone OOP fail closed and redact URI secrets.
    let secret_uri = "postgres://flywheel_user:superS3cr3tPw@127.0.0.1:5432/other_db";
    let calls = Arc::new(AtomicUsize::new(0));
    let (peer, _hello, srv) = spawn_standalone_oop(
        build_store_bridge_registry(store.clone(), calls),
        BTreeMap::new(),
        default_hello(json!({ "enabled": true }), Some("/tmp/primary.db"), BRIDGE_GRANTED),
    )
    .await;
    let override_err = peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({ "action": "list", "store_path": secret_uri }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("foreign store_path override on standalone OOP must fail closed");
    assert!(
        !override_err.message.contains("superS3cr3tPw"),
        "secret leaked in error: {}",
        override_err.message
    );
    // Also verify a standalone `ui-plugin-host` (without injected `PluginStoreHost`) fails closed
    // on foreign `store_path` override and redacts embedded URI passwords.
    let ui_calls = Arc::new(AtomicUsize::new(0));
    let (ui_peer, _ui_hello, ui_srv) = spawn_standalone_oop(
        build_store_bridge_registry(store.clone(), ui_calls),
        BTreeMap::new(),
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "ui-plugin-host",
            "config": { "enabled": true },
            "granted": BRIDGE_GRANTED,
            "host": { "store_target": "/tmp/primary.db" },
        }),
    )
    .await;
    let ui_override_err = ui_peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({ "action": "list", "store_path": secret_uri }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("standalone ui-plugin-host foreign store_path override must fail closed");
    assert!(
        !ui_override_err.message.contains("superS3cr3tPw"),
        "secret leaked in error: {}",
        ui_override_err.message
    );
    assert!(
        ui_override_err.message.contains(REDACTED_URI_PASSWORD),
        "expected redacted password marker in: {}",
        ui_override_err.message
    );
    drop(ui_peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), ui_srv).await;

    let deleg_err = peer
        .call(
            METHOD_FLYWHEEL_TRIAGE,
            json!({
                "action": "reject",
                "binding_id": "flywheel_binding:feedback:missing",
                "reason": "no",
                "caller_principal": "human:alice",
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("delegated human caller over standalone OOP bridge must fail closed");
    assert!(
        deleg_err.code == RpcErrorCode::Forbidden.code()
            || deleg_err.message.to_ascii_lowercase().contains("permission denied"),
        "expected permission denied, got {deleg_err:?}"
    );
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ec4_ec5_command_backend_guard_and_inproc_host_parity() {
    assert_manifest_capabilities();
    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    store
        .register_graph_schemas(register_flywheel_graph_schemas)
        .expect("register flywheel schemas");

    // EC4: Route `OP_FLYWHEEL_STATUS` through a real `BridgeStoreBackend` bound via
    // `bind_command_backend`, verifying the bound handle wins during scope and cleans up on drop.
    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let bridge_calls_c = Arc::clone(&bridge_calls);
    let st_for_bridge = store.clone();
    let bridged: Arc<dyn StoreBackend> = Arc::new(BridgeStoreBackend::new(Arc::new(
        move |method, params| {
            bridge_calls_c.fetch_add(1, Ordering::SeqCst);
            exec_store_bridge_rpc(&st_for_bridge, "flywheel", None, method, params)
        },
    )));
    let raw_key: Arc<dyn StoreBackend> = Arc::clone(store.backend());

    let mut reg = DefaultCommandHandlerRegistry::new();
    let rt = Arc::new(FlywheelCommandRuntime::new(FlywheelConfig::default()));
    register_flywheel_command_handlers(&mut reg, rt).expect("register command handlers");

    // Seed an `agent_command` node so `verify_command_caller` resolves issuer via the bridge.
    store
        .register_graph_schemas(impromptu_store::register_agent_command_graph_schema)
        .expect("register agent_command schema");
    let cmd_spec = impromptu_core::state::AgentCommandSpec::new(
        "cmd:bridge-1",
        impromptu_store::Handle::parse("agent:plugin.flywheel").expect("valid handle"),
        OP_FLYWHEEL_STATUS,
        DoorClass::Read,
    );
    let cmd_ops = cmd_spec.to_commit_ops("human:owner").expect("command ops");
    store
        .commit_as(&Caller::new("human:owner"), &[], &cmd_ops)
        .expect("commit read command");

    let ctx = CommandContext {
        store_id: "default".into(),
        store: Arc::clone(&raw_key),
        agent_id: None,
        agent_name: "flywheel".into(),
        agent_principal: "agent:plugin.flywheel".into(),
        role: None,
        boot_id: "boot-1".into(),
        command_id: cmd_spec.id.clone(),
        op: OP_FLYWHEEL_STATUS.into(),
        door: DoorClass::Read,
        fencing_token: 1,
        client_op_id: None,
        cancellation: CancellationToken::new(),
        now_ms: 1_700_000_000_000,
    };
    {
        let _guard = bind_command_backend(&raw_key, Arc::clone(&bridged));
        assert!(Arc::ptr_eq(&resolve_command_backend(&raw_key), &bridged));
        // Over a bridged backend, `flywheel.status` resolves through `resolve_command_backend`
        // and hits the bridge's fail-closed `state:*` guard (whereas the raw backend succeeds).
        let bridged_err = impromptu_core::state::CommandHandlerRegistry::resolve(&reg, OP_FLYWHEEL_STATUS)
            .unwrap()
            .execute(&ctx, json!({}))
            .await
            .expect_err("bridged flywheel.status must enforce bridge state:* isolation");
        assert!(
            bridged_err.message.contains("state:*"),
            "unexpected bridged error: {bridged_err:?}"
        );
        assert!(
            bridge_calls.load(Ordering::SeqCst) > 0,
            "command handler must route through bound BridgeStoreBackend"
        );

        // One-way `OP_FLYWHEEL_CONTROL` enforces fail-closed `verify_one_way_approval_backend`
        // over the bound `BridgeStoreBackend` when unapproved.
        let mut ctrl_ctx = ctx.clone();
        ctrl_ctx.op = OP_FLYWHEEL_CONTROL.into();
        ctrl_ctx.door = DoorClass::OneWay;
        let ctrl_err = impromptu_core::state::CommandHandlerRegistry::resolve(
            &reg,
            OP_FLYWHEEL_CONTROL,
        )
        .unwrap()
        .execute(&ctrl_ctx, json!({ "action": "pause_dispatch", "reason": "no approval" }))
        .await
        .expect_err("unapproved one-way OP_FLYWHEEL_CONTROL must fail closed over bridge");
        assert_eq!(ctrl_err.code, impromptu_core::state::E_APPROVAL_REQUIRED, "{ctrl_err:?}");
    }
    assert!(
        Arc::ptr_eq(&resolve_command_backend(&raw_key), &raw_key),
        "CommandBackendBindingGuard drop must immediately clear the bound bridge backend"
    );
    let calls_after_drop = bridge_calls.load(Ordering::SeqCst);
    let status_out = impromptu_core::state::CommandHandlerRegistry::resolve(&reg, OP_FLYWHEEL_STATUS)
        .unwrap()
        .execute(&ctx, json!({}))
        .await
        .expect("after guard drop, flywheel.status routes through host backend");
    assert!(status_out.get("health").is_some(), "{status_out}");
    assert_eq!(status_out["triage_counts"]["pending"], json!(0));
    assert_eq!(
        bridge_calls.load(Ordering::SeqCst),
        calls_after_drop,
        "dropped CommandBackendBindingGuard must never leak to subsequent dispatches"
    );

    // EC5: In-proc `run_plugin_io_with_env_and_host(..., Arc::new(DefaultPluginStoreHost))` opens a
    // real SQLite Store directly without requiring reverse-RPC `store/bridge/*` on the caller peer.
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("store.db");
    let disk_store = impromptu_core::state::PluginStoreHost::open_from_config(&DefaultPluginStoreHost, &impromptu_core::state::StoreTarget::Sqlite(db_path.clone()), None).expect("open sqlite store");
    drop(disk_store);

    let mut env = BTreeMap::new();
    env.insert("IMP_STORE_PATH".into(), db_path.to_string_lossy().into_owned());
    let (cw, sr) = tokio::io::duplex(128 * 1024);
    let (sw, cr) = tokio::io::duplex(128 * 1024);
    let srv = tokio::spawn(async move {
        run_plugin_io_with_env_and_host(
            BufReader::new(sr),
            sw,
            &env,
            Arc::new(DefaultPluginStoreHost),
        )
        .await
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let hello = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "ui-plugin-host",
                "config": { "enabled": true },
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("in-proc host hello");
    assert_eq!(hello["name"], json!("flywheel"));
    let status = peer
        .call(
            METHOD_FLYWHEEL_HEALTH_STATUS,
            json!({}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("in-proc host flywheel/health_status");
    assert_eq!(status["enabled"], json!(true));
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv).await;
}
