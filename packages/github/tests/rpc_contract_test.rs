//! Manifest-vs-builder schema parity and live JSON-RPC stdio contract tests for
//! `impromptu-github` (`github` plugin).

use axum::{
    Json, Router,
    extract::State,
    routing::{get, patch, post},
};
use impromptu_core::plugin::{
    Capability, EmitMsg, METHOD_EVENT_EMIT, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST, PluginPolicyConfig, parse_plugin_manifest_str,
    validate_core_hello_methods, validate_hello_surface_methods,
};
use impromptu_core::rpc::{
    MethodSpec, RPC_METHODS_METHOD, RpcError, RpcErrorCode, RpcPeer, RpcRegistry,
};
use impromptu_core::state::{
    BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_READ, Caller, GraphSchemaRegistry,
    PERMISSION_DENIED_PREFIX, PluginStoreHost, PrimaryStoreConfigMeta, REDACTED_URI_PASSWORD,
    ResolvedTurnChoice, STORE_SOCKET_ENV, StoreAccessKind, StoreBackend, StoreTarget,
    TurnRouteRequest,
};
use impromptu_core::{Context, Input};
use impromptu_github::{
    EDGE_REPLIES_TO, GITHUB_PLUGIN_TOML, GithubCommitLookupReq, GithubIssue, GithubIssueCommentReq,
    GithubIssueCreateReq, GithubIssueGetReq, GithubIssueListReq, GithubIssueUpdateReq,
    GithubPluginConfig, GithubRepoPreviewReq, METHOD_GITHUB_COMMIT_LOOKUP,
    METHOD_GITHUB_ISSUE_COMMENT, METHOD_GITHUB_ISSUE_CREATE, METHOD_GITHUB_ISSUE_GET,
    METHOD_GITHUB_ISSUE_LIST, METHOD_GITHUB_ISSUE_UPDATE, METHOD_GITHUB_REPO_PREVIEW,
    METHOD_GITHUB_SYNC, PLUGIN_NAME, RPC_VERSION, RepoSlug, RepoSyncState, comment_node_id,
    cursor_node_id, find_github_bin, github_host_methods, github_plugin_methods, issue_node_id,
    methods, plugin_builder, register_github_graph_schemas, run_plugin_io_with_env,
    run_plugin_io_with_env_and_host, save_repo_sync_state, upsert_issue_in_store,
};
use impromptu_store::{Store, exec_store_bridge_rpc, in_memory_store};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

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
fn plugin_toml_matches_builder_tools_and_schemas() {
    let plugin_methods = github_plugin_methods();
    assert!(github_host_methods().is_empty());
    for spec in &methods() {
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
        GITHUB_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("parse packages/github/plugin.toml");

    assert_eq!(spec.name, PLUGIN_NAME);
    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(spec.default_enabled, Some(false));
    assert!(spec.groups.is_empty());
    assert!(spec.allowed.allows(Capability::GraphRead));
    assert!(spec.allowed.allows(Capability::GraphWrite));
    assert!(!spec.allowed.allows(Capability::Tables));
    assert!(spec.read_tables.is_empty());
    assert!(spec.write_tables.is_empty());

    let mut schema_reg = GraphSchemaRegistry::strict();
    register_github_graph_schemas(&mut schema_reg).unwrap();
    register_github_graph_schemas(&mut schema_reg).unwrap();
    assert_eq!(schema_reg.node_schemas().len(), 5);

    let manifest_tools: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
    let builder_decls = builder.tool_decls();
    let builder_tools: Vec<String> = builder_decls.iter().map(|t| t.name.clone()).collect();
    assert_eq!(manifest_tools, builder_tools);

    for (mt, bt) in spec.tools.iter().zip(builder_decls.iter()) {
        assert_eq!(mt.door, bt.door, "door mismatch for {}", mt.name);
        assert_eq!(
            sorted_object_keys(&mt.parameters, "/properties"),
            sorted_object_keys(&bt.parameters, "/properties"),
            "parameter keys mismatch for {}",
            mt.name
        );
        assert_eq!(
            sorted_string_array(&mt.parameters, "/required"),
            sorted_string_array(&bt.parameters, "/required"),
            "required keys mismatch for {}",
            mt.name
        );
    }

    let req_schemas = [
        serde_json::to_value(schemars::schema_for!(GithubIssueListReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubIssueGetReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubIssueCreateReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubIssueCommentReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubIssueUpdateReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubCommitLookupReq)).unwrap(),
        serde_json::to_value(schemars::schema_for!(GithubRepoPreviewReq)).unwrap(),
    ];
    for (mt, rs) in spec.tools.iter().zip(req_schemas.iter()) {
        assert_eq!(
            sorted_object_keys(&mt.parameters, "/properties"),
            sorted_object_keys(rs, "/properties"),
            "manifest tool '{}' drifted from Rust request struct",
            mt.name
        );
    }

    // Also verify all custom RPC method names are registered.
    let by_name = method_specs_by_name(plugin_methods);
    for m in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        METHOD_GITHUB_ISSUE_LIST,
        METHOD_GITHUB_ISSUE_GET,
        METHOD_GITHUB_ISSUE_CREATE,
        METHOD_GITHUB_ISSUE_COMMENT,
        METHOD_GITHUB_ISSUE_UPDATE,
        METHOD_GITHUB_COMMIT_LOOKUP,
        METHOD_GITHUB_REPO_PREVIEW,
        METHOD_GITHUB_SYNC,
    ] {
        assert!(by_name.contains_key(m), "missing RPC method {m}");
    }
    let _ = find_github_bin();
}

