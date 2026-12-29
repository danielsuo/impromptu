//! End-to-end A2 reverse-RPC [`BridgeStoreBackend`], fail-closed [`SwarmStoreHost`], explicit
//! [`SwarmHookRegistrar`], and least-privilege `plugin.toml` contract tests for the Store-free
//! `impromptu_swarm` package (`specs/packages.md` W5.1).

#![cfg(feature = "store")]

mod support;

use impromptu_core::plugin::{
    HelloParams, HostContext, ToolCallEnvelope, ToolCallResult, CORE_PLUGIN_RPC_VERSION,
    METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::state::{
    Caller, StoreBackendExt, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE,
};
use impromptu_core::Context;
use impromptu_store::{EphemeralStore, MemoryBackend, Store};
use impromptu_swarm::store_util::build_oop_store_plugin_with_host;
use impromptu_swarm::{
    attach_oop_swarm_domain_tools, register_swarm_schemas_on_store, Swarm, StoreWiringOpts,
    EVENT_CRON_TICK, EVENT_REVIEW_CHANGES_REQUESTED, EVENT_TASK_APPROVED, EVENT_TASK_UNBLOCKED,
    EVENT_WAKE_DISPATCH, SWARM_MUTABLE_TAG_PREFIXES, SWARM_NAME,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const CONSUMED: &[&str] = &[
    EVENT_STORE_COMMIT_BEFORE,
    EVENT_STORE_COMMIT_AFTER,
    EVENT_CRON_TICK,
    EVENT_TASK_UNBLOCKED,
    EVENT_TASK_APPROVED,
    EVENT_REVIEW_CHANGES_REQUESTED,
    EVENT_WAKE_DISPATCH,
];

async fn spawn_standalone_oop_swarm(
    host_reg: RpcRegistry,
    principal: &str,
) -> (RpcPeer, tokio::task::JoinHandle<()>) {
    let (host_io, plugin_io) = tokio::io::duplex(256 * 1024);
    let (plugin_r, plugin_w) = tokio::io::split(plugin_io);
    let (host_r, host_w) = tokio::io::split(host_io);

    let builder = build_oop_store_plugin_with_host(
        SWARM_NAME,
        "0.0.1-test",
        CONSUMED,
        Swarm::from_config_and_host,
    );
    let builder = attach_oop_swarm_domain_tools(builder);
    let srv = tokio::spawn(async move {
        let _ = builder.serve_io(plugin_r, plugin_w).await;
    });
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(host_r), host_w, host_reg);
    let hello = HelloParams {
        rpc_version: CORE_PLUGIN_RPC_VERSION,
        agent_id: "test".into(),
        runtime_id: 1,
        granted: vec![
            "events.blocking".into(),
            "events.emit".into(),
            "tools".into(),
            "tables".into(),
            "graph.read".into(),
            "graph.write".into(),
        ],
        host: HostContext { principal: Some(principal.to_string()), ..Default::default() },
        ..Default::default()
    };
    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(hello).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("plugin/hello must succeed without touching any store");
    (peer, srv)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_oop_swarm_domain_tools_round_trip_over_a2_reverse_rpc_bridge() {
    let store = EphemeralStore::memory().store().clone();
    support::configure_swarm_store(&store);

    let mut host_reg = RpcRegistry::new();
    impromptu_store::register_store_bridge_rpcs(&mut host_reg, store.clone(), "swarm")
        .expect("register host A2 store/* reverse-RPC bridge");

    let (peer, srv) = spawn_standalone_oop_swarm(host_reg, "agent:swarm").await;

    // 1. tools/list succeeds with all Swarm domain tools and zero direct store access.
    let listed: Value = peer
        .call(METHOD_TOOLS_LIST, json!({}), Some(Duration::from_secs(5)), None)
        .await
        .expect("tools/list");
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names.len(), 15, "expected all 15 Swarm domain tools, got {names:?}");
    assert!(names.contains(&"store_reply"), "missing store_reply in {names:?}");
    assert!(names.contains(&"store_conversation"), "missing store_conversation in {names:?}");
    assert!(names.contains(&"set_waiting_on"), "missing set_waiting_on in {names:?}");

    // 2. Write round-trip: root message + `store_reply` strictly over A2 `BridgeStoreBackend`.
    let root = store
        .node_put(
            &Caller::new("human:alice"),
            impromptu_core::state::NodePutReq {
                body: json!({ "text": "root thread" }),
                tags: vec!["kind:message".into(), "channel:general".into()],
                ..Default::default()
            },
        )
        .expect("seed root message");
    let reply_call = ToolCallEnvelope {
        name: "store_reply".into(),
        args: json!({
            "thread_id": root.id,
            "body": "hello over A2 BridgeStoreBackend!",
        }),
        trusted: BTreeMap::new(),
        turn: 1,
    };
    let reply_raw: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(reply_call).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("reply over A2 reverse-RPC bridge");
    let reply_res: ToolCallResult = serde_json::from_value(reply_raw).unwrap();
    let reply_json: Value = serde_json::from_str(reply_res.text.as_deref().unwrap()).unwrap();
    let msg_id = reply_json["message"]["id"].as_str().expect("created message id").to_string();

    let stored = store
        .node_get(&msg_id)
        .expect("node_get")
        .expect("message committed into host store");
    assert_eq!(stored.body["body"], "hello over A2 BridgeStoreBackend!");
    assert_eq!(stored.owner, "agent:swarm");

    // 3. Privileged mutable tag write (`set_waiting_on`) + read (`store_conversation`) over bridge.
    let wait_call = ToolCallEnvelope {
        name: "set_waiting_on".into(),
        args: json!({
            "node_id": msg_id,
            "add": ["external:ci"],
        }),
        trusted: BTreeMap::new(),
        turn: 2,
    };
    let _: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(wait_call).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("set_waiting_on over A2 bridge");
    let updated = store.node_get(&msg_id).unwrap().unwrap();
    assert!(updated.tags.iter().any(|t| t == "waiting:external:ci"), "tags={:?}", updated.tags);

    let list_call = ToolCallEnvelope {
        name: "store_conversation".into(),
        args: json!({ "thread_id": root.id }),
        trusted: BTreeMap::new(),
        turn: 3,
    };
    let list_raw: Value = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(list_call).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("store_conversation over A2 bridge");
    let list_res: ToolCallResult = serde_json::from_value(list_raw).unwrap();
    let list_json: Value = serde_json::from_str(list_res.text.as_deref().unwrap()).unwrap();
    let list_text = list_json.to_string();
    assert!(list_text.contains(&root.id) && list_text.contains(&msg_id), "resp={list_text}");

    // 4. Bridge-only router rejects unknown foreign store alias fail-closed.
    let foreign_call = ToolCallEnvelope {
        name: "store_conversation".into(),
        args: json!({ "store": "foreign", "node_id": root.id }),
        trusted: BTreeMap::new(),
        turn: 4,
    };
    let foreign_err = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(foreign_call).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("unknown foreign alias on bridge-only router must fail closed");
    assert!(
        foreign_err.message.contains("permission denied"),
        "expected permission denied, got: {}",
        foreign_err.message
    );

    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_oop_swarm_fails_closed_without_host_store_bridge() {
    // Host exposes zero `store/*` reverse-RPC methods -> tool calls must fail closed without any
    // silent fallback to ambient environment variables, sockets, or local SQLite files.
    let (peer, srv) = spawn_standalone_oop_swarm(RpcRegistry::new(), "agent:worker1").await;
    let call = ToolCallEnvelope {
        name: "store_reply".into(),
        args: json!({ "thread_id": "msg-missing", "body": "must fail closed" }),
        trusted: BTreeMap::new(),
        turn: 1,
    };
    let err = peer
        .call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(call).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("missing host store/* bridge must fail closed");
    assert!(!err.message.is_empty());
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[test]
fn wire_store_lifecycle_and_explicit_hook_registrar_fail_closed_without_host_or_hooks() {
    // 1. wire_store_agent_lifecycle rejects missing SwarmStoreHost in production fail-closed.
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "[store]\npath = \":memory:\"\n").unwrap();
    let mut ctx = Context::new();
    let err = match impromptu_swarm::wire_store_agent_lifecycle(
        &mut ctx,
        StoreWiringOpts { cfg_path: Some(&cfg), ..Default::default() },
    ) {
        Ok(_) => panic!("missing SwarmStoreHost must fail closed"),
        Err(e) => e,
    };
    assert!(err.contains("permission denied"), "unexpected error: {err}");

    // 2. Explicit SwarmHookRegistrar installs mutable prefixes & schemas on hooked stores and
    // never silently claims success on unhooked stores.
    let hooked = EphemeralStore::memory().store().clone();
    assert!(support::apply_swarm_mutable_tag_prefixes(&hooked).unwrap());
    let prefixes = (&hooked as &dyn impromptu_core::state::StoreBackend).mutable_tag_prefixes();
    for want in SWARM_MUTABLE_TAG_PREFIXES {
        assert!(prefixes.iter().any(|p| p == want), "missing prefix {want} in {prefixes:?}");
    }
    register_swarm_schemas_on_store(&support::HookedTestStore(&hooked))
        .expect("hooked store accepts swarm schemas");

    let unhooked = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    assert!(!support::apply_swarm_mutable_tag_prefixes(&unhooked).unwrap());
    assert!(
        register_swarm_schemas_on_store(&support::HookedTestStore(&unhooked)).is_err(),
        "unhooked store must not silently succeed on register_swarm_schemas_on_store"
    );
    // Verify Caller-scoped backend writes still pass through hooked StoreBackend cleanly.
    let _ = (&hooked as &dyn impromptu_core::state::StoreBackend)
        .emit_event(&Caller::new("worker1"), "swarm.test", "agent:worker1", Some(json!({"ok": true})))
        .expect("emit_event via &dyn StoreBackend");
}

#[test]
fn swarm_plugin_manifest_enforces_least_privilege_capabilities() {
    let raw = include_str!("../plugin.toml");
    let parsed: toml::Value = toml::from_str(raw).expect("valid plugin.toml");
    assert_eq!(parsed.get("scope").and_then(toml::Value::as_str), Some("store"));
    let reqs: Vec<&str> = parsed["requires"]
        .as_array()
        .expect("requires array")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert_eq!(reqs, vec!["store"]);
    let caps = parsed
        .get("capabilities")
        .and_then(toml::Value::as_table)
        .expect("[capabilities] table");
    let allow: Vec<&str> = caps["allow"]
        .as_array()
        .expect("capabilities.allow")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert!(allow.contains(&"graph.read") && allow.contains(&"graph.write") && allow.contains(&"tools"));
    assert!(!allow.contains(&"*"), "wildcard capability forbidden: {allow:?}");
    let read_tables: Vec<&str> = caps["read_tables"]
        .as_array()
        .expect("capabilities.read_tables")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert!(!read_tables.contains(&"*"), "wildcard read_tables forbidden: {read_tables:?}");
    for key in ["reads", "writes", "write_tables"] {
        let vals = caps
            .get(key)
            .and_then(toml::Value::as_array)
            .map(|a| a.iter().filter_map(toml::Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        assert!(!vals.contains(&"*"), "wildcard {key}=[\"*\"] forbidden: {vals:?}");
        assert!(vals.is_empty(), "expected empty {key}, got {vals:?}");
    }
}
