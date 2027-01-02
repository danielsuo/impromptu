//! Live NDJSON binary & `MethodSpec` contract parity tests for `packages/knowledge/`.

use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    validate_core_hello_methods,
    validate_hello_surface_methods,
    EventHandleResult,
    EventParams,
    HelloParams,
    HelloReply,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolCallResult,
    ToolsListParams,
    ToolsListResult,
    METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_knowledge::{
    find_knowledge_bin, knowledge_host_methods, knowledge_plugin_methods, methods, plugin_builder,
    CreateKnowledgeReq, DeleteKnowledgeResp, KnowledgeConfig, KnowledgeReadResult,
    KnowledgeRecord, MemoryStatePatch, SearchKnowledgeReq, SearchResultPage, UpdateKnowledgeReq,
    EVENT_TURN_START,
    KNOWLEDGE_CONSUMED_EVENTS, KNOWLEDGE_PLUGIN_TOML, METHOD_KNOWLEDGE_CREATE,
    METHOD_KNOWLEDGE_DELETE, METHOD_KNOWLEDGE_READ, METHOD_KNOWLEDGE_SEARCH,
    METHOD_KNOWLEDGE_UPDATE, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION,
};
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_store::{in_memory_store, register_store_bridge_rpcs};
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

    validate_core_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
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
    assert_eq!(
        manifest.allowed.as_strings(),
        vec![
            "tools".to_string(),
            "events.blocking".to_string(),
            "graph.read".to_string(),
            "graph.write".to_string(),
        ],
        "knowledge manifest must stay strictly least-privilege (no tables/blob/sqlite/fs/events.emit)"
    );
    assert!(manifest.tables.is_empty(), "knowledge owns zero relational tables");
    assert!(manifest.emit_allow.is_empty(), "knowledge emits zero Store events");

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

    // 2. Build a real host-side reverse-RPC Store bridge registry (`store/*`) backed by an
    //    in-memory Store (zero `IMP_STORE_SOCKET`, zero `impromptu_store` in the child binary).
    let store = in_memory_store();
    let mut host_reg = RpcRegistry::new();
    register_store_bridge_rpcs(&mut host_reg, store.clone(), PLUGIN_NAME).unwrap();

    // 3. Spawn standalone `impromptu-knowledge` talking strictly over reverse-RPC `store/*`.
    let mut child = Command::new(&bin)
        .env_remove("IMP_STORE_SOCKET")
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-knowledge");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = Arc::new(RpcPeer::spawn(stdout, stdin, host_reg));

    let hello_raw = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker5603".into(),
                granted: vec![
                    "tools".into(),
                    "events.blocking".into(),
                    "graph.read".into(),
                    "graph.write".into(),
                ],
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
    let ev_patch = ev_res
        .patch
        .map(|p| serde_json::from_value::<MemoryStatePatch>(p).unwrap());
    let sys = ev_patch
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
    assert_eq!(
        store.node_get("kn-000001").unwrap().unwrap().owner,
        "agent:plugin.knowledge"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn knowledge_turn_store_scope_contract_matrix_and_token_isolation() {
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::plugin::HostContext;
    use impromptu_core::rpc::RpcError;
    use impromptu_knowledge::run_plugin_io_with_env_and_host;
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::rpc_server::STORE_AUTH_SCOPE_ENV;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::{
        mint_store_auth_token, run_io_store_server_with_env, Caller, MemoryBackend, OpenedStore,
        RpcStoreBackend, Store, StoreBackend, StoreOpenParams, StoreServerOpener,
        STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
    };
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    type SeenTokens = Arc<Mutex<Vec<Option<String>>>>;
    type SeenReadOnly = Arc<Mutex<Vec<bool>>>;

    struct SharedMem {
        backend: Arc<dyn StoreBackend>,
        seen_ro: SeenReadOnly,
        reject_ro: bool,
    }
    impl StoreServerOpener for SharedMem {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            self.seen_ro.lock().unwrap().push(params.read_only);
            if self.reject_ro && params.read_only {
                return Err(RpcError::new(
                    impromptu_core::rpc::RpcErrorCode::InvalidParams,
                    "postgres store does not support read_only store/open mode (schema bootstrap requires write access)",
                ));
            }
            Ok(OpenedStore {
                backend: Arc::clone(&self.backend),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            })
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
        let opener: Arc<dyn StoreServerOpener> = Arc::new(SharedMem {
            backend,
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

    let tmp = tempfile::tempdir().unwrap();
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

    let p_rpc: Arc<dyn StoreBackend> = Arc::new(
        RpcStoreBackend::connect_unix_with_token(
            &p_sock,
            Some(p_tok.clone()),
            StoreOpenParams {
                target: "memory".into(),
                ..Default::default()
            },
        )
        .expect("connect personal rpc store"),
    );
    let hosted = impromptu_knowledge::Knowledge::with_caller(
        p_rpc,
        KnowledgeConfig::default(),
        Caller::from_external("agent:alice-personal").unwrap(),
    )
    .with_store_host(Arc::new(DefaultPluginStoreHost));
    let (c_in, p_in) = tokio::io::duplex(64 * 1024);
    let (p_out, c_out) = tokio::io::duplex(64 * 1024);
    let child_task =
        tokio::spawn(async move { hosted.plugin_builder().serve_io(p_in, p_out).await });
    let peer = RpcPeer::spawn(BufReader::new(c_out), c_in, RpcRegistry::new());
    peer.call(
        METHOD_PLUGIN_HELLO,
        serde_json::to_value(HelloParams {
            rpc_version: RPC_VERSION,
            agent_id: "agent:alice-personal".into(),
            config: serde_json::to_value(KnowledgeConfig::default()).unwrap(),
            host: HostContext {
                store_target: Some("memory".into()),
                principal: Some("agent:alice-personal".into()),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap(),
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
    let create_args = json!({
        "title": "Team Spec",
        "kind": "doc",
        "body": "shared content",
        "turn_store": { "origin_alias": "personal", "allowed_write": ["personal"] }
    });
    let created = call_env(
        &peer,
        "knowledge_create",
        &create_args,
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a create with store: None");
    assert!(create_args.get("store").is_none());
    let team_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(p_store.head_seq().unwrap(), 0, "personal must stay untouched");
    let t_node = t_store.node_get(&team_id).unwrap().expect("node in team-a");
    assert_eq!(t_node.owner, "agent:alice--lead");
    assert!(t_node.body.get("store").is_none());
    assert_eq!(created["author"], "agent:alice--lead");

    // 2. Explicit store: Some("team-a") update & read succeed on team-a wake.
    call_env(
        &peer,
        "knowledge_update",
        &json!({ "id": team_id, "title": "Team Spec v2", "store": "team-a" }),
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a explicit update");
    let read_ok = call_env(
        &peer,
        "knowledge_read",
        &json!({ "id": team_id, "store": "team-a" }),
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a explicit read");
    assert_eq!(read_ok["title"], "Team Spec v2");

    // 3. Shared team-a wake: store: Some("personal") read & write both fail closed.
    for (tool, args) in [
        ("knowledge_create", json!({ "title": "Leak", "store": "personal" })),
        ("knowledge_update", json!({ "id": team_id, "title": "Leak", "store": "personal" })),
        ("knowledge_read", json!({ "id": team_id, "store": "personal" })),
        ("knowledge_search", json!({ "query": "secret", "store": "personal" })),
    ] {
        let err = call_env(
            &peer,
            tool,
            &args,
            make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
        )
        .await
        .expect_err("personal access must fail closed on team-a wake");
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
            let err = call_env(&peer, "knowledge_search", &json!({ "store": bad }), trusted)
                .await
                .expect_err("raw path/URI store must fail closed");
            assert!(err.contains("permission denied"), "{bad}: {err}");
            assert!(!err.contains("secret"), "{bad}: leaked password in {err}");
        }
    }

    // 5. mode = "ro" on team-a: reads succeed, all writes fail closed.
    let team_seq_before = t_store.head_seq().unwrap();
    t_ro.lock().unwrap().clear();
    let ro_trusted = make_trusted(team_scope.clone(), stores_map("ro", Some(&t_tok), true));
    call_env(&peer, "knowledge_read", &json!({ "id": team_id }), ro_trusted.clone())
        .await
        .expect("ro read");
    call_env(&peer, "knowledge_search", &json!({ "query": "Team" }), ro_trusted.clone())
        .await
        .expect("ro search");
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory ro reads pool with read_only");
    for (tool, args) in [
        ("knowledge_create", json!({ "title": "Nope" })),
        ("knowledge_update", json!({ "id": team_id, "title": "Nope" })),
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
    call_env(&peer, "knowledge_read", &json!({ "id": team_id, "store": "team-a" }), p_trusted.clone())
        .await
        .expect("personal -> team-a read");
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory cross-store read sets read_only");
    let err = call_env(
        &peer,
        "knowledge_create",
        &json!({ "title": "Cross", "store": "team-a" }),
        p_trusted.clone(),
    )
    .await
    .expect_err("personal -> team-a bare write must fail closed");
    assert!(err.contains("allowed_write"), "{err}");
    let p_created = call_env(&peer, "knowledge_create", &json!({ "title": "Mine" }), p_trusted)
        .await
        .expect("personal store: None create");
    let p_id = p_created["id"].as_str().unwrap();
    assert_eq!(p_store.node_get(p_id).unwrap().unwrap().owner, "agent:alice-personal");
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
        "knowledge_create",
        &json!({ "title": "Unauth" }),
        make_trusted(team_scope.clone(), stores_map("rw", None, true)),
    )
    .await
    .expect_err("unauthenticated team-a write must fail");
    {
        let recorded = t_seen.lock().unwrap().clone();
        assert_eq!(recorded, vec![None], "must send None, never personal token");
        assert!(!recorded.iter().any(|t| t.as_deref() == Some(p_tok.as_str())));
    }
    // Hosted plugin launched via `run_plugin_io_with_env_and_host` with ambient launch-env
    // credentials (`IMP_STORE_AUTH_TOKEN` and `IMP_STORE_ADMIN_TOKEN`, unset in `std::env`)
    // rejects socketless non-primary stores with `permission denied` *before* opening any store:
    //   (a) `team-a` without `socket` for both `Some(t_tok)` and `None` (even with `store_uid`
    //       or a nonexistent SQLite file that must remain uncreated),
    //   (b) `{"default": {"primary": false, ...}}` with no `turn_store` and no `store` arg
    //       (`target_alias == None` fallback to `DEFAULT_STORE_ALIAS`),
    //   (c) config-backed non-primary `[[stores]]` attachment (`Archive`, queried as `"archive"`).
    let cfg_primary_db = tmp.path().join("cfg_primary.db");
    let cfg_nonprimary_db = tmp.path().join("must_not_open_cfg.db");
    let att_cfg = tmp.path().join("ambient_att.toml");
    std::fs::write(
        &att_cfg,
        format!(
            "[[stores]]\nalias = \"personal\"\nprimary = true\npath = \"{}\"\n\n[[stores]]\nalias = \"Archive\"\nprimary = false\npath = \"{}\"\n",
            cfg_primary_db.display(),
            cfg_nonprimary_db.display()
        ),
    )
    .unwrap();
    let admin_hex: String = p_sec.iter().map(|b| format!("{b:02x}")).collect();
    for (idx, (env_key, env_val)) in [
        (STORE_AUTH_TOKEN_ENV, p_tok.as_str()),
        (STORE_ADMIN_TOKEN_ENV, admin_hex.as_str()),
    ]
    .into_iter()
    .enumerate()
    {
        let launch_env = BTreeMap::from([(env_key.to_string(), env_val.to_string())]);
        let (ac_in, ap_in) = tokio::io::duplex(64 * 1024);
        let (ap_out, ac_out) = tokio::io::duplex(64 * 1024);
        let env_task = tokio::spawn(async move {
            run_plugin_io_with_env_and_host(
                BufReader::new(ap_in),
                ap_out,
                &launch_env,
                Arc::new(DefaultPluginStoreHost),
            )
            .await
        });
        let env_peer = RpcPeer::spawn(BufReader::new(ac_out), ac_in, RpcRegistry::new());
        env_peer
            .call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: RPC_VERSION,
                    agent_id: "agent:alice-personal".into(),
                    config: serde_json::to_value(KnowledgeConfig::default()).unwrap(),
                    host: HostContext {
                        store_target: Some("memory".into()),
                        config_path: Some(att_cfg.clone()),
                        principal: Some("agent:alice-personal".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .unwrap(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("ambient-auth hosted hello");

        // (a) `team-a` without `socket` (both `Some(t_tok)` and `None`) + nonexistent SQLite path.
        for tok in [Some(t_tok.as_str()), None] {
            let err = call_env(
                &env_peer,
                "knowledge_search",
                &json!({}),
                make_trusted(team_scope.clone(), stores_map("rw", tok, false)),
            )
            .await
            .expect_err("non-primary without socket must fail closed under launch-env auth");
            assert!(err.contains("permission denied"), "{env_key} tok={tok:?}: {err}");
            assert!(!err.contains("store_uid mismatch"), "{env_key} opened pre-check: {err}");
        }
        let uncreated_team = tmp.path().join(format!("must_not_open_team_{idx}.db"));
        let mut sqlite_no_sock = stores_map("rw", None, false);
        sqlite_no_sock["team-a"]["path"] = json!(uncreated_team.to_string_lossy());
        let err = call_env(
            &env_peer,
            "knowledge_search",
            &json!({}),
            make_trusted(team_scope.clone(), sqlite_no_sock),
        )
        .await
        .expect_err("socketless sqlite team-a must fail closed before open");
        assert!(
            err.contains("permission denied") && err.contains("explicit unix socket"),
            "{env_key}: {err}"
        );
        assert!(!uncreated_team.exists(), "{env_key} created {uncreated_team:?} before denial");

        // (b) `target_alias == None` (no `turn_store`, no `store` arg) with non-primary `default`.
        let uncreated_def = tmp.path().join(format!("must_not_open_default_{idx}.db"));
        for def_path in ["memory".to_string(), uncreated_def.to_string_lossy().into_owned()] {
            let err = call_env(
                &env_peer,
                "knowledge_search",
                &json!({}),
                BTreeMap::from([(
                    "stores".to_string(),
                    json!({
                        "default": { "primary": false, "path": def_path, "mode": "rw" }
                    }),
                )]),
            )
            .await
            .expect_err("socketless non-primary default must fail closed when target_alias=None");
            assert!(
                err.contains("permission denied") && err.contains("explicit unix socket"),
                "{env_key} path={def_path}: {err}"
            );
        }
        assert!(!uncreated_def.exists(), "{env_key} created {uncreated_def:?} before denial");

        // (c) Config-backed non-primary `[[stores]] alias = "Archive"` (case-insensitive query).
        let err = call_env(
            &env_peer,
            "knowledge_search",
            &json!({ "store": "archive" }),
            BTreeMap::new(),
        )
        .await
        .expect_err("config-backed non-primary attachment must fail closed before open");
        assert!(
            err.contains("permission denied") && err.contains("explicit unix socket"),
            "{env_key}: {err}"
        );
        assert!(!cfg_nonprimary_db.exists(), "{env_key} created {cfg_nonprimary_db:?}");

        let _ = env_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
        env_peer.close();
        let _ = env_task.await;
    }

    // 8. Malformed turn_store fails closed (with password redaction); absent keeps single-store.
    for bad_scope in [
        json!("postgres://u:secret@h/db"),
        json!({}),
        json!({ "origin_alias": "postgres://u:secret@h/db" }),
        json!({ "origin_alias": "team-a", "allowed_read": "nope" }),
    ] {
        let err = call_env(
            &peer,
            "knowledge_search",
            &json!({}),
            BTreeMap::from([(TRUSTED_TURN_STORE.to_string(), bad_scope.clone())]),
        )
        .await
        .expect_err("malformed turn_store must fail closed");
        assert!(err.contains("permission denied"), "{bad_scope}: {err}");
        assert!(!err.contains("secret"), "{bad_scope}: leaked password in {err}");
    }
    call_env(&peer, "knowledge_read", &json!({ "id": p_id }), BTreeMap::new())
        .await
        .expect("absent turn_store keeps primary single-store behavior");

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
    let pg_rpc: Arc<dyn StoreBackend> = Arc::new(
        RpcStoreBackend::connect_unix_with_token(
            &pg_sock,
            Some(pg_tok.clone()),
            StoreOpenParams {
                target: pg_target.into(),
                ..Default::default()
            },
        )
        .expect("connect pg rpc store"),
    );
    let pg_hosted = impromptu_knowledge::Knowledge::with_caller(
        pg_rpc,
        KnowledgeConfig::default(),
        Caller::from_external("agent:lead").unwrap(),
    )
    .with_store_host(Arc::new(DefaultPluginStoreHost));
    let (pg_c_in, pg_p_in) = tokio::io::duplex(64 * 1024);
    let (pg_p_out, pg_c_out) = tokio::io::duplex(64 * 1024);
    let pg_child_task =
        tokio::spawn(async move { pg_hosted.plugin_builder().serve_io(pg_p_in, pg_p_out).await });
    let pg_peer = RpcPeer::spawn(BufReader::new(pg_c_out), pg_c_in, RpcRegistry::new());
    pg_peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "agent:lead".into(),
                config: serde_json::to_value(KnowledgeConfig::default()).unwrap(),
                host: HostContext {
                    store_target: Some(pg_target.into()),
                    config_path: Some(pg_cfg),
                    principal: Some("agent:lead".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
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
    let pg_created = call_env(
        &pg_peer,
        "knowledge_create",
        &json!({ "title": "PG Note" }),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&pg_scope).unwrap(),
        )]),
    )
    .await
    .expect("pg primary write without trusted.stores");
    let pg_id = pg_created["id"].as_str().unwrap();
    call_env(
        &pg_peer,
        "knowledge_read",
        &json!({ "id": pg_id }),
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
        "knowledge_read",
        &json!({ "id": pg_id }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect("pg team-a mode=ro read");
    let err = call_env(
        &peer,
        "knowledge_create",
        &json!({ "title": "PG Nope" }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect_err("pg team-a mode=ro write denied");
    assert!(err.contains("mode=ro"), "{err}");
    call_env(
        &peer,
        "knowledge_read",
        &json!({ "id": pg_id, "store": "team-a" }),
        make_trusted(personal_scope.clone(), pg_team_stores("rw")),
    )
    .await
    .expect("pg personal -> team-a mode=rw read");
    let err = call_env(
        &peer,
        "knowledge_create",
        &json!({ "title": "PG Cross", "store": "team-a" }),
        make_trusted(personal_scope, pg_team_stores("rw")),
    )
    .await
    .expect_err("pg personal -> team-a write denied");
    assert!(err.contains("allowed_write"), "{err}");
    assert_eq!(pg_ro.lock().unwrap().as_slice(), &[false]);
    assert_eq!(pg_store.head_seq().unwrap(), pg_seq_before);

    // SQLite file-path UDS reads still send read_only = true.
    let sq_db = tmp.path().join("team.db").to_string_lossy().into_owned();
    let sq_sock = tmp.path().join("sq.sock");
    let (_sq_seen, sq_ro, sq_srv) = spawn_armed(&sq_sock, t_sec, &sq_db, Arc::clone(&t_be), false);
    let mut sq_stores = stores_map("ro", Some(&t_tok), false);
    sq_stores["team-a"]["path"] = json!(sq_db);
    sq_stores["team-a"]["socket"] = json!(sq_sock.to_string_lossy());
    call_env(
        &peer,
        "knowledge_read",
        &json!({ "id": team_id }),
        make_trusted(team_scope, sq_stores),
    )
    .await
    .expect("sqlite team-a mode=ro read");
    assert_eq!(sq_ro.lock().unwrap().as_slice(), &[true], "sqlite ro read sets read_only");

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = pg_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    pg_peer.close();
    let _ = child_task.await;
    let _ = pg_child_task.await;
    p_srv.abort();
    t_srv.abort();
    pg_srv.abort();
    sq_srv.abort();
}

#[tokio::test]
async fn m1_3b_oop_knowledge_hydration_and_dream_consolidate_isolate_stores() {
    use impromptu_core::plugin::lifecycle::EventEnvelope;
    use impromptu_core::plugin::HostContext;
    use impromptu_core::rpc::RpcError;
    use impromptu_knowledge::{
        DreamConsolidateReq, DreamObservation, DreamObservationKind, Knowledge, KnowledgeEngine,
        EVENT_COMPACTION_DONE, METHOD_KNOWLEDGE_DREAM_CONSOLIDATE,
    };
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::{
        in_memory_store, mint_store_auth_token, run_io_store_server_with_env, Caller,
        MemoryBackend, OpenedStore, Store, StoreBackend, StoreOpenParams, StoreServerOpener,
        STORE_ADMIN_TOKEN_ENV, STORE_AUTH_SCOPE_ENV,
    };

    struct FixedOpener(Arc<dyn StoreBackend>);
    impl StoreServerOpener for FixedOpener {
        fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.0),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let personal = in_memory_store();
    let t_be: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let team_a = Store::from_backend(Arc::clone(&t_be));
    team_a.seed_owner("human:bob").unwrap();
    team_a
        .commit_as(
            &Caller::store(),
            &[],
            &[impromptu_store::CommitOp::TablePut {
                table: "store_members".into(),
                pk: impromptu_store::SqlVal::Text("human:alice".into()),
                values: BTreeMap::from([
                    ("principal".into(), impromptu_store::SqlVal::Text("human:alice".into())),
                    ("external_iss".into(), impromptu_store::SqlVal::Null),
                    ("external_sub".into(), impromptu_store::SqlVal::Null),
                    ("role".into(), impromptu_store::SqlVal::Text("member".into())),
                    ("status".into(), impromptu_store::SqlVal::Text("active".into())),
                    ("invited_by".into(), impromptu_store::SqlVal::Text("store".into())),
                    ("joined_at_ms".into(), impromptu_store::SqlVal::Int(1)),
                    ("updated_at_ms".into(), impromptu_store::SqlVal::Int(1)),
                ]),
                actor: "store".into(),
                silent: false,
            }],
        )
        .unwrap();
    let seed = |store: &Store, title: &str, kind: &str, tags: Vec<&str>| {
        KnowledgeEngine::with_caller(store.as_hooked_backend(), KnowledgeConfig::default(), Caller::new("human:bob"))
            .create(CreateKnowledgeReq {
                title: title.into(),
                kind: Some(kind.into()),
                scope: Some("shared".into()),
                tags: tags.into_iter().map(str::to_string).collect(),
                body: Some(json!(title)),
                ..Default::default()
            })
            .unwrap();
    };
    seed(&personal, "OOP_PERSONAL_DEC_CANARY", "decision", vec![]);
    seed(&personal, "OOP_PERSONAL_KB_CANARY", "doc", vec!["kb:index"]);
    seed(&team_a, "OOP_TEAM_DEC_PUBLIC", "decision", vec![]);
    seed(&team_a, "OOP_TEAM_KB_PUBLIC", "doc", vec!["kb:index"]);
    seed(&team_a, "OOP_TEAM_OWNER_CANARY", "decision", vec!["visibility:owner_only"]);

    let t_sock = tmp.path().join("team.sock");
    let t_sec = [0x42u8; 32];
    let t_tok = mint_store_auth_token(&t_sec, None, "human:alice").unwrap();
    let t_hex: String = t_sec.iter().map(|b| format!("{b:02x}")).collect();
    let t_env = BTreeMap::from([
        (STORE_ADMIN_TOKEN_ENV.to_string(), t_hex),
        ("IMP_STORE_TARGET".to_string(), "memory".to_string()),
        ("IMP_STORE_PATH".to_string(), String::new()),
        ("IMP_CONFIG_PATH".to_string(), String::new()),
        ("IMP_STORE_PLUGIN_ROOTS".to_string(), String::new()),
        (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
    ]);
    let t_listener = tokio::net::UnixListener::bind(&t_sock).unwrap();
    let t_opener: Arc<dyn StoreServerOpener> = Arc::new(FixedOpener(t_be));
    let t_srv = tokio::spawn(async move {
        while let Ok((stream, _)) = t_listener.accept().await {
            let (r, w) = tokio::io::split(stream);
            let (op, env) = (Arc::clone(&t_opener), t_env.clone());
            tokio::spawn(async move {
                let _ = run_io_store_server_with_env("store-team", Some("0.1.0"), op, &env, r, w).await;
            });
        }
    });

    let plugin = Knowledge::with_caller(
        personal.as_hooked_backend(),
        KnowledgeConfig {
            owners: vec!["human:alice".into()],
            ..Default::default()
        },
        Caller::new("human:alice"),
    )
    .with_store_host(Arc::new(DefaultPluginStoreHost));
    let (c_in, p_in) = tokio::io::duplex(64 * 1024);
    let (p_out, c_out) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(async move { plugin.plugin_builder().serve_io(p_in, p_out).await });
    let peer = RpcPeer::spawn(BufReader::new(c_out), c_in, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "human:alice".into(),
                host: HostContext { principal: Some("human:alice".into()), ..Default::default() },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    let team_trusted = BTreeMap::from([
        ("principal".into(), json!("human:alice")),
        (
            "stores".into(),
            json!({
                "personal": { "primary": true, "mode": "rw", "profile": "personal", "principal": "human:alice" },
                "team-a": { "path": "memory", "socket": t_sock.to_string_lossy(), "auth_token": t_tok, "primary": false, "mode": "rw", "profile": "shared", "principal": "human:alice" }
            }),
        ),
        (
            TRUSTED_TURN_STORE.into(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "team-a".into(),
                origin_profile: "shared".into(),
                origin_remote: true,
                acl_hash: "sec".into(),
                allowed_read: vec!["team-a".into()],
                allowed_write: vec!["team-a".into()],
                ..Default::default()
            })
            .unwrap(),
        ),
    ]);

    let ts_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventEnvelope::from_parts(
                &EventParams {
                    kind: EVENT_TURN_START.into(),
                    turn: 1,
                    payload: json!({}),
                    state: Some(json!({})),
                    ..Default::default()
                },
                team_trusted.clone(),
            ),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let sys = ts_res
        .patch
        .and_then(|p| serde_json::from_value::<MemoryStatePatch>(p).unwrap().append_system)
        .unwrap_or_default();
    assert!(sys.contains("OOP_TEAM_DEC_PUBLIC"), "got: {sys}");
    assert!(!sys.contains("OOP_PERSONAL_") && !sys.contains("OOP_TEAM_OWNER_CANARY"), "leaked: {sys}");

    let cd_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventEnvelope::from_parts(
                &EventParams {
                    kind: EVENT_COMPACTION_DONE.into(),
                    turn: 1,
                    payload: json!({"freed_tokens": 200}),
                    state: Some(json!({})),
                    ..Default::default()
                },
                team_trusted,
            ),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let cd_dump = json!(cd_res
        .patch
        .map(|p| serde_json::from_value::<MemoryStatePatch>(p).unwrap().append_messages)
        .unwrap_or_default())
    .to_string();
    assert!(cd_dump.contains("OOP_TEAM_KB_PUBLIC") && !cd_dump.contains("OOP_PERSONAL_"), "{cd_dump}");

    // Missing alias fails closed (never falls back to personal).
    let missing_trusted = BTreeMap::from([(
        TRUSTED_TURN_STORE.into(),
        serde_json::to_value(TurnStoreScope {
            origin_alias: "team-missing".into(),
            origin_profile: "shared".into(),
            allowed_read: vec!["team-missing".into()],
            ..Default::default()
        })
        .unwrap(),
    )]);
    assert!(peer
        .call_typed::<EventEnvelope, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventEnvelope::from_parts(
                &EventParams {
                    kind: EVENT_TURN_START.into(),
                    turn: 2,
                    payload: json!({}),
                    state: Some(json!({})),
                    ..Default::default()
                },
                missing_trusted,
            ),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .is_err());

    // Host-only primary knowledge/dream_consolidate rejects team-a-tagged observations.
    let seq_before = personal.head_seq().unwrap();
    let dream_err = peer
        .call(
            METHOD_KNOWLEDGE_DREAM_CONSOLIDATE,
            serde_json::to_value(DreamConsolidateReq {
                observations: vec![DreamObservation {
                    kind: Some(DreamObservationKind::TapeFriction),
                    session_id: "s1".into(),
                    fingerprint: "tape_tool_error_loop_x".into(),
                    title: "TEAM_DREAM_LEAK".into(),
                    summary: "TEAM_DREAM_LEAK".into(),
                    tags: vec!["tape-friction".into(), "store:team-a".into()],
                    ..Default::default()
                }],
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("team-a observation must not consolidate into personal");
    assert!(dream_err.message.contains("permission denied"), "{dream_err}");
    assert_eq!(personal.head_seq().unwrap(), seq_before);

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    drop(peer);
    let _ = srv.await;
    t_srv.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_oop_knowledge_bridge_security_and_cross_owner_matrix() {
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::plugin::HostContext;
    use impromptu_core::rpc::RpcError;
    use impromptu_core::state::{
        StoreBackendExt, TurnStoreScope, BRIDGE_STORE_METHODS, PERMISSION_DENIED_PREFIX,
        STORE_PRINCIPAL, TRUSTED_TURN_STORE,
    };
    use impromptu_knowledge::{
        dream_lesson_node_id, register_knowledge_graph_schemas, run_plugin_io_with_env,
        DreamConsolidateReport, DreamConsolidateReq, DreamObservation, DreamObservationKind,
        KnowledgeEngine, ReadKnowledgeReq, KB_INDEX_NODE_ID, METHOD_KNOWLEDGE_DREAM_CONSOLIDATE,
    };
    use impromptu_store::adapter::StoreAccessMode;
    use impromptu_store::tools::StoreRouter;
    use impromptu_store::{exec_store_bridge_rpc, Caller, CommitOp, ProtectedWrites, Store};

    fn bridge_registry_with_router(
        primary: Store,
        router: Option<Arc<StoreRouter>>,
    ) -> RpcRegistry {
        let mut reg = RpcRegistry::new();
        for method in BRIDGE_STORE_METHODS {
            let (p, r) = (primary.clone(), router.clone());
            reg.register_rpc(method, move |params: Value| {
                let (p, r) = (p.clone(), r.clone());
                async move {
                    tokio::task::spawn_blocking(move || {
                        let resolver =
                            r.as_deref().map(|sr| sr as &dyn impromptu_core::state::TurnStoreResolver);
                        exec_store_bridge_rpc(&p, PLUGIN_NAME, resolver, method, params)
                    })
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                }
            })
            .unwrap();
        }
        reg
    }

    fn spawn_bridged(
        env: BTreeMap<String, String>,
        reg: RpcRegistry,
    ) -> (RpcPeer, tokio::task::JoinHandle<()>) {
        let (c_in, p_in) = tokio::io::duplex(64 * 1024);
        let (p_out, c_out) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(async move {
            let _ = run_plugin_io_with_env(BufReader::new(p_in), p_out, &env).await;
        });
        (RpcPeer::spawn(BufReader::new(c_out), c_in, reg), task)
    }

    async fn call_tool(
        peer: &RpcPeer,
        name: &str,
        args: Value,
        trusted: BTreeMap<String, Value>,
    ) -> Result<Value, String> {
        let env = ToolCallEnvelope {
            name: name.into(),
            args,
            turn: 1,
            trusted,
        };
        let res: ToolCallResult = peer
            .call_typed(METHOD_TOOLS_CALL, &env, Some(Duration::from_secs(5)), None)
            .await
            .map_err(|e| e.message)?;
        Ok(serde_json::from_str(res.text.as_deref().unwrap_or("null")).unwrap_or(Value::Null))
    }

    // Install full graph schema validation + `ProtectedWrites` on primary & alias stores.
    let primary = in_memory_store();
    primary.register_graph_schemas(register_knowledge_graph_schemas).unwrap();
    primary.install_hook_plugin(&ProtectedWrites::default()).unwrap();

    // Seed cross-owner artifacts: one `human:alice`-owned doc, one `agent:lead`-owned candidate,
    // and one legacy `store`-owned `kn-kb-index`.
    let alice = Caller::from_external("human:alice").unwrap();
    let alice_eng = KnowledgeEngine::with_caller(
        primary.as_hooked_backend(),
        KnowledgeConfig::default(),
        alice.clone(),
    );
    let alice_doc = alice_eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Alice Architecture Spec".into(),
            summary: Some("v1 by alice".into()),
            body: Some(json!("initial body")),
            tags: vec!["arch".into()],
            ..Default::default()
        })
        .unwrap();
    let alice_id = alice_doc.header.id.clone();
    assert_eq!(primary.node_get(&alice_id).unwrap().unwrap().owner, "human:alice");

    let fp = "bridge_cross_owner_lesson";
    let dream_id = dream_lesson_node_id(fp);
    let lead_eng = KnowledgeEngine::with_caller(
        primary.as_hooked_backend(),
        KnowledgeConfig::default(),
        Caller::from_external("agent:lead").unwrap(),
    );
    lead_eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![DreamObservation {
                kind: Some(DreamObservationKind::TapeFriction),
                session_id: "sess-1".into(),
                fingerprint: fp.into(),
                title: "Cross-Owner Bridge Rule".into(),
                summary: "Session 1".into(),
                ..Default::default()
            }],
            rebuild_index: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(primary.node_get(&dream_id).unwrap().unwrap().owner, "agent:lead");

    primary
        .as_hooked_backend()
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(KB_INDEX_NODE_ID.into()),
                tags: vec![
                    "artifact".into(),
                    "kind:doc".into(),
                    "scope:board".into(),
                    "kb:index".into(),
                ],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "artifact_kind": "doc",
                    "format": "markdown",
                    "scope": "board",
                    "title": "Board Knowledge Index",
                    "summary": "Legacy store-owned index",
                    "artifact_version": 1,
                    "author": "store",
                    "tags": ["kb:index"],
                    "links": {},
                    "user_facing": false,
                    "created_ms": 1,
                    "updated_ms": 1,
                    "versions_meta": [],
                }),
            }],
        )
        .unwrap();
    assert_eq!(primary.node_get(KB_INDEX_NODE_ID).unwrap().unwrap().owner, STORE_PRINCIPAL);

    // Seed blob in primary (`file_action` + `blob_ref` node) for host vs. bridged `body_from_blob`.
    let blob_bytes = b"Blob-backed UTF-8 body";
    let blob_sha = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(blob_bytes))
    };
    let blob_path = format!("blobs/{blob_sha}");
    primary
        .as_hooked_backend()
        .file_action(
            &blob_path,
            impromptu_core::state::StoreFileAction::Write {
                data: blob_bytes.to_vec(),
                overwrite: true,
            },
        )
        .unwrap();
    primary
        .as_hooked_backend()
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(format!("blob:{blob_sha}")),
                tags: vec!["blob_ref".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "sha256": blob_sha,
                    "path": blob_path,
                    "mime_type": "text/markdown",
                    "size_bytes": blob_bytes.len() as i64,
                    "created_ms": 1,
                }),
            }],
        )
        .unwrap();
    let blob_rec = alice_eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Hosted Blob Doc".into(),
            body_from_blob: Some(blob_sha.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        alice_eng
            .read(ReadKnowledgeReq { id: blob_rec.header.id, ..Default::default() })
            .unwrap()
            .body,
        "Blob-backed UTF-8 body"
    );

    // Alias stores (`team-a` RW, `archive` RO) behind `TurnStoreResolver`.
    let team_a = in_memory_store();
    team_a.register_graph_schemas(register_knowledge_graph_schemas).unwrap();
    team_a.install_hook_plugin(&ProtectedWrites::default()).unwrap();
    let archive = in_memory_store();
    let archive_doc = KnowledgeEngine::with_caller(
        archive.as_hooked_backend(),
        KnowledgeConfig::default(),
        alice.clone(),
    )
    .create(CreateKnowledgeReq {
        title: "ARCHIVE_ONLY_DOC".into(),
        body: Some(json!("frozen")),
        ..Default::default()
    })
    .unwrap();
    let router = Arc::new(
        StoreRouter::new(primary.clone(), Caller::raw("agent:plugin.knowledge"))
            .with_store("team-a", team_a.clone(), Caller::raw("agent:plugin.knowledge"))
            .unwrap()
            .with_mode("team-a", StoreAccessMode::Rw)
            .with_store("archive", archive.clone(), Caller::raw("agent:plugin.knowledge"))
            .unwrap()
            .with_mode("archive", StoreAccessMode::Ro),
    );

    // 1. Live standalone `impromptu-knowledge` binary over real `exec_store_bridge_rpc`:
    //    - cross-owner update preserves `human:alice` owner (`OMITTED_ACTOR`)
    //    - dream consolidation promotes `agent:lead` candidate & updates `store` `kn-kb-index`
    //      while preserving both original owners
    //    - `body_from_blob` fails closed cleanly (no `blob.read` on bridge)
    //    - non-primary alias routing via `TurnStoreResolver` (`team-a` RW, `archive` RO)
    //    - delegated `trusted.caller` & mismatched `store_uid` fail closed.
    let bin = find_knowledge_bin().expect("impromptu-knowledge binary");
    let mut child = Command::new(&bin)
        .env_remove("IMP_STORE_SOCKET")
        .env_remove("IMP_STORE_TARGET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        bridge_registry_with_router(primary.clone(), Some(Arc::clone(&router))),
    );
    let (manifest, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        KNOWLEDGE_PLUGIN_TOML,
        Some(&PluginPolicyConfig { grant_manifest: true, ..Default::default() }),
    )
    .unwrap();
    peer.call_typed::<_, HelloReply>(
        METHOD_PLUGIN_HELLO,
        &HelloParams {
            rpc_version: RPC_VERSION,
            agent_id: "worker7367".into(),
            granted: manifest.allowed.as_strings(),
            config: serde_json::to_value(KnowledgeConfig::default()).unwrap(),
            host: HostContext {
                store_target: Some("memory".into()),
                principal: Some("agent:worker7367".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .expect("bridged hello");

    let upd = call_tool(
        &peer,
        "knowledge_update",
        json!({
            "id": alice_id,
            "expected_version": 1,
            "summary": "v2 over bridge",
            "body": "updated via OMITTED_ACTOR",
        }),
        BTreeMap::new(),
    )
    .await
    .expect("cross-owner bridged update must succeed via OMITTED_ACTOR");
    assert_eq!(upd["version"], 2);
    assert_eq!(
        primary.node_get(&alice_id).unwrap().unwrap().owner,
        "human:alice",
        "cross-owner update must preserve original human:alice owner"
    );

    let dream_rep: DreamConsolidateReport = peer
        .call_typed(
            METHOD_KNOWLEDGE_DREAM_CONSOLIDATE,
            &DreamConsolidateReq {
                observations: vec![DreamObservation {
                    kind: Some(DreamObservationKind::TapeFriction),
                    session_id: "sess-2".into(),
                    fingerprint: fp.into(),
                    title: "Cross-Owner Bridge Rule".into(),
                    summary: "Session 2 promotes lesson".into(),
                    ..Default::default()
                }],
                rebuild_index: Some(true),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("cross-owner dream consolidate over bridge");
    assert_eq!(dream_rep.lessons_promoted, 1);
    assert_eq!(
        primary.node_get(&dream_id).unwrap().unwrap().owner,
        "agent:lead",
        "dream promotion must preserve original agent:lead owner"
    );
    assert_eq!(
        primary.node_get(KB_INDEX_NODE_ID).unwrap().unwrap().owner,
        STORE_PRINCIPAL,
        "kb:index rebuild must preserve legacy store owner"
    );

    let blob_err = call_tool(
        &peer,
        "knowledge_create",
        json!({ "title": "Bridged Blob", "body_from_blob": blob_sha }),
        BTreeMap::new(),
    )
    .await
    .expect_err("body_from_blob over bridge must fail closed");
    assert!(
        blob_err.contains("store/file_action") && blob_err.contains("not supported"),
        "unexpected blob error: {blob_err}"
    );

    // Delegated `trusted.caller` and foreign/`human:*`/`store` `trusted.principal` rejected when
    // bridged, while matching session agent `trusted.principal` is permitted; cross-owner bridged
    // `knowledge/delete` of `human:alice`'s record is denied by `ProtectedWrites`.
    call_tool(
        &peer,
        "knowledge_search",
        json!({}),
        BTreeMap::from([("principal".into(), json!("agent:worker7367"))]),
    )
    .await
    .expect("matching session agent trusted.principal must succeed when bridged");
    for (field, bad_principal) in [
        ("caller", "agent:impersonated"),
        ("principal", "agent:other"),
        ("principal", "human:alice"),
        ("principal", "store"),
    ] {
        let deleg_err = call_tool(
            &peer,
            "knowledge_search",
            json!({}),
            BTreeMap::from([(field.into(), json!(bad_principal))]),
        )
        .await
        .expect_err("delegated/foreign caller or principal must fail closed when bridged");
        assert!(
            deleg_err.contains(PERMISSION_DENIED_PREFIX),
            "{field}={bad_principal}: {deleg_err}"
        );
    }
    let del_alice_err = peer
        .call(
            METHOD_KNOWLEDGE_DELETE,
            serde_json::to_value(impromptu_knowledge::DeleteKnowledgeReq {
                id: alice_id.clone(),
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("bridged delete of human:alice doc must be denied by ProtectedWrites");
    assert!(
        !primary.node_get(&alice_id).unwrap().unwrap().deleted,
        "alice doc must stay live after denied delete ({del_alice_err})"
    );

    // Non-primary alias routing via `TurnStoreResolver`: `team-a` RW + `archive` RO.
    let team_trusted = BTreeMap::from([
        (
            TRUSTED_TURN_STORE.into(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "team-a".into(),
                origin_profile: "shared".into(),
                allowed_read: vec!["team-a".into(), "archive".into()],
                allowed_write: vec!["team-a".into()],
                ..Default::default()
            })
            .unwrap(),
        ),
        (
            "stores".into(),
            json!({
                "default": { "primary": true, "mode": "rw" },
                "team-a": { "primary": false, "mode": "rw", "profile": "shared" },
                "archive": { "primary": false, "mode": "ro", "profile": "shared" },
            }),
        ),
    ]);
    let primary_seq = primary.head_seq().unwrap();
    let team_created = call_tool(
        &peer,
        "knowledge_create",
        json!({ "title": "TEAM_BRIDGE_DOC", "body": "isolated" }),
        team_trusted.clone(),
    )
    .await
    .expect("bridged team-a write");
    let team_doc_id = team_created["id"].as_str().unwrap();
    assert_eq!(primary.head_seq().unwrap(), primary_seq, "primary must remain untouched");
    assert_eq!(
        team_a.node_get(team_doc_id).unwrap().unwrap().owner,
        "agent:plugin.knowledge"
    );

    let arch_read = call_tool(
        &peer,
        "knowledge_read",
        json!({ "id": archive_doc.header.id, "store": "archive" }),
        team_trusted.clone(),
    )
    .await
    .expect("bridged cross-alias archive read");
    assert_eq!(arch_read["title"], "ARCHIVE_ONLY_DOC");

    let arch_write_err = call_tool(
        &peer,
        "knowledge_create",
        json!({ "title": "NOPE", "store": "archive" }),
        team_trusted,
    )
    .await
    .expect_err("bridged archive write must fail closed");
    assert!(arch_write_err.contains(PERMISSION_DENIED_PREFIX), "{arch_write_err}");

    // Mismatched pinned `store_uid` fails closed.
    let bad_uid_err = call_tool(
        &peer,
        "knowledge_search",
        json!({}),
        BTreeMap::from([
            (
                TRUSTED_TURN_STORE.into(),
                serde_json::to_value(TurnStoreScope {
                    origin_alias: "default".into(),
                    allowed_read: vec!["default".into()],
                    ..Default::default()
                })
                .unwrap(),
            ),
            (
                "stores".into(),
                json!({
                    "default": {
                        "primary": true,
                        "mode": "rw",
                        "store_uid": "00000000000000000000000000000000",
                    }
                }),
            ),
        ]),
    )
    .await
    .expect_err("mismatched store_uid must fail closed");
    assert!(bad_uid_err.contains("store_uid mismatch"), "{bad_uid_err}");

    // Transient RO turn (via `trusted.stores` `mode = "ro"`) denies writes without poisoning
    // `slot.inner` for a subsequent RW turn on the same peer.
    let transient_ro = BTreeMap::from([
        (
            TRUSTED_TURN_STORE.into(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "default".into(),
                allowed_read: vec!["default".into()],
                allowed_write: vec!["default".into()],
                ..Default::default()
            })
            .unwrap(),
        ),
        ("stores".into(), json!({ "default": { "primary": true, "mode": "ro" } })),
    ]);
    let tr_ro_err = call_tool(
        &peer,
        "knowledge_create",
        json!({ "title": "Transient RO Denied" }),
        transient_ro.clone(),
    )
    .await
    .expect_err("transient mode=ro turn must deny writes");
    assert!(tr_ro_err.contains(PERMISSION_DENIED_PREFIX), "{tr_ro_err}");
    call_tool(&peer, "knowledge_search", json!({}), transient_ro)
        .await
        .expect("transient mode=ro turn allows reads");
    let after_ro = call_tool(
        &peer,
        "knowledge_create",
        json!({ "title": "Post-Transient RW OK" }),
        BTreeMap::new(),
    )
    .await
    .expect("transient RO turn must not poison subsequent RW writes");
    assert_eq!(after_ro["title"], "Post-Transient RW OK");

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    assert!(child.wait().await.unwrap().success());

    // 2. Capability fail-closed: `graph.read` without `graph.write` allows reads, blocks writes;
    //    no `graph.read` blocks reads too.
    let (ro_cap_peer, ro_cap_task) =
        spawn_bridged(BTreeMap::new(), bridge_registry_with_router(primary.clone(), None));
    ro_cap_peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: vec!["tools".into(), "graph.read".into()],
                host: HostContext { store_target: Some("memory".into()), ..Default::default() },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    call_tool(&ro_cap_peer, "knowledge_read", json!({ "id": alice_id }), BTreeMap::new())
        .await
        .expect("graph.read allows read");
    let no_gw = call_tool(
        &ro_cap_peer,
        "knowledge_create",
        json!({ "title": "Denied" }),
        BTreeMap::new(),
    )
    .await
    .expect_err("missing graph.write must fail closed");
    assert!(
        no_gw.contains(PERMISSION_DENIED_PREFIX) && no_gw.contains("graph.write"),
        "{no_gw}"
    );
    let _ = ro_cap_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    ro_cap_peer.close();
    let _ = ro_cap_task.await;

    let (no_cap_peer, no_cap_task) =
        spawn_bridged(BTreeMap::new(), bridge_registry_with_router(primary.clone(), None));
    no_cap_peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: vec!["tools".into()],
                host: HostContext { store_target: Some("memory".into()), ..Default::default() },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let no_gr = call_tool(&no_cap_peer, "knowledge_search", json!({}), BTreeMap::new())
        .await
        .expect_err("missing graph.read must fail closed");
    assert!(
        no_gr.contains(PERMISSION_DENIED_PREFIX) && no_gr.contains("graph.read"),
        "{no_gr}"
    );
    let _ = no_cap_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    no_cap_peer.close();
    let _ = no_cap_task.await;

    // 3. Bridged RO config (`[store] mode = "ro"`), `noop` target, and password redaction.
    let tmp = tempfile::tempdir().unwrap();
    let ro_cfg = tmp.path().join("ro.toml");
    std::fs::write(&ro_cfg, "[store]\nmode = \"ro\"\n").unwrap();
    let (ro_cfg_peer, ro_cfg_task) =
        spawn_bridged(BTreeMap::new(), bridge_registry_with_router(primary.clone(), None));
    ro_cfg_peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: manifest.allowed.as_strings(),
                host: HostContext {
                    store_target: Some("memory".into()),
                    config_path: Some(ro_cfg),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    call_tool(&ro_cfg_peer, "knowledge_search", json!({}), BTreeMap::new())
        .await
        .expect("read_only config allows search");
    let ro_cfg_err = call_tool(
        &ro_cfg_peer,
        "knowledge_create",
        json!({ "title": "RO Denied" }),
        BTreeMap::new(),
    )
    .await
    .expect_err("read_only config must deny bridged write");
    assert!(ro_cfg_err.contains(PERMISSION_DENIED_PREFIX), "{ro_cfg_err}");
    let ro_rpc_err = ro_cfg_peer
        .call(
            METHOD_KNOWLEDGE_CREATE,
            json!({ "title": "RO RPC Denied" }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("mode=ro config must also deny direct knowledge/create RPC");
    assert!(ro_rpc_err.message.contains(PERMISSION_DENIED_PREFIX), "{ro_rpc_err}");
    let _ = ro_cfg_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    ro_cfg_peer.close();
    let _ = ro_cfg_task.await;

    let (noop_peer, noop_task) = spawn_bridged(BTreeMap::new(), RpcRegistry::new());
    noop_peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: manifest.allowed.as_strings(),
                host: HostContext { store_target: Some("noop".into()), ..Default::default() },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let noop_ev: EventHandleResult = noop_peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: EVENT_TURN_START.into(),
                turn: 1,
                payload: json!({}),
                state: Some(json!({})),
                state_meta: None,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(noop_ev.patch.is_none(), "noop target must cleanly skip hydration");
    // Forwarded `trusted.principal` on a `noop` standalone plugin must still no-op cleanly (never
    // error before checking `target_is_noop`).
    let noop_trusted_ev: EventHandleResult = noop_peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &impromptu_core::plugin::lifecycle::EventEnvelope::from_parts(
                &EventParams {
                    kind: EVENT_TURN_START.into(),
                    turn: 2,
                    payload: json!({}),
                    state: Some(json!({})),
                    state_meta: None,
                },
                BTreeMap::from([("principal".into(), json!("human:alice"))]),
            ),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(noop_trusted_ev.patch.is_none(), "noop target with trusted.principal must no-op");
    assert!(call_tool(&noop_peer, "knowledge_search", json!({}), BTreeMap::new())
        .await
        .is_err());
    let _ = noop_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    noop_peer.close();
    let _ = noop_task.await;

    // Attachment-mode RO (`[[stores]] mode = "ro"`, including mixed-case alias `Default` paired
    // with lowercase `trusted.stores["default"]`) fails closed on bridged writes while allowing
    // reads.
    let att_ro_cfg = tmp.path().join("att_ro.toml");
    std::fs::write(
        &att_ro_cfg,
        "[[stores]]\nalias = \"Default\"\nprimary = true\npath = \"memory\"\nmode = \"ro\"\n",
    )
    .unwrap();
    let (att_peer, att_task) =
        spawn_bridged(BTreeMap::new(), bridge_registry_with_router(primary.clone(), None));
    att_peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: manifest.allowed.as_strings(),
                host: HostContext {
                    store_target: Some("memory".into()),
                    config_path: Some(att_ro_cfg),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    call_tool(&att_peer, "knowledge_search", json!({}), BTreeMap::new())
        .await
        .expect("attachment mode=ro allows search");
    let mode_err = call_tool(
        &att_peer,
        "knowledge_create",
        json!({ "title": "Attachment RO Denied" }),
        BTreeMap::new(),
    )
    .await
    .expect_err("attachment mode=ro must deny bridged writes");
    assert!(mode_err.contains(PERMISSION_DENIED_PREFIX), "{mode_err}");
    let mixed_case_err = call_tool(
        &att_peer,
        "knowledge_create",
        json!({ "title": "Mixed-Case RO Denied" }),
        BTreeMap::from([(
            "stores".into(),
            json!({ "default": { "primary": true, "mode": "rw" } }),
        )]),
    )
    .await
    .expect_err("mixed-case [[stores]] alias='Default' mode=ro must deny lowercase trusted 'default'");
    assert!(mixed_case_err.contains(PERMISSION_DENIED_PREFIX), "{mixed_case_err}");
    let _ = att_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    att_peer.close();
    let _ = att_task.await;

    // Malformed config with embedded Postgres password never leaks credential on hello/tool errors.
    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(
        &bad_cfg,
        "[store]\npostgres_url = \"postgres://alice:s3cr3t_pw@127.0.0.1:5432/db\"\nbroken = [\n",
    )
    .unwrap();
    let (bad_peer, bad_task) =
        spawn_bridged(BTreeMap::new(), bridge_registry_with_router(primary, None));
    let hello_err = bad_peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                granted: manifest.allowed.as_strings(),
                host: HostContext {
                    store_target: Some("postgres://alice:s3cr3t_pw@127.0.0.1:5432/db".into()),
                    config_path: Some(bad_cfg),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await;
    if let Err(e) = hello_err {
        assert!(!e.message.contains("s3cr3t_pw"), "hello leaked password: {e}");
    } else {
        let tool_err = call_tool(&bad_peer, "knowledge_search", json!({}), BTreeMap::new())
            .await
            .expect_err("malformed config must fail closed");
        assert!(!tool_err.contains("s3cr3t_pw"), "tool leaked password: {tool_err}");
    }
    let _ = bad_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    bad_peer.close();
    let _ = bad_task.await;
}