#[tokio::test]
async fn duplex_rpc_hello_tools_list_and_shutdown() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let (cli_r, cli_w) = tokio::io::split(client_io);

    let env = BTreeMap::new();
    let srv_task = tokio::spawn(async move { run_plugin_io_with_env(srv_r, srv_w, &env).await });

    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(cli_r),
        cli_w,
        RpcRegistry::default(),
    );
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "agent_id": "worker1",
                "rpc_version": RPC_VERSION,
                "capabilities": ["tools", "events.emit"],
                "config": {
                    "enabled": true,
                    "repos": []
                }
            }),
            None,
            None,
        )
        .await
        .expect("plugin/hello");
    assert_eq!(hello["name"], PLUGIN_NAME);
    assert_eq!(hello["has_background_source"], json!(false));

    let tools_resp: Value = peer
        .call(METHOD_TOOLS_LIST, json!({}), None, None)
        .await
        .expect("tools/list");
    let names: Vec<&str> = tools_resp["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "github_issue_list",
            "github_issue_get",
            "github_issue_create",
            "github_issue_comment",
            "github_issue_update",
            "github_commit_lookup",
            "github_repo_preview",
        ]
    );

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .expect("plugin/shutdown");
    peer.close();
    srv_task.await.unwrap().expect("server exit clean");
}

#[derive(Clone, Default)]
struct MockBridgeGh {
    gets: Arc<AtomicUsize>,
    posts: Arc<AtomicUsize>,
    patches: Arc<AtomicUsize>,
}

