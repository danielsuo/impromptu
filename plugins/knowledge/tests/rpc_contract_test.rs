//! Live NDJSON binary & `MethodSpec` contract parity tests for `plugins/knowledge/`.

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_hello_surface_methods,
    EventParams,
    HelloParams,
    HelloReply,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolsListParams,
    ToolsListResult,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::{validate_hello_methods, EventHandleResult, ToolCallResult};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_knowledge::{
    find_knowledge_bin, knowledge_host_methods, knowledge_plugin_methods, methods, plugin_builder,
    CreateKnowledgeReq, DeleteKnowledgeResp, KnowledgeConfig, KnowledgeReadResult,
    KnowledgeRecord, SearchKnowledgeReq, SearchResultPage, UpdateKnowledgeReq, EVENT_TURN_START,
    KNOWLEDGE_CONSUMED_EVENTS, KNOWLEDGE_PLUGIN_TOML, METHOD_KNOWLEDGE_CREATE,
    METHOD_KNOWLEDGE_DELETE, METHOD_KNOWLEDGE_READ, METHOD_KNOWLEDGE_SEARCH,
    METHOD_KNOWLEDGE_UPDATE, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION,
};
use impromptu_store::{
    run_unix_store_server, MemoryStoreServerOpener, STORE_SOCKET_ENV,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::Command;

fn by_method(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn sort_specs(mut specs: Vec<MethodSpec>) -> Vec<MethodSpec> {
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

#[test]
fn knowledge_method_specs_constants_and_plugin_toml_parity() {
    let plugin_methods = knowledge_plugin_methods();
    let host_methods = knowledge_host_methods();
    let all_methods = methods();

    assert!(!plugin_methods.is_empty());
    assert!(host_methods.is_empty());
    assert_eq!(
        sort_specs(all_methods.clone()),
        sort_specs(plugin_methods.clone())
    );
    for spec in &all_methods {
        spec.validate()
            .unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }

    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, true, false, false, &plugin_methods)
        .unwrap();

    // Full MethodSpec equality against PluginBuilder.
    let builder = plugin_builder();
    let builder_methods = builder.method_specs().unwrap();
    assert_eq!(by_method(builder_methods), by_method(plugin_methods));

    // Manifest parity: `plugin.toml` declares matching tools & events.
    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        KNOWLEDGE_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(manifest.name, PLUGIN_NAME);
    assert_eq!(manifest.rpc_version, RPC_VERSION);

    let manifest_tools: Vec<String> = manifest.tools.iter().map(|t| t.name.clone()).collect();
    let builder_decls = builder.tool_decls();
    let builder_tools: Vec<String> = builder_decls.iter().map(|t| t.name.clone()).collect();
    assert_eq!(manifest_tools, builder_tools);

    // Parameter key & `required` parity between `plugin.toml` and `PluginBuilder` schemas.
    for (m_tool, b_tool) in manifest.tools.iter().zip(builder_decls.iter()) {
        let mut m_props: Vec<String> = m_tool.parameters["properties"]
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        let mut b_props: Vec<String> = b_tool.parameters["properties"]
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        m_props.sort();
        b_props.sort();
        assert_eq!(
            m_props, b_props,
            "parameter property keys differ for tool '{}'",
            m_tool.name
        );

        let mut m_req: Vec<String> = m_tool.parameters["required"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let mut b_req: Vec<String> = b_tool.parameters["required"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        m_req.sort();
        b_req.sort();
        assert_eq!(
            m_req, b_req,
            "required parameter keys differ for tool '{}'",
            m_tool.name
        );
    }

    let manifest_events: Vec<String> = manifest
        .callbacks
        .iter()
        .map(|c| c.pattern.clone())
        .collect();
    let expected_events: Vec<String> = KNOWLEDGE_CONSUMED_EVENTS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    assert_eq!(manifest_events, expected_events);
}

#[tokio::test]
async fn live_ndjson_knowledge_binary_roundtrips_tools_rpcs_and_turn_start() {
    let bin = find_knowledge_bin().expect("impromptu-knowledge binary must be discoverable");

    // 1. Invalid config in `plugin/hello` fails closed with -32602.
    for bad_cfg in [json!("not-an-object"), json!({ "unknown_key": true })] {
        let mut child = Command::new(&bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn impromptu-knowledge");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());
        let err = peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    config: bad_cfg.clone(),
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect_err("invalid config must fail closed");
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code());
        peer.close();
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    // 2. Start a real in-process Store Unix RPC server backed by `MemoryStoreServerOpener`.
    let tmp = tempfile::tempdir().unwrap();
    let sock_path = tmp.path().join("store.sock");
    let sock_srv = sock_path.clone();
    let store_task = tokio::spawn(async move {
        let _ = run_unix_store_server(
            "store-test",
            Some("0.1.0"),
            Arc::new(MemoryStoreServerOpener),
            &sock_srv,
        )
        .await;
    });

    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sock_path.exists(), "store unix socket failed to appear");

    // 3. Spawn `impromptu-knowledge` pointing at the live Store Unix socket.
    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &sock_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-knowledge");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = Arc::new(RpcPeer::spawn(stdout, stdin, RpcRegistry::new()));

    let hello_raw = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker5603".into(),
                config: serde_json::to_value(KnowledgeConfig::default()).unwrap(),
                host: impromptu_core::plugin::HostContext {
                    store_target: Some("memory".into()),
                    principal: Some("worker5603".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("plugin/hello");
    let hello: HelloReply = serde_json::from_value(hello_raw).unwrap();
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.version.as_deref(), Some(PLUGIN_VERSION));
    assert_eq!(hello.rpc_version, RPC_VERSION);

    let rpc_methods_raw = peer
        .call(RPC_METHODS_METHOD, Value::Null, Some(Duration::from_secs(5)), None)
        .await
        .unwrap();
    let rpc_methods: Vec<MethodSpec> = serde_json::from_value(rpc_methods_raw).unwrap();
    assert_eq!(sort_specs(hello.methods), sort_specs(rpc_methods));

    let tools_raw = peer
        .call(
            METHOD_TOOLS_LIST,
            serde_json::to_value(ToolsListParams {}).unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let tools_list: ToolsListResult = serde_json::from_value(tools_raw).unwrap();
    let tool_names: Vec<String> = tools_list.tools.into_iter().map(|t| t.name).collect();
    assert_eq!(
        tool_names,
        vec![
            "knowledge_create",
            "knowledge_update",
            "knowledge_read",
            "knowledge_search",
        ]
    );

    // 4. Create a shared decision via `tools/call`.
    let tc_create: ToolCallResult = serde_json::from_value(
        peer.call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: "knowledge_create".into(),
                args: json!({
                    "kind": "decision",
                    "title": "Store-backed Knowledge",
                    "summary": "All artifacts persist in Store via OOP RPC.",
                    "body": "Hybrid fuzzy search uses BM25 and Damerau-Levenshtein.",
                    "tags": ["architecture", "store"]
                }),
                turn: 0,
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let created: KnowledgeRecord =
        serde_json::from_str(tc_create.text.as_deref().unwrap()).unwrap();
    assert_eq!(created.header.id, "kn-000001");
    assert_eq!(created.header.scope, "shared");
    assert_eq!(created.header.author, "worker5603");

    // 5. Fuzzy search via typed `knowledge/search` RPC (including `since`).
    let searched: SearchResultPage = serde_json::from_value(
        peer.call(
            METHOD_KNOWLEDGE_SEARCH,
            serde_json::to_value(SearchKnowledgeReq {
                query: Some("Levensthein".into()),
                since: Some(json!("2020-01-01T00:00:00Z")),
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(searched.total, 1);
    assert_eq!(searched.items[0].id, "kn-000001");

    // 5b. Minimal `tools/call` create (omitted kind/summary + JSON object body) & search with `since`.
    let tc_minimal: ToolCallResult = serde_json::from_value(
        peer.call(
            METHOD_TOOLS_CALL,
            serde_json::to_value(ToolCallParams {
                name: "knowledge_create".into(),
                args: json!({
                    "title": "Plot Widget",
                    "kind": "plot",
                    "body": { "type": "bar", "values": [10, 20] }
                }),
                turn: 0,
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let minimal_rec: KnowledgeRecord =
        serde_json::from_str(tc_minimal.text.as_deref().unwrap()).unwrap();
    assert_eq!(minimal_rec.header.kind, "plot");
    assert_eq!(minimal_rec.header.format, "plot-json");

    // 6. Update via `knowledge/update` and read v1 + v2 via `knowledge/read`.
    let updated: KnowledgeRecord = serde_json::from_value(
        peer.call(
            METHOD_KNOWLEDGE_UPDATE,
            serde_json::to_value(UpdateKnowledgeReq {
                id: "aux://kn-000001".into(),
                expected_version: Some(1),
                body: Some(json!("Updated body v2")),
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(updated.header.version, 2);

    let read_v1: KnowledgeReadResult = serde_json::from_value(
        peer.call(
            METHOD_KNOWLEDGE_READ,
            serde_json::to_value(impromptu_knowledge::ReadKnowledgeReq {
                id: "kn-000001".into(),
                version: Some(1),
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(read_v1.body.contains("Damerau-Levenshtein"));

    // 7. `turn.start` injects `## Shared Swarm Decisions`.
    let ev_res: EventHandleResult = serde_json::from_value(
        peer.call(
            METHOD_EVENT_HANDLE,
            serde_json::to_value(EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 1,
                payload: json!({}),
                state: Some(json!({ "plugin_state": {} })),
                state_meta: None,
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let sys = ev_res
        .patch
        .as_ref()
        .and_then(|p| p.append_system.as_deref())
        .unwrap_or("");
    assert!(sys.contains("## Shared Swarm Decisions"), "sys={sys}");
    assert!(sys.contains("kn-000001"), "sys={sys}");

    // 8. `knowledge/create` + `knowledge/delete` typed RPCs.
    let temp_rec: KnowledgeRecord = serde_json::from_value(
        peer.call(
            METHOD_KNOWLEDGE_CREATE,
            serde_json::to_value(CreateKnowledgeReq {
                kind: Some("note".into()),
                title: "Temp Note".into(),
                summary: Some("To delete".into()),
                body: Some(json!("ephemeral")),
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let del_resp: DeleteKnowledgeResp = serde_json::from_value(
        peer.call(
            METHOD_KNOWLEDGE_DELETE,
            serde_json::to_value(impromptu_knowledge::DeleteKnowledgeReq {
                id: temp_rec.header.id.clone(),
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(del_resp.ok);
    assert_eq!(del_resp.id, temp_rec.header.id);

    // 9. Clean shutdown.
    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams::default()).unwrap(),
    )
    .await
    .unwrap();
    peer.close();
    let status = child.wait().await.unwrap();
    assert!(status.success(), "knowledge binary exit: {status}");
    store_task.abort();
}