async fn start_mock_bridge_gh() -> (String, MockBridgeGh, tokio::task::JoinHandle<()>) {
    let state = MockBridgeGh::default();
    let app = Router::new()
        .route(
            "/repos/octo/repo/issues",
            get(|State(st): State<MockBridgeGh>| async move {
                st.gets.fetch_add(1, Ordering::SeqCst);
                Json(json!([
                    {
                        "id": 1,
                        "number": 1,
                        "state": "open",
                        "title": "Updated by sync",
                        "body": "Fresh body",
                        "user": { "login": "alice" },
                        "author_association": "OWNER",
                        "labels": [],
                        "comments": 1,
                        "html_url": "https://github.com/octo/repo/issues/1",
                        "created_at": "2026-12-28T00:00:00Z",
                        "updated_at": "2026-12-28T00:02:00Z"
                    },
                    {
                        "id": 2,
                        "number": 2,
                        "state": "open",
                        "title": "Brand new issue",
                        "body": "Second body",
                        "user": { "login": "bob" },
                        "author_association": "NONE",
                        "labels": [],
                        "comments": 0,
                        "html_url": "https://github.com/octo/repo/issues/2",
                        "created_at": "2026-12-28T00:03:00Z",
                        "updated_at": "2026-12-28T00:03:00Z"
                    }
                ]))
            })
            .post(|State(st): State<MockBridgeGh>, Json(body): Json<Value>| async move {
                st.posts.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "id": 3,
                    "number": 3,
                    "state": "open",
                    "title": body["title"],
                    "body": body["body"],
                    "user": { "login": "impromptu-bot" },
                    "author_association": "NONE",
                    "labels": [],
                    "comments": 0,
                    "html_url": "https://github.com/octo/repo/issues/3",
                    "created_at": "2026-12-28T00:04:00Z",
                    "updated_at": "2026-12-28T00:04:00Z"
                }))
            }),
        )
        .route(
            "/repos/octo/repo/issues/1",
            patch(|State(st): State<MockBridgeGh>| async move {
                st.patches.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "id": 1,
                    "number": 1,
                    "state": "closed",
                    "title": "Updated by sync",
                    "body": "Fresh body",
                    "user": { "login": "alice" },
                    "author_association": "OWNER",
                    "labels": [],
                    "comments": 1,
                    "html_url": "https://github.com/octo/repo/issues/1",
                    "created_at": "2026-12-28T00:00:00Z",
                    "updated_at": "2026-12-28T00:05:00Z"
                }))
            }),
        )
        .route(
            "/repos/octo/repo/issues/1/comments",
            get(|State(st): State<MockBridgeGh>| async move {
                st.gets.fetch_add(1, Ordering::SeqCst);
                Json(json!([
                    {
                        "id": 101,
                        "body": "First comment",
                        "user": { "login": "alice" },
                        "author_association": "OWNER",
                        "html_url": "https://github.com/octo/repo/issues/1#issuecomment-101",
                        "created_at": "2026-12-28T00:01:00Z",
                        "updated_at": "2026-12-28T00:01:00Z"
                    }
                ]))
            })
            .merge(post(|State(st): State<MockBridgeGh>, Json(body): Json<Value>| async move {
                st.posts.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "id": 201,
                    "body": body["body"],
                    "user": { "login": "impromptu-bot" },
                    "author_association": "NONE",
                    "html_url": "https://github.com/octo/repo/issues/1#issuecomment-201",
                    "created_at": "2026-12-28T00:04:00Z",
                    "updated_at": "2026-12-28T00:04:00Z"
                }))
            })),
        )
        .route(
            "/repos/octo/repo/issues/comments/201",
            patch(|State(st): State<MockBridgeGh>, Json(body): Json<Value>| async move {
                st.patches.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "id": 201,
                    "body": body["body"],
                    "user": { "login": "impromptu-bot" },
                    "author_association": "NONE",
                    "html_url": "https://github.com/octo/repo/issues/1#issuecomment-201",
                    "created_at": "2026-12-28T00:04:00Z",
                    "updated_at": "2026-12-28T00:05:00Z"
                }))
            }),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state, handle)
}

fn graph_bridge_registry(store: Store, calls: Arc<AtomicUsize>) -> RpcRegistry {
    let mut reg = RpcRegistry::new();
    for method in [BRIDGE_METHOD_STORE_READ, BRIDGE_METHOD_STORE_COMMIT] {
        let st = store.clone();
        let calls_c = Arc::clone(&calls);
        reg.register_rpc(method, move |params: Value| {
            let st = st.clone();
            let calls_c = Arc::clone(&calls_c);
            async move {
                calls_c.fetch_add(1, Ordering::SeqCst);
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
    reg.register_notify(METHOD_EVENT_EMIT, |_msg: EmitMsg| async move { Ok(()) })
        .unwrap();
    reg
}

fn hello_payload(
    api_base: &str,
    store_target: &str,
    principal: &str,
    granted: &[&str],
) -> Value {
    json!({
        "agent_id": "worker1",
        "rpc_version": RPC_VERSION,
        "granted": granted,
        "host": {
            "principal": principal,
            "store_target": store_target,
        },
        "config": {
            "enabled": true,
            "api_base": api_base,
            "bot_login": "impromptu-bot",
            "repos": []
        }
    })
}

#[tokio::test]
async fn duplex_bridge_sync_cross_owner_grants_noop_and_fail_closed() {
    let (api_base, mock, mock_task) = start_mock_bridge_gh().await;
    let store = in_memory_store();
    store
        .register_graph_schemas(register_github_graph_schemas)
        .unwrap();

    // Pre-seed issue #1 and the repo cursor as `human:alice` to verify incremental cross-owner
    // re-sync succeeds via `OMITTED_ACTOR` and preserves the original owner.
    let alice = Caller::human("alice").unwrap();
    let slug = RepoSlug::parse("octo/repo").unwrap();
    let seed_cfg: GithubPluginConfig = serde_json::from_value(json!({
        "enabled": true,
        "api_base": api_base,
        "repos": []
    }))
    .unwrap();
    let repo_cfg = seed_cfg.resolve_repo(Some("octo/repo")).unwrap();
    let seed_issue: GithubIssue = serde_json::from_value(json!({
        "id": 1,
        "number": 1,
        "state": "open",
        "title": "Original alice title",
        "body": "Old body",
        "user": { "login": "alice" },
        "author_association": "OWNER",
        "labels": [],
        "comments": 0,
        "html_url": "https://github.com/octo/repo/issues/1",
        "created_at": "2026-12-28T00:00:00Z",
        "updated_at": "2026-12-28T00:00:00Z"
    }))
    .unwrap();
    let hooked = store.as_hooked_backend();
    upsert_issue_in_store(hooked.as_ref(), &alice, &repo_cfg, &seed_issue).unwrap();
    save_repo_sync_state(
        hooked.as_ref(),
        &alice,
        &slug,
        &RepoSyncState {
            owner: "octo".into(),
            repo: "repo".into(),
            last_poll_ms: Some(1),
            ..Default::default()
        },
    )
    .unwrap();

    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let (cli_r, cli_w) = tokio::io::split(client_io);
    let env = BTreeMap::from([(
        "GITHUB_TOKEN".to_string(),
        "ghp_testtoken12345678901234567890".to_string(),
    )]);
    let srv_task = tokio::spawn(async move { run_plugin_io_with_env(srv_r, srv_w, &env).await });
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(cli_r),
        cli_w,
        graph_bridge_registry(store.clone(), Arc::clone(&bridge_calls)),
    );

    // (a) `tools` only: REST-only read works; Store read & write fail closed with 0 POSTs.
    peer.call(
        METHOD_PLUGIN_HELLO,
        hello_payload(&api_base, "memory", "human:alice", &["tools"]),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(bridge_calls.load(Ordering::SeqCst), 0);

    let live_list = peer
        .call(
            METHOD_GITHUB_ISSUE_LIST,
            json!({ "repo": "octo/repo", "from_store": false }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(live_list["issues"].as_array().unwrap().len(), 2);
    assert_eq!(bridge_calls.load(Ordering::SeqCst), 0);

    let err = peer
        .call(
            METHOD_GITHUB_ISSUE_LIST,
            json!({ "repo": "octo/repo", "from_store": true }),
            None,
            None,
        )
        .await
        .expect_err("from_store without graph.read must fail closed");
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
    assert!(err.message.starts_with(PERMISSION_DENIED_PREFIX), "{err}");
    assert!(err.message.contains("graph.read"), "{err}");

    let err = peer
        .call(
            METHOD_GITHUB_ISSUE_COMMENT,
            json!({ "repo": "octo/repo", "issue_number": 1, "body": "hello" }),
            None,
            None,
        )
        .await
        .expect_err("comment without graph.read must fail closed");
    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err}");
    assert_eq!(mock.posts.load(Ordering::SeqCst), 0);

    // (b) `tools` + `graph.read` (no `graph.write`): Store read works; all writes/sync fail
    // closed BEFORE touching the remote GitHub REST API.
    peer.call(
        METHOD_PLUGIN_HELLO,
        hello_payload(&api_base, "memory", "human:alice", &["tools", "graph.read"]),
        None,
        None,
    )
    .await
    .unwrap();
    let stored = peer
        .call(
            METHOD_GITHUB_ISSUE_LIST,
            json!({ "repo": "octo/repo", "from_store": true }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(stored["issues"].as_array().unwrap().len(), 1);
    assert_eq!(stored["issues"][0]["title"], "Original alice title");

    let gets_before = mock.gets.load(Ordering::SeqCst);
    for (method, params) in [
        (
            METHOD_GITHUB_ISSUE_CREATE,
            json!({ "repo": "octo/repo", "title": "New", "body": "Body" }),
        ),
        (
            METHOD_GITHUB_ISSUE_COMMENT,
            json!({ "repo": "octo/repo", "issue_number": 1, "body": "Note" }),
        ),
        (
            METHOD_GITHUB_ISSUE_UPDATE,
            json!({ "repo": "octo/repo", "issue_number": 1, "state": "closed" }),
        ),
        (
            METHOD_GITHUB_SYNC,
            json!({ "repo": "octo/repo", "force": true }),
        ),
    ] {
        let err = peer
            .call(method, params, None, None)
            .await
            .expect_err("write/sync without graph.write must fail closed");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{method}: {err}");
        assert!(err.message.contains("graph.write"), "{method}: {err}");
    }
    assert_eq!(mock.posts.load(Ordering::SeqCst), 0);
    assert_eq!(mock.patches.load(Ordering::SeqCst), 0);
    assert_eq!(mock.gets.load(Ordering::SeqCst), gets_before);

    // (c) Full graph grants + foreign `host.principal = "human:alice"`: zero I/O in `on_hello`,
    // commits execute as `agent:plugin.github`, cross-owner updates preserve `human:alice`.
    let calls_before_hello = bridge_calls.load(Ordering::SeqCst);
    peer.call(
        METHOD_PLUGIN_HELLO,
        hello_payload(
            &api_base,
            "memory",
            "human:alice",
            &["tools", "events.emit", "graph.read", "graph.write"],
        ),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(bridge_calls.load(Ordering::SeqCst), calls_before_hello);

    let sync_resp = peer
        .call(
            METHOD_GITHUB_SYNC,
            json!({ "repo": "octo/repo", "force": true }),
            None,
            None,
        )
        .await
        .expect("bridged github/sync on current_thread");
    assert_eq!(sync_resp["reports"][0]["issues_upserted"], 2);
    assert_eq!(sync_resp["reports"][0]["comments_upserted"], 1);

    let i1_id = issue_node_id(&slug, 1);
    let i2_id = issue_node_id(&slug, 2);
    let c101_id = comment_node_id(&slug, 101);
    let cur_id = cursor_node_id(&slug);
    let i1 = store.node_get(&i1_id).unwrap().unwrap();
    assert_eq!(i1.owner, "human:alice");
    assert_eq!(i1.body["title"], "Updated by sync");
    let cur = store.node_get(&cur_id).unwrap().unwrap();
    assert_eq!(cur.owner, "human:alice");
    assert_ne!(cur.body["last_poll_ms"], json!(1));
    assert_eq!(
        store.node_get(&i2_id).unwrap().unwrap().owner,
        "agent:plugin.github"
    );
    assert_eq!(
        store.node_get(&c101_id).unwrap().unwrap().owner,
        "agent:plugin.github"
    );
    let edges = store
        .edge_list(Some(&c101_id), Some(&format!("node:{i1_id}")))
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].kind, EDGE_REPLIES_TO);

    let got = peer
        .call(
            METHOD_GITHUB_ISSUE_GET,
            json!({
                "repo": "octo/repo",
                "issue_number": 1,
                "from_store": true,
                "include_comments": true
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(got["issue"]["title"], "Updated by sync");
    assert_eq!(got["comments"].as_array().unwrap().len(), 1);

    // Idempotent comment create + cached update over bridge.
    let c1 = peer
        .call(
            METHOD_GITHUB_ISSUE_COMMENT,
            json!({
                "repo": "octo/repo",
                "issue_number": 1,
                "body": "Status: queued",
                "idempotency_key": "k1"
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(c1["comment_id"], 201);
    assert_eq!(c1["updated_existing"], false);
    assert_eq!(mock.posts.load(Ordering::SeqCst), 1);

    let gets_before_patch = mock.gets.load(Ordering::SeqCst);
    let c2 = peer
        .call(
            METHOD_GITHUB_ISSUE_COMMENT,
            json!({
                "repo": "octo/repo",
                "issue_number": 1,
                "body": "Status: done",
                "idempotency_key": "k1"
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(c2["comment_id"], 201);
    assert_eq!(c2["updated_existing"], true);
    assert_eq!(mock.posts.load(Ordering::SeqCst), 1);
    assert_eq!(mock.patches.load(Ordering::SeqCst), 1);
    assert_eq!(mock.gets.load(Ordering::SeqCst), gets_before_patch);

    // (d) Re-hello with `noop` target detaches the bridge (storeless mode).
    peer.call(
        METHOD_PLUGIN_HELLO,
        hello_payload(&api_base, "noop", "human:alice", &["tools"]),
        None,
        None,
    )
    .await
    .unwrap();
    let calls_before_noop = bridge_calls.load(Ordering::SeqCst);
    let err = peer
        .call(
            METHOD_GITHUB_ISSUE_LIST,
            json!({ "repo": "octo/repo", "from_store": true }),
            None,
            None,
        )
        .await
        .expect_err("noop target must not satisfy from_store");
    assert!(err.message.contains("github store not configured"), "{err}");
    peer.call(
        METHOD_GITHUB_ISSUE_COMMENT,
        json!({ "repo": "octo/repo", "issue_number": 1, "body": "Storeless note" }),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(mock.posts.load(Ordering::SeqCst), 2);
    assert_eq!(bridge_calls.load(Ordering::SeqCst), calls_before_noop);

    // (e) Invalid `host.principal` still fails `plugin/hello` closed.
    assert!(
        peer.call(
            METHOD_PLUGIN_HELLO,
            hello_payload(&api_base, "memory", "bogus:id", &["tools"]),
            None,
            None,
        )
        .await
        .is_err()
    );

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    srv_task.await.unwrap().unwrap();

    // (f) Unregistered `store/*` host handlers fail closed.
    let (c_io, s_io) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(s_io);
    let (cr, cw) = tokio::io::split(c_io);
    let empty_task =
        tokio::spawn(async move { run_plugin_io_with_env(sr, sw, &BTreeMap::new()).await });
    let empty_peer = RpcPeer::spawn(tokio::io::BufReader::new(cr), cw, RpcRegistry::new());
    empty_peer
        .call(
            METHOD_PLUGIN_HELLO,
            hello_payload(&api_base, "memory", "agent:github", &["tools", "graph.read"]),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        empty_peer
            .call(
                METHOD_GITHUB_ISSUE_LIST,
                json!({ "repo": "octo/repo", "from_store": true }),
                None,
                None,
            )
            .await
            .is_err()
    );
    empty_peer
        .notify(METHOD_PLUGIN_SHUTDOWN, json!({}))
        .await
        .unwrap();
    empty_peer.close();
    empty_task.await.unwrap().unwrap();
    mock_task.abort();
}

#[tokio::test]
async fn standalone_oop_github_binary_bridges_over_exec_store_bridge_rpc() {
    let bin = find_github_bin().expect("locate compiled impromptu-github binary");
    let (api_base, _mock, mock_task) = start_mock_bridge_gh().await;
    let store = in_memory_store();
    let calls = Arc::new(AtomicUsize::new(0));

    let mut cmd = tokio::process::Command::new(&bin);
    cmd.env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove(STORE_SOCKET_ENV)
        .env("GITHUB_TOKEN", "ghp_testtoken12345678901234567890")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().expect("spawn standalone impromptu-github");
    let stdin = child.stdin.take().unwrap();
    let stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let peer = RpcPeer::spawn(
        stdout,
        stdin,
        graph_bridge_registry(store.clone(), Arc::clone(&calls)),
    );

    peer.call(
        METHOD_PLUGIN_HELLO,
        hello_payload(
            &api_base,
            "memory",
            "human:alice",
            &["tools", "events.emit", "graph.read", "graph.write"],
        ),
        None,
        None,
    )
    .await
    .expect("OOP plugin/hello");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    peer.call(
        METHOD_GITHUB_SYNC,
        json!({ "repo": "octo/repo", "force": true }),
        None,
        None,
    )
    .await
    .expect("OOP github/sync");
    assert!(calls.load(Ordering::SeqCst) > 0);

    let slug = RepoSlug::parse("octo/repo").unwrap();
    let i1_id = issue_node_id(&slug, 1);
    let c101_id = comment_node_id(&slug, 101);
    assert_eq!(
        store.node_get(&i1_id).unwrap().unwrap().owner,
        "agent:plugin.github"
    );
    let edges = store
        .edge_list(Some(&c101_id), Some(&format!("node:{i1_id}")))
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].kind, EDGE_REPLIES_TO);

    let got = peer
        .call(
            METHOD_GITHUB_ISSUE_GET,
            json!({ "repo": "octo/repo", "issue_number": 1, "from_store": true }),
            None,
            None,
        )
        .await
        .expect("OOP github/issue_get");
    assert_eq!(got["comments"].as_array().unwrap().len(), 1);

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("child exit timeout")
        .expect("child wait");
    assert!(status.success(), "unexpected exit status: {status}");
    mock_task.abort();
}

struct RecordingHost {
    store: Store,
    opens: Mutex<Vec<(StoreTarget, Option<PathBuf>)>>,
}

impl PluginStoreHost for RecordingHost {
    fn in_memory_backend(&self) -> Arc<dyn StoreBackend> {
        self.store.as_hooked_backend()
    }

    fn open_from_config(
        &self,
        target: &StoreTarget,
        cfg_path: Option<&Path>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        self.open_from_config_with_socket(target, cfg_path, None)
    }

    fn open_from_config_with_socket(
        &self,
        target: &StoreTarget,
        _cfg_path: Option<&Path>,
        store_socket: Option<&Path>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        self.opens
            .lock()
            .unwrap()
            .push((target.clone(), store_socket.map(Path::to_path_buf)));
        if let StoreTarget::Uri(u) = target {
            return Err(format!("dial failed for {u}"));
        }
        Ok(self.store.as_hooked_backend())
    }

    fn load_primary_store_config(
        &self,
        _cfg_path: Option<&Path>,
        _primary_target: Option<&StoreTarget>,
    ) -> Result<PrimaryStoreConfigMeta, String> {
        unreachable!("unused in test")
    }

    fn has_scoped_router(&self, _ctx: &Context) -> bool {
        false
    }

    fn resolve_turn_store(
        &self,
        _requested_store: Option<&str>,
        _inp: Option<&Input>,
        _access: StoreAccessKind,
        _opts: &TurnRouteRequest<'_>,
    ) -> Result<ResolvedTurnChoice, String> {
        unreachable!("unused in test")
    }
}

#[tokio::test]
async fn injected_host_forwards_store_socket_redacts_errors_and_invalidates_on_rehello() {
    let (api_base, _mock, mock_task) = start_mock_bridge_gh().await;
    let store = in_memory_store();
    let host = Arc::new(RecordingHost {
        store: store.clone(),
        opens: Mutex::new(Vec::new()),
    });
    let sock = PathBuf::from("/run/test-github-store.sock");
    let env = BTreeMap::from([
        (STORE_SOCKET_ENV.to_string(), sock.display().to_string()),
        (
            "GITHUB_TOKEN".to_string(),
            "ghp_testtoken12345678901234567890".to_string(),
        ),
    ]);

    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let (cli_r, cli_w) = tokio::io::split(client_io);
    let host_c: Arc<dyn PluginStoreHost> = host.clone();
    let srv_task =
        tokio::spawn(async move { run_plugin_io_with_env_and_host(srv_r, srv_w, &env, host_c).await });
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(cli_r), cli_w, RpcRegistry::new());

    peer.call(
        METHOD_PLUGIN_HELLO,
        hello_payload(&api_base, "memory", "human:alice", &["tools"]),
        None,
        None,
    )
    .await
    .unwrap();
    peer.call(
        METHOD_GITHUB_SYNC,
        json!({ "repo": "octo/repo", "force": true }),
        None,
        None,
    )
    .await
    .unwrap();
    // Repeated read reuses cached backend (still 1 open).
    peer.call(
        METHOD_GITHUB_ISSUE_LIST,
        json!({ "repo": "octo/repo", "from_store": true }),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        *host.opens.lock().unwrap(),
        vec![(StoreTarget::Memory, Some(sock.clone()))]
    );
    // In-proc host preserves `host.principal` rather than forcing `agent:plugin.github`.
    let i1_id = issue_node_id(&RepoSlug::parse("octo/repo").unwrap(), 1);
    assert_eq!(store.node_get(&i1_id).unwrap().unwrap().owner, "human:alice");

    // Re-hello with a new target invalidates the cached backend and redacts URI passwords.
    let bad_uri = "postgres://alice:s3cr3t@db.example/app";
    peer.call(
        METHOD_PLUGIN_HELLO,
        hello_payload(&api_base, bad_uri, "human:alice", &["tools"]),
        None,
        None,
    )
    .await
    .unwrap();
    let err = peer
        .call(
            METHOD_GITHUB_ISSUE_LIST,
            json!({ "repo": "octo/repo", "from_store": true }),
            None,
            None,
        )
        .await
        .expect_err("re-hello must reopen new target");
    assert!(!err.message.contains("s3cr3t"), "{err}");
    assert!(err.message.contains(REDACTED_URI_PASSWORD), "{err}");
    assert_eq!(host.opens.lock().unwrap().len(), 2);

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    srv_task.await.unwrap().unwrap();
    mock_task.abort();
}
