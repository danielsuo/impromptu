//! Real-Store E2E and security tests for `impromptu_agents::mcp_external`
//! (Streamable HTTP MCP + SSE + stdio NDJSON + `WakeRouter` + multi-agent isolation).

use impromptu_agents::mcp_external::{
    hash_bearer_token, is_origin_allowed, load_token_registry, mcp_cursor_state_node_id,
    mint_and_save_agent_entry, normalize_origin, serve_external_mcp_io,
    validate_external_agent_name, ExternalMcpAgent, ExternalMcpConfig, ExternalMcpServer,
    ExternalMcpStdioConfig, MintAgentEntryRequest, DEFAULT_AGENT_STALE_SECS,
    MCP_AGENT_TOKEN_PREFIX,
};
use impromptu_agents::{
    register_agent_graph_schemas, JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS,
    JSONRPC_INVALID_REQUEST, JSONRPC_METHOD_NOT_FOUND, MAX_MCP_BODY_BYTES,
    MCP_PROTOCOL_VERSION_2025, MCP_SESSION_ID_HEADER,
};
use impromptu_core::state::{
    Caller, CommitError, CommitMeta, CommitOp, CommitResult, Handle, NodePutReq, Precondition,
    StoreBackend, StoreBackendExt, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
};
use impromptu_store::{in_memory_store, Store};
use impromptu_swarm::{
    actor_get, actor_upsert, configure_swarm_backend, eval_actor_liveness, is_roster_visible_actor,
    reply_in_store, ActorUpsertReq, AttentionCap, ReplyReq, WakeRouter, EVENT_WAKE_DELIVER,
};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

const TOK_A: &str = "imp_mcp_test_token_muse_alpha_0001";
const TOK_B: &str = "imp_mcp_test_token_muse_bravo_0002";
const TOK_NATIVE: &str = "imp_mcp_test_token_native_hijack_03";

fn hooked_store() -> (Arc<Store>, Arc<dyn StoreBackend>) {
    let store = in_memory_store();
    configure_swarm_backend(&store);
    store
        .register_graph_schemas(register_agent_graph_schemas)
        .expect("register agent graph schemas");
    store
        .install_hook_plugin(&WakeRouter::default())
        .expect("install WakeRouter");
    store
        .install_hook_plugin(&AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        })
        .expect("install AttentionCap");
    let backend = store.as_hooked_backend();
    (Arc::new(store), backend)
}

fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build reqwest client")
}

async fn mcp_post(
    client: &Client,
    url: &str,
    token: &str,
    sid: Option<&str>,
    body: Value,
) -> (StatusCode, Option<String>, Value) {
    let mut req = client
        .post(url)
        .bearer_auth(token)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&body);
    if let Some(s) = sid {
        req = req.header(MCP_SESSION_ID_HEADER, s);
    }
    let resp = req.send().await.expect("POST /mcp");
    let status = resp.status();
    let out_sid = resp
        .headers()
        .get(MCP_SESSION_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let text = resp.text().await.expect("read body");
    let val = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON '{text}': {e}"))
    };
    (status, out_sid, val)
}

async fn mcp_init(client: &Client, url: &str, token: &str, client_name: &str) -> (String, Value) {
    let (status, sid, body) = mcp_post(
        client,
        url,
        token,
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION_2025,
                "capabilities": {},
                "clientInfo": { "name": client_name, "version": "1.0.0" }
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("error").is_none(), "initialize error: {body}");
    let sid = sid.expect("Mcp-Session-Id header on initialize");
    (sid, body)
}

async fn mcp_call_tool(
    client: &Client,
    url: &str,
    token: &str,
    sid: Option<&str>,
    id: u64,
    name: &str,
    args: Value,
) -> Value {
    let (status, _, body) = mcp_post(
        client,
        url,
        token,
        sid,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn unwrap_tool_ok(resp: &Value) -> Value {
    assert!(resp.get("error").is_none(), "unexpected rpc error: {resp}");
    let res = &resp["result"];
    assert_eq!(res["isError"], false, "unexpected tool error: {resp}");
    res["structuredContent"].clone()
}

#[tokio::test]
async fn auth_origin_and_token_registry_guards() {
    assert_eq!(
        validate_external_agent_name("agent:muse-personal").unwrap(),
        "muse-personal"
    );
    for bad in [
        "",
        "lead",
        "agent:lead",
        "store",
        "admin",
        "owner",
        "human:alice",
        "MuseUpper",
        "-bad",
        "bad/slash",
    ] {
        assert!(
            validate_external_agent_name(bad).is_err(),
            "expected '{bad}' to be rejected"
        );
    }

    assert_eq!(
        normalize_origin("HTTPS://Muse.Example.COM:443").unwrap(),
        "https://muse.example.com"
    );
    assert_eq!(
        normalize_origin("http://[::1]:8080").unwrap(),
        "http://[::1]:8080"
    );
    for bad in [
        "",
        "null",
        "*",
        "https://*.example.com",
        "https://example.com/mcp",
        "https://user:pw@example.com",
        "https://example.com?a=1",
        "https://example.com:0",
        "ftp://example.com",
    ] {
        assert!(normalize_origin(bad).is_err(), "origin '{bad}' should fail");
    }

    let allow = BTreeSet::from(["https://muse.example.com".to_string()]);
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let ts = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5));
    let any = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    assert!(is_origin_allowed("http://127.0.0.1:7700", lo, &allow));
    assert!(is_origin_allowed("http://localhost:3000", lo, &allow));
    assert!(is_origin_allowed("https://muse.example.com:443", lo, &allow));
    assert!(!is_origin_allowed("http://127.0.0.1.evil.example", lo, &allow));
    assert!(!is_origin_allowed("http://localhost:3000", ts, &allow));
    assert!(is_origin_allowed("http://100.64.0.5:7720", ts, &allow));
    assert!(!is_origin_allowed("http://100.64.0.6:7720", ts, &allow));
    assert!(!is_origin_allowed("http://127.0.0.1:7720", any, &allow));
    assert!(is_origin_allowed("https://muse.example.com", any, &allow));

    let tmp = tempfile::tempdir().expect("tempdir");
    let reg_path = tmp.path().join("nested").join("mcp-agents.toml");
    let minted = mint_and_save_agent_entry(
        &reg_path,
        MintAgentEntryRequest {
            name: "muse-personal".into(),
            display_name: Some("Muse Personal".into()),
            store_token_env: Some("MUSE_STORE_TOK".into()),
            ..Default::default()
        },
    )
    .expect("mint first");
    assert!(!minted.rotated);
    assert!(minted.token.as_str().starts_with(MCP_AGENT_TOKEN_PREFIX));
    let raw_toml = std::fs::read_to_string(&reg_path).expect("read registry");
    assert!(
        !raw_toml.contains(minted.token.as_str()),
        "plaintext token must never be persisted to disk"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&reg_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Duplicate without --rotate fails closed; --rotate succeeds and keeps display_name/env.
    assert!(mint_and_save_agent_entry(
        &reg_path,
        MintAgentEntryRequest {
            name: "muse-personal".into(),
            ..Default::default()
        },
    )
    .is_err());
    let rotated = mint_and_save_agent_entry(
        &reg_path,
        MintAgentEntryRequest {
            name: "muse-personal".into(),
            rotate: true,
            ..Default::default()
        },
    )
    .expect("rotate");
    assert!(rotated.rotated);
    assert_ne!(rotated.token.as_str(), minted.token.as_str());
    assert_eq!(rotated.entry.effective_display_name(), "Muse Personal");
    assert_eq!(
        rotated.entry.store_token_env.as_deref(),
        Some("MUSE_STORE_TOK")
    );
    let loaded = load_token_registry(&reg_path).expect("reload");
    assert_eq!(loaded.agents.len(), 1);

    // Reject world-readable file and symlink.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let link = tmp.path().join("link.toml");
        symlink(&reg_path, &link).unwrap();
        assert!(load_token_registry(&link).is_err());
        std::fs::set_permissions(&reg_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_token_registry(&reg_path).is_err());
    }

    // Server bind rejects empty agents, duplicate names, and duplicate token digests.
    let (_, backend) = hooked_store();
    assert!(ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: SocketAddr::new(lo, 0),
        ..Default::default()
    })
    .await
    .is_err());

    let a1 = ExternalMcpAgent::from_plaintext_token("muse-a", None, TOK_A, Arc::clone(&backend))
        .unwrap();
    let a_dup_name =
        ExternalMcpAgent::from_plaintext_token("muse-a", None, TOK_B, Arc::clone(&backend))
            .unwrap();
    assert!(ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: SocketAddr::new(lo, 0),
        agents: vec![a1.clone(), a_dup_name],
        ..Default::default()
    })
    .await
    .is_err());

    let b_dup_tok = ExternalMcpAgent::from_token_digest(
        "muse-b",
        None,
        hash_bearer_token(TOK_A).unwrap(),
        Arc::clone(&backend),
    )
    .unwrap();
    assert!(ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: SocketAddr::new(lo, 0),
        agents: vec![a1, b_dup_tok],
        ..Default::default()
    })
    .await
    .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_muse_auth_isolation_presence_and_lifecycle() {
    let (store, backend) = hooked_store();
    let owner = Caller::human("alice").unwrap();
    actor_upsert(
        store.as_ref(),
        &owner,
        ActorUpsertReq {
            id: Some("native-w1".into()),
            spec: Some(json!({ "runtime": "claude", "cwd": "/secret/host/path", "model": "opus" })),
            ..Default::default()
        },
    )
    .expect("seed native worker");

    let server = ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        agents: vec![
            ExternalMcpAgent::from_plaintext_token(
                "muse-a",
                Some("Muse Personal"),
                TOK_A,
                Arc::clone(&backend),
            )
            .unwrap(),
            ExternalMcpAgent::from_plaintext_token(
                "muse-b",
                Some("Muse Work"),
                TOK_B,
                Arc::clone(&backend),
            )
            .unwrap(),
            ExternalMcpAgent::from_plaintext_token(
                "native-w1",
                None,
                TOK_NATIVE,
                Arc::clone(&backend),
            )
            .unwrap(),
        ],
        allowed_origins: vec!["https://muse.example.com".into()],
        heartbeat_interval: Duration::from_millis(50),
        poll_interval: Duration::from_millis(25),
        ..Default::default()
    })
    .await
    .expect("bind server");
    let url = server.descriptor().endpoint_url.clone();
    let client = http_client();
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });

    // Missing, wrong, and duplicate Authorization headers -> 401.
    assert_eq!(
        client.post(&url).json(&ping).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(&url)
            .bearer_auth("wrong-token-value-123456")
            .json(&ping)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(&url)
            .header("authorization", format!("Bearer {TOK_A}"))
            .header("authorization", format!("Bearer {TOK_B}"))
            .json(&ping)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // DNS-rebinding / disallowed Origins -> 403; allowlisted & loopback -> 200.
    for bad_origin in [
        "https://evil.example",
        "http://127.0.0.1.evil.example:7720",
        "null",
    ] {
        let status = client
            .post(&url)
            .bearer_auth(TOK_A)
            .header("origin", bad_origin)
            .json(&ping)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::FORBIDDEN, "origin={bad_origin}");
    }

    // Cannot hijack an existing non-MCP actor node.
    let (st, sid_native, body_native) = mcp_post(
        &client,
        &url,
        TOK_NATIVE,
        None,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(sid_native.is_none());
    assert!(
        body_native["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("non-MCP actor")),
        "{body_native}"
    );

    // Connect muse-a (with 2 sessions) and muse-b concurrently.
    let (sid_a1, init_a) = mcp_init(&client, &url, TOK_A, "meta-muse").await;
    assert_eq!(init_a["result"]["protocolVersion"], MCP_PROTOCOL_VERSION_2025);
    assert!(init_a["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("agent:muse-a"));
    let (sid_a2, _) = mcp_init(&client, &url, TOK_A, "meta-muse").await;
    let (sid_b, _) = mcp_init(&client, &url, TOK_B, "meta-muse").await;
    assert_ne!(sid_a1, sid_a2);
    assert_ne!(sid_a1, sid_b);

    // Allowlisted Origin passes on initialized session.
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(TOK_A)
            .header("origin", "https://muse.example.com")
            .header(MCP_SESSION_ID_HEADER, &sid_a1)
            .json(&ping)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Verify first-class Store actor nodes & online presence.
    let now = backend.now_ms();
    let actor_a = actor_get(backend.as_ref(), "agent:muse-a")
        .unwrap()
        .expect("muse-a actor");
    for tag in ["actor", "agent", "mcp", "runtime:mcp"] {
        assert!(actor_a.tags.iter().any(|t| t == tag), "missing {tag}");
    }
    assert_eq!(actor_a.spec["runtime"], "mcp");
    assert_eq!(actor_a.spec["display_name"], "Muse Personal");
    assert_eq!(actor_a.meta["mcp_client_name"], "meta-muse");
    assert!(eval_actor_liveness(&actor_a, DEFAULT_AGENT_STALE_SECS, now).0);
    assert!(is_roster_visible_actor(&actor_a, DEFAULT_AGENT_STALE_SECS, now));
    let hb_before = actor_a.heartbeat_ms.expect("initial heartbeat_ms");

    // Periodic heartbeat advances heartbeat_ms.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let cur = actor_get(backend.as_ref(), "agent:muse-a")
            .unwrap()
            .unwrap()
            .heartbeat_ms
            .unwrap();
        if cur > hb_before {
            break;
        }
        assert!(Instant::now() < deadline, "heartbeat_ms did not advance");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // list_agents shows muse-a, muse-b, native-w1 and never leaks spec.cwd.
    let listed = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a1), 2, "list_agents", json!({})).await,
    );
    let listed_str = listed.to_string();
    assert!(!listed_str.contains("/secret/host/path"), "{listed_str}");
    assert_eq!(listed["count"], 3);

    // Cross-agent session isolation: muse-b cannot POST, GET, or DELETE muse-a's session.
    assert_eq!(
        mcp_post(&client, &url, TOK_B, Some(&sid_a1), ping.clone())
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(TOK_B)
            .header("accept", "text/event-stream")
            .header(MCP_SESSION_ID_HEADER, &sid_a1)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .delete(&url)
            .bearer_auth(TOK_B)
            .header(MCP_SESSION_ID_HEADER, &sid_a1)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .delete(&url)
            .bearer_auth(TOK_A)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    // Deleting sid_a1 keeps muse-a online (sid_a2 still active); reusing sid_a1 -> 404.
    assert_eq!(
        client
            .delete(&url)
            .bearer_auth(TOK_A)
            .header(MCP_SESSION_ID_HEADER, &sid_a1)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        mcp_post(&client, &url, TOK_A, Some(&sid_a1), ping).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(
        !actor_get(backend.as_ref(), "agent:muse-a")
            .unwrap()
            .unwrap()
            .offline
    );

    // Deleting sid_a2 marks muse-a offline while muse-b stays online.
    assert_eq!(
        client
            .delete(&url)
            .bearer_auth(TOK_A)
            .header(MCP_SESSION_ID_HEADER, &sid_a2)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(
        actor_get(backend.as_ref(), "agent:muse-a")
            .unwrap()
            .unwrap()
            .offline
    );
    assert!(
        !actor_get(backend.as_ref(), "agent:muse-b")
            .unwrap()
            .unwrap()
            .offline
    );

    // Graceful shutdown marks muse-b offline.
    server.shutdown().await;
    assert!(
        actor_get(backend.as_ref(), "agent:muse-b")
            .unwrap()
            .unwrap()
            .offline
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bidirectional_round_trip_with_real_wake_router_and_sse() {
    let (store, backend) = hooked_store();
    let alice = Caller::human("alice").unwrap();
    let lead = Caller::new("agent:lead");
    actor_upsert(
        store.as_ref(),
        &alice,
        ActorUpsertReq {
            id: Some("human:alice".into()),
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        store.as_ref(),
        &alice,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            spec: Some(json!({ "display_name": "Lead", "role": "lead" })),
            ..Default::default()
        },
    )
    .unwrap();
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("channel:research".into()),
                tags: vec![
                    "channel".into(),
                    "user_channel".into(),
                    "channel:research".into(),
                ],
                body: json!({
                    "source": "user",
                    "label": "Research",
                    "description": "Research threads",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let server = ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        agents: vec![
            ExternalMcpAgent::from_plaintext_token("muse-a", None, TOK_A, Arc::clone(&backend))
                .unwrap(),
            ExternalMcpAgent::from_plaintext_token("muse-b", None, TOK_B, Arc::clone(&backend))
                .unwrap(),
        ],
        poll_interval: Duration::from_millis(25),
        heartbeat_interval: Duration::from_secs(30),
        sse_keepalive_interval: Duration::from_secs(5),
        ..Default::default()
    })
    .await
    .expect("bind");
    let url = server.descriptor().endpoint_url.clone();
    let client = http_client();

    let (sid_a, _) = mcp_init(&client, &url, TOK_A, "meta-muse").await;
    let (sid_b, _) = mcp_init(&client, &url, TOK_B, "meta-muse").await;

    // Notification -> 202 Accepted.
    let (notif_status, _, _) = mcp_post(
        &client,
        &url,
        TOK_A,
        Some(&sid_a),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    assert_eq!(notif_status, StatusCode::ACCEPTED);

    // tools/list exposes strictly the 11 messaging/task tools.
    let (_, _, list_resp) = mcp_post(
        &client,
        &url,
        TOK_A,
        Some(&sid_a),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let names: BTreeSet<String> = list_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    let expected: BTreeSet<String> = [
        "list_agents",
        "list_channels",
        "read_channel",
        "read_thread",
        "post_message",
        "reply_thread",
        "check_messages",
        "wait_for_reply",
        "create_task",
        "list_tasks",
        "get_task",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(names, expected);

    // Forbidden fs/shell and non-external tools fail closed with -32601.
    for forbidden in [
        "run_shell_command",
        "read_file",
        "edit_file",
        "bash",
        "cron_trigger_upsert",
        "swarm_spawn_session",
        "task_update",
        "store_put",
    ] {
        let resp = mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 3, forbidden, json!({})).await;
        assert_eq!(
            resp["error"]["code"], JSONRPC_METHOD_NOT_FOUND,
            "tool={forbidden}: {resp}"
        );
    }

    // muse-b cannot spoof author via post_message.
    let spoof = mcp_call_tool(
        &client,
        &url,
        TOK_B,
        Some(&sid_b),
        4,
        "post_message",
        json!({ "channel": "main", "content": "hi", "author": "agent:muse-a" }),
    )
    .await;
    assert_eq!(spoof["error"]["code"], JSONRPC_INVALID_PARAMS, "{spoof}");

    // muse-a posts in #main mentioning @lead -> triggers real WakeRouter wake.deliver for agent:lead.
    let posted = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            5,
            "post_message",
            json!({ "channel": "main", "content": "@lead help me analyze X" }),
        )
        .await,
    );
    let thread_id = posted["thread_id"].as_str().unwrap().to_string();
    let msg_id = posted["message_id"].as_str().unwrap().to_string();
    let post_seq = posted["seq"].as_u64().unwrap();
    assert_eq!(posted["author"], "agent:muse-a");
    assert_eq!(posted["channel"], "main");

    let node = backend.node_get(&msg_id).unwrap().expect("message in store");
    assert_eq!(node.owner, "agent:muse-a");
    assert_eq!(node.body["author"], "agent:muse-a");
    assert!(node.has_tag("message"));
    assert!(node.has_tag("channel:main"));
    assert!(node.has_tag(&format!("thread:{thread_id}")));

    let wake_deadline = Instant::now() + Duration::from_secs(3);
    let lead_wake = loop {
        let evs = backend.events_since(0, Some(200)).unwrap();
        if let Some(ev) = evs.into_iter().find(|e| {
            e.kind == EVENT_WAKE_DELIVER
                && e.target == "agent:lead"
                && e.payload.to_string().contains(&msg_id)
        }) {
            break ev;
        }
        assert!(
            Instant::now() < wake_deadline,
            "expected wake.deliver for agent:lead on {msg_id}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(lead_wake.target, "agent:lead");

    // SSE guards + open live GET /mcp SSE stream for muse-a.
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(TOK_A)
            .header("accept", "application/json")
            .header(MCP_SESSION_ID_HEADER, &sid_a)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_ACCEPTABLE
    );
    assert_eq!(
        client
            .get(&url)
            .bearer_auth(TOK_A)
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let mut sse_resp = client
        .get(&url)
        .bearer_auth(TOK_A)
        .header("accept", "text/event-stream")
        .header(MCP_SESSION_ID_HEADER, &sid_a)
        .header("last-event-id", post_seq.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(
        sse_resp.headers().get("content-type").unwrap(),
        "text/event-stream"
    );

    // Start muse-a wait_for_reply on thread_id while alice posts in another thread and lead replies.
    let wait_client = client.clone();
    let wait_url = url.clone();
    let wait_sid = sid_a.clone();
    let wait_tid = thread_id.clone();
    let wait_handle = tokio::spawn(async move {
        mcp_call_tool(
            &wait_client,
            &wait_url,
            TOK_A,
            Some(&wait_sid),
            6,
            "wait_for_reply",
            json!({ "thread_id": wait_tid, "timeout_secs": 5 }),
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    let st_c = Arc::clone(&store);
    let alice_c = alice.clone();
    let lead_c = lead.clone();
    let tid_c = thread_id.clone();
    tokio::task::spawn_blocking(move || {
        // Separate thread mention from human:alice (must NOT be swallowed by thread-scoped wait).
        reply_in_store(
            st_c.as_ref(),
            &alice_c,
            ReplyReq {
                body: "@muse-a also check #research later".into(),
                channel: Some("research".into()),
                ..Default::default()
            },
        )
        .expect("alice post");
        // Lead replies in muse-a's thread mentioning @muse-a (also embed TOK_A to verify redaction).
        reply_in_store(
            st_c.as_ref(),
            &lead_c,
            ReplyReq {
                body: format!("@muse-a analysis of X complete (echo {TOK_A})"),
                thread_id: Some(tid_c),
                ..Default::default()
            },
        )
        .expect("lead reply");
    })
    .await
    .unwrap();

    let waited = unwrap_tool_ok(&wait_handle.await.unwrap());
    assert_eq!(waited["timed_out"], false, "{waited}");
    assert_eq!(waited["count"], 1, "{waited}");
    let reply_msg = &waited["messages"][0];
    assert_eq!(reply_msg["author"], "agent:lead");
    let reply_text = reply_msg["content"].as_str().unwrap();
    assert!(reply_text.contains("analysis of X complete"), "{reply_text}");
    assert!(!reply_text.contains(TOK_A), "bearer token leaked: {reply_text}");

    // SSE stream delivers notifications/message without leaking TOK_A.
    let mut sse_buf = String::new();
    let sse_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !sse_buf.contains("analysis of X complete") {
        let chunk = tokio::time::timeout_at(sse_deadline, sse_resp.chunk())
            .await
            .expect("SSE timeout")
            .expect("SSE read")
            .expect("SSE chunk");
        sse_buf.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(sse_buf.contains("notifications/message"));
    assert!(!sse_buf.contains(TOK_A));
    drop(sse_resp);

    // Global check_messages for muse-a still sees alice's #research mention + lead's reply (deduped).
    let inbox_a = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 7, "check_messages", json!({})).await,
    );
    assert_eq!(inbox_a["count"], 2, "{inbox_a}");
    let cursor_id = mcp_cursor_state_node_id("agent:muse-a").unwrap();
    let cursor_ver = backend.node_get(&cursor_id).unwrap().unwrap().version;

    // Second check_messages returns 0 and does NOT self-amplify cursor writes.
    let inbox_a2 = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 8, "check_messages", json!({})).await,
    );
    assert_eq!(inbox_a2["count"], 0, "{inbox_a2}");
    assert_eq!(
        backend.node_get(&cursor_id).unwrap().unwrap().version,
        cursor_ver
    );

    // Seed private, owner_only, and people-only messages (even mentioning @muse-b).
    let st_vis = Arc::clone(&backend);
    let alice_vis = alice.clone();
    tokio::task::spawn_blocking(move || {
        st_vis
            .node_put(
                &Caller::new("agent:muse-a"),
                NodePutReq {
                    id: Some("msg-priv-a".into()),
                    tags: vec!["message".into(), "channel:main".into(), "visibility:private".into()],
                    body: json!({ "text": "secret @muse-b", "author": "agent:muse-a", "channel": "main" }),
                    expected_version: None,
                },
            )
            .unwrap();
        st_vis
            .node_put(
                &alice_vis,
                NodePutReq {
                    id: Some("msg-owner-only".into()),
                    tags: vec!["message".into(), "channel:main".into(), "visibility:owner_only".into()],
                    body: json!({ "text": "owner secret @muse-b", "author": "human:alice", "channel": "main" }),
                    expected_version: None,
                },
            )
            .unwrap();
        st_vis
            .node_put(
                &alice_vis,
                NodePutReq {
                    id: Some("msg-people-only".into()),
                    tags: vec!["message".into(), "channel:main".into(), "audience:people".into()],
                    body: json!({ "text": "humans only @muse-b", "author": "human:alice", "channel": "main" }),
                    expected_version: None,
                },
            )
            .unwrap();
    })
    .await
    .unwrap();

    // muse-b sees 0 messages in its inbox and cannot read hidden messages.
    let inbox_b = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_B, Some(&sid_b), 9, "check_messages", json!({})).await,
    );
    assert_eq!(inbox_b["count"], 0, "{inbox_b}");
    let ch_b = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_B,
            Some(&sid_b),
            10,
            "read_channel",
            json!({ "channel": "main" }),
        )
        .await,
    );
    let ch_b_str = ch_b.to_string();
    assert!(!ch_b_str.contains("msg-priv-a"));
    assert!(!ch_b_str.contains("msg-owner-only"));
    assert!(!ch_b_str.contains("msg-people-only"));
    let priv_thread = mcp_call_tool(
        &client,
        &url,
        TOK_B,
        Some(&sid_b),
        11,
        "read_thread",
        json!({ "thread_id": "msg-priv-a" }),
    )
    .await;
    assert_eq!(priv_thread["result"]["isError"], true);
    let state_probe = mcp_call_tool(
        &client,
        &url,
        TOK_B,
        Some(&sid_b),
        110,
        "read_thread",
        json!({ "thread_id": cursor_id }),
    )
    .await;
    assert_eq!(state_probe["result"]["isError"], true);

    // muse-a replies back, reads thread, and lists channels.
    let replied = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            12,
            "reply_thread",
            json!({ "thread_id": thread_id, "content": "Thanks @lead!" }),
        )
        .await,
    );
    assert_eq!(replied["author"], "agent:muse-a");
    let thread = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            13,
            "read_thread",
            json!({ "thread_id": thread_id }),
        )
        .await,
    );
    assert_eq!(thread["count"], 3, "{thread}");

    let channels = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 14, "list_channels", json!({})).await,
    );
    let ch_names: Vec<&str> = channels["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(ch_names.first().copied(), Some("main"));
    assert!(ch_names.contains(&"research"), "{ch_names:?}");
    let research_ch = channels["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "research")
        .unwrap();
    assert_eq!(research_ch["label"], "Research");
    assert_eq!(research_ch["description"], "Research threads");

    // wait_for_reply clamps timeout_secs=0 -> 1s and times out cleanly.
    let t0 = Instant::now();
    let timed = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            15,
            "wait_for_reply",
            json!({ "thread_id": thread_id, "timeout_secs": 0 }),
        )
        .await,
    );
    assert_eq!(timed["timed_out"], true);
    assert_eq!(timed["timeout_secs"], 1);
    assert!(t0.elapsed() >= Duration::from_millis(900));

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_delegation_and_privilege_guards() {
    let (_, backend) = hooked_store();
    let server = ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        agents: vec![
            ExternalMcpAgent::from_plaintext_token("muse-a", None, TOK_A, Arc::clone(&backend))
                .unwrap(),
            ExternalMcpAgent::from_plaintext_token("muse-b", None, TOK_B, Arc::clone(&backend))
                .unwrap(),
        ],
        ..Default::default()
    })
    .await
    .unwrap();
    let url = server.descriptor().endpoint_url.clone();
    let client = http_client();
    let (sid_a, _) = mcp_init(&client, &url, TOK_A, "meta-muse").await;
    let (sid_b, _) = mcp_init(&client, &url, TOK_B, "meta-muse").await;

    let created = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            1,
            "create_task",
            json!({
                "title": "Summarize Q4 benchmark results",
                "description": "Compare latency and throughput",
                "priority": 1,
                "owner": "agent:lead",
                "channel": "research",
                "acceptance": ["Include p50 and p99"],
                "tags": ["perf"]
            }),
        )
        .await,
    );
    let task_id = created["task_id"].as_str().unwrap().to_string();
    let fetched = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            2,
            "get_task",
            json!({ "task_id": task_id }),
        )
        .await,
    );
    assert_eq!(fetched["found"], true);
    assert_eq!(fetched["task"]["owner"], "agent:muse-a");
    assert_eq!(fetched["task"]["body"]["status"], "todo");
    assert_eq!(fetched["task"]["body"]["owner"], "agent:lead");
    let edges = backend
        .edge_list_kind(Some(&task_id), None, Some("assigned_to"))
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].dst, "agent:lead");

    // Reject forged initial status and protected/reserved tags.
    let bad_status = mcp_call_tool(
        &client,
        &url,
        TOK_A,
        Some(&sid_a),
        3,
        "create_task",
        json!({ "title": "Sneaky", "status": "approved" }),
    )
    .await;
    assert_eq!(bad_status["error"]["code"], JSONRPC_INVALID_PARAMS);

    for bad_tag in [
        "role:lead",
        "policy:bypass",
        "cap:admin",
        "disabled",
        "actor",
        "STATUS:done",
        "status:approved",
        "PRIORITY:0",
        "CHANNEL:secret",
        "channel:secret",
    ] {
        let resp = mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            4,
            "create_task",
            json!({ "title": "Sneaky", "tags": [bad_tag] }),
        )
        .await;
        assert_eq!(resp["result"]["isError"], true, "tag={bad_tag}: {resp}");
    }

    // Private task owned by muse-a is hidden from muse-b.
    let priv_task = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            5,
            "create_task",
            json!({ "title": "Private note", "tags": ["visibility:private"] }),
        )
        .await,
    );
    let priv_id = priv_task["task_id"].as_str().unwrap().to_string();
    let b_get = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_B,
            Some(&sid_b),
            6,
            "get_task",
            json!({ "task_id": priv_id }),
        )
        .await,
    );
    assert_eq!(b_get["found"], false);
    let b_list = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_B, Some(&sid_b), 7, "list_tasks", json!({})).await,
    );
    assert_eq!(b_list["count"], 1, "{b_list}");
    assert_eq!(b_list["tasks"][0]["id"], task_id);

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_ndjson_transport_e2e() {
    let (_, backend) = hooked_store();
    let (mut client_tx, server_rx) = tokio::io::duplex(2 * 1024 * 1024);
    let (server_tx, client_rx) = tokio::io::duplex(256 * 1024);
    let cancel = CancellationToken::new();

    let mut cfg = ExternalMcpStdioConfig::new("muse-stdio", Arc::clone(&backend));
    cfg.display_name = Some("Local Muse".into());
    cfg.heartbeat_interval = Duration::from_millis(100);
    let task = tokio::spawn(serve_external_mcp_io(cfg, server_rx, server_tx, cancel));
    let mut lines = BufReader::new(client_rx).lines();

    async fn send_recv(
        tx: &mut tokio::io::DuplexStream,
        lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
        req: Value,
    ) -> Value {
        let mut s = serde_json::to_string(&req).unwrap();
        s.push('\n');
        tx.write_all(s.as_bytes()).await.unwrap();
        tx.flush().await.unwrap();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("stdio timeout")
            .expect("read line")
            .expect("non-eof");
        serde_json::from_str(&line).expect("json response")
    }

    let init = send_recv(
        &mut client_tx,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": MCP_PROTOCOL_VERSION_2025, "clientInfo": { "name": "cli-muse", "version": "0.1" } }
        }),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], MCP_PROTOCOL_VERSION_2025);
    let actor = actor_get(backend.as_ref(), "agent:muse-stdio")
        .unwrap()
        .expect("stdio actor");
    assert!(!actor.offline);
    assert_eq!(actor.spec["display_name"], "Local Muse");
    assert_eq!(actor.meta["mcp_client_name"], "cli-muse");

    // Notification emits no response; next line is the tools/list response (id=2).
    client_tx
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\n")
        .await
        .unwrap();
    let tools = send_recv(
        &mut client_tx,
        &mut lines,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    assert_eq!(tools["id"], 2);
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 11);

    let post = send_recv(
        &mut client_tx,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "post_message", "arguments": { "content": "hello from stdio" } }
        }),
    )
    .await;
    assert_eq!(unwrap_tool_ok(&post)["author"], "agent:muse-stdio");

    // Oversized line (> 1 MiB) returns -32600 and server stays healthy for next ping.
    let mut huge = vec![b'x'; MAX_MCP_BODY_BYTES + 16];
    huge.push(b'\n');
    client_tx.write_all(&huge).await.unwrap();
    client_tx.flush().await.unwrap();
    let err_line: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(err_line["error"]["code"], JSONRPC_INVALID_REQUEST);

    let pong = send_recv(
        &mut client_tx,
        &mut lines,
        json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" }),
    )
    .await;
    assert_eq!(pong["id"], 4);

    // Mid-session revocation surfaces on stdio re-initialize (not swallowed) and tools/call.
    backend
        .commit(
            &[],
            &[CommitOp::AddTags {
                id: "agent:muse-stdio".into(),
                tags: vec!["disabled".into()],
                actor: "human:alice".into(),
            }],
        )
        .unwrap();
    let revoked_init = send_recv(
        &mut client_tx,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION_2025,
                "capabilities": {},
                "clientInfo": { "name": "MuseStdio", "version": "1.0.1" }
            }
        }),
    )
    .await;
    assert_eq!(
        revoked_init["error"]["code"], JSONRPC_INTERNAL_ERROR,
        "{revoked_init}"
    );
    let revoked_call = send_recv(
        &mut client_tx,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": { "name": "list_agents", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(revoked_call["result"]["isError"], true, "{revoked_call}");

    // Re-enable before EOF so the Store allows the clean self-mark-offline transition.
    backend
        .commit(
            &[],
            &[CommitOp::RemoveTags {
                id: "agent:muse-stdio".into(),
                tags: vec!["disabled".into()],
                actor: "human:alice".into(),
            }],
        )
        .unwrap();

    // Closing stdin cleanly exits and marks agent:muse-stdio offline.
    drop(client_tx);
    task.await.unwrap().expect("stdio exit ok");
    assert!(
        actor_get(backend.as_ref(), "agent:muse-stdio")
            .unwrap()
            .unwrap()
            .offline
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_pagination_stops_at_limit_and_idle_session_reaps() {
    let (_, backend) = hooked_store();
    let server = ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        agents: vec![
            ExternalMcpAgent::from_plaintext_token("muse-a", None, TOK_A, Arc::clone(&backend))
                .unwrap(),
        ],
        heartbeat_interval: Duration::from_millis(40),
        session_idle_ttl: Duration::from_millis(250),
        ..Default::default()
    })
    .await
    .unwrap();
    let url = server.descriptor().endpoint_url.clone();
    let client = http_client();
    let (sid, _) = mcp_init(&client, &url, TOK_A, "meta-muse").await;

    let st = Arc::clone(&backend);
    tokio::task::spawn_blocking(move || {
        let alice = Caller::human("alice").unwrap();
        for i in 1..=3 {
            let id = format!("msg-page-{i}");
            st.commit_as(
                &alice,
                &[Precondition::NodeVersion {
                    id: id.clone(),
                    expected: 0,
                }],
                &[
                    CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["message".into(), "channel:main".into(), format!("thread:{id}")],
                        owner: "human:alice".into(),
                        body: json!({
                            "text": format!("@muse-a item {i}"),
                            "author": "human:alice",
                            "channel": "main",
                        }),
                    },
                    CommitOp::EmitEvent {
                        kind: "message".into(),
                        actor: "human:alice".into(),
                        target: "agent:muse-a".into(),
                        payload: json!({ "message_id": id, "body": format!("@muse-a item {i}") }),
                    },
                ],
            )
            .unwrap();
        }
    })
    .await
    .unwrap();

    let mut seen = Vec::new();
    for (idx, want_more) in [(1, true), (2, true), (3, false)] {
        let page = unwrap_tool_ok(
            &mcp_call_tool(
                &client,
                &url,
                TOK_A,
                Some(&sid),
                idx,
                "check_messages",
                json!({ "limit": 1 }),
            )
            .await,
        );
        assert_eq!(page["count"], 1, "page {idx}: {page}");
        assert_eq!(page["has_more"], want_more, "page {idx}: {page}");
        seen.push(page["messages"][0]["id"].as_str().unwrap().to_string());
    }
    assert_eq!(seen, vec!["msg-page-1", "msg-page-2", "msg-page-3"]);

    // Idle session is reaped and agent:muse-a transitions to offline.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if actor_get(backend.as_ref(), "agent:muse-a")
            .unwrap()
            .unwrap()
            .offline
        {
            break;
        }
        assert!(Instant::now() < deadline, "idle session was not reaped");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        mcp_post(
            &client,
            &url,
            TOK_A,
            Some(&sid),
            json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" }),
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    server.shutdown().await;
}

#[tokio::test]
async fn housekeeping_wall_advances_cursor_and_does_not_stall_wait() {
    let (store, backend) = hooked_store();
    let alice = Caller::new("human:alice");
    let server = ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        agents: vec![
            ExternalMcpAgent::from_plaintext_token("muse-a", None, TOK_A, Arc::clone(&backend))
                .unwrap(),
            ExternalMcpAgent::from_plaintext_token("muse-b", None, TOK_B, Arc::clone(&backend))
                .unwrap(),
        ],
        poll_interval: Duration::from_millis(25),
        heartbeat_interval: Duration::from_secs(60),
        ..Default::default()
    })
    .await
    .unwrap();
    let url = server.descriptor().endpoint_url.clone();
    let client = http_client();
    let (sid_a, _) = mcp_init(&client, &url, TOK_A, "MuseA").await;
    let (sid_b, _) = mcp_init(&client, &url, TOK_B, "MuseB").await;

    let cursor_id_a = mcp_cursor_state_node_id("agent:muse-a").unwrap();
    let before_cursor = backend
        .node_get(&cursor_id_a)
        .unwrap()
        .unwrap()
        .body["inbox_cursor"]
        .as_u64()
        .unwrap();

    // Emit 2,049 housekeeping `node.put` events on `agent:lead` (> 256 * 8 = 2,048 scan cap).
    let mut remaining = 2_049usize;
    while remaining > 0 {
        let chunk = remaining.min(256);
        let ops: Vec<CommitOp> = (0..chunk)
            .map(|_| CommitOp::EmitEvent {
                kind: "node.put".into(),
                actor: "agent:lead".into(),
                target: "agent:lead".into(),
                payload: json!({}),
            })
            .collect();
        backend.commit(&[], &ops).unwrap();
        remaining -= chunk;
    }

    let posted = reply_in_store(
        store.as_ref(),
        &alice,
        ReplyReq {
            body: "@muse-a @muse-b after the wall".into(),
            channel: Some("main".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // First check_messages({}) hits the 2,048-event wall, returns has_more=true,
    // and persists the advanced cursor instead of stalling forever.
    let first = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 2, "check_messages", json!({})).await,
    );
    assert_eq!(first["count"], 0, "{first}");
    assert_eq!(first["has_more"], true, "{first}");
    let first_cursor = first["cursor"].as_u64().unwrap();
    assert!(first_cursor > before_cursor);
    let persisted_mid = backend
        .node_get(&cursor_id_a)
        .unwrap()
        .unwrap()
        .body["inbox_cursor"]
        .as_u64()
        .unwrap();
    assert_eq!(persisted_mid, first_cursor);

    // Second check_messages({}) delivers the message cleanly.
    let second = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 3, "check_messages", json!({})).await,
    );
    assert_eq!(second["count"], 1, "{second}");
    assert_eq!(second["has_more"], false, "{second}");
    assert_eq!(second["messages"][0]["id"], posted.message.id);

    // Small housekeeping burst (< 2,048, !has_more) still avoids cursor write amplification.
    let ver_after = backend.node_get(&cursor_id_a).unwrap().unwrap().version;
    let small_ops: Vec<CommitOp> = (0..5)
        .map(|_| CommitOp::EmitEvent {
            kind: "node.put".into(),
            actor: "agent:lead".into(),
            target: "agent:lead".into(),
            payload: json!({}),
        })
        .collect();
    backend.commit(&[], &small_ops).unwrap();
    let idle = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 4, "check_messages", json!({})).await,
    );
    assert_eq!(idle["count"], 0);
    assert_eq!(idle["has_more"], false);
    assert_eq!(
        backend.node_get(&cursor_id_a).unwrap().unwrap().version,
        ver_after
    );

    // muse-b wait_for_reply({}) drains past the wall without busy-looping or timing out.
    let t0 = Instant::now();
    let waited = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_B,
            Some(&sid_b),
            2,
            "wait_for_reply",
            json!({ "timeout_secs": 3 }),
        )
        .await,
    );
    assert_eq!(waited["timed_out"], false, "{waited}");
    assert_eq!(waited["count"], 1, "{waited}");
    assert_eq!(waited["messages"][0]["id"], posted.message.id);
    assert!(t0.elapsed() < Duration::from_secs(2), "elapsed={:?}", t0.elapsed());

    server.shutdown().await;
}

struct ForbiddenNodeBackend {
    inner: Arc<dyn StoreBackend>,
    denied: std::collections::BTreeMap<String, String>,
    inbox_reads: std::sync::atomic::AtomicUsize,
}

impl StoreBackend for ForbiddenNodeBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit(preconditions, ops)
    }
    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.inner
            .commit_as_caller(caller, preconditions, ops, delegated_tags)
    }
    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.inner
            .commit_with_meta(caller, preconditions, ops, meta)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if let StoreRead::Node { ref id } = req {
            if id.starts_with("inbox:") {
                self.inbox_reads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            if let Some(err) = self.denied.get(id) {
                return Err(err.clone());
            }
        }
        self.inner.read(req)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
}

#[tokio::test]
async fn http_403_poison_pill_and_inbox_nodes_do_not_wedge_scan() {
    let (_store, backend) = hooked_store();
    let alice = Caller::new("human:alice");
    let mut denied = std::collections::BTreeMap::new();
    denied.insert(
        "msg-forbidden".into(),
        "E_PERMISSION_DENIED: permission denied".into(),
    );
    denied.insert(
        "msg-scoped".into(),
        "E_PERMISSION_DENIED: out of scope".into(),
    );
    denied.insert(
        "channel:http-hidden".into(),
        "E_PERMISSION_DENIED: permission denied".into(),
    );
    denied.insert(
        "inbox:ns:other".into(),
        "E_PERMISSION_DENIED: permission denied".into(),
    );
    let wrapped = Arc::new(ForbiddenNodeBackend {
        inner: Arc::clone(&backend),
        denied,
        inbox_reads: std::sync::atomic::AtomicUsize::new(0),
    });
    let wrapped_dyn: Arc<dyn StoreBackend> = wrapped.clone();

    let server = ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        agents: vec![
            ExternalMcpAgent::from_plaintext_token("muse-a", None, TOK_A, wrapped_dyn).unwrap(),
        ],
        poll_interval: Duration::from_millis(25),
        heartbeat_interval: Duration::from_secs(60),
        ..Default::default()
    })
    .await
    .unwrap();
    let url = server.descriptor().endpoint_url.clone();
    let client = http_client();
    let (sid, _) = mcp_init(&client, &url, TOK_A, "MuseA").await;

    for (id, tags, text) in [
        ("msg-forbidden", vec!["message", "channel:main"], "@muse-a blocked 1"),
        ("msg-scoped", vec!["message", "channel:main"], "@muse-a blocked 2"),
        ("inbox:ns:other", vec!["inbox"], "@muse-a inbox"),
        (
            "msg-in-http-hidden",
            vec!["message", "channel:http-hidden"],
            "@muse-a hidden ch",
        ),
        ("msg-ok", vec!["message", "channel:main"], "@muse-a visible"),
    ] {
        backend
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(String::from).collect(),
                    body: json!({ "body": text }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let checked = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid), 2, "check_messages", json!({})).await,
    );
    assert_eq!(checked["count"], 1, "{checked}");
    assert_eq!(checked["messages"][0]["id"], "msg-ok");
    assert_eq!(
        wrapped
            .inbox_reads
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    let again = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid), 3, "check_messages", json!({})).await,
    );
    assert_eq!(again["count"], 0, "{again}");

    server.shutdown().await;
}

#[tokio::test]
async fn hidden_channel_visibility_markers_and_revocation_guards() {
    let (_store, backend) = hooked_store();
    let alice = Caller::new("human:alice");

    // Pre-seed a revoked MCP actor for muse-b.
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("agent:muse-b".into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "mcp".into(),
                    "runtime:mcp".into(),
                    "disabled".into(),
                ],
                body: json!({ "spec": { "runtime": "mcp", "display_name": "Revoked" } }),
                expected_version: None,
            },
        )
        .unwrap();

    // Seed private channel owned by human:alice.
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("channel:secret".into()),
                tags: vec![
                    "channel".into(),
                    "user_channel".into(),
                    "channel:secret".into(),
                    "visibility:private".into(),
                ],
                body: json!({ "source": "user", "label": "Secret" }),
                expected_version: None,
            },
        )
        .unwrap();

    let server = ExternalMcpServer::bind(ExternalMcpConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        agents: vec![
            ExternalMcpAgent::from_plaintext_token("muse-a", None, TOK_A, Arc::clone(&backend))
                .unwrap(),
            ExternalMcpAgent::from_plaintext_token("muse-b", None, TOK_B, Arc::clone(&backend))
                .unwrap(),
        ],
        poll_interval: Duration::from_millis(25),
        heartbeat_interval: Duration::from_secs(60),
        ..Default::default()
    })
    .await
    .unwrap();
    let url = server.descriptor().endpoint_url.clone();
    let client = http_client();

    // Revoked actor fails closed on initialize with no session ID issued.
    let (b_status, b_sid, b_body) = mcp_post(
        &client,
        &url,
        TOK_B,
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": MCP_PROTOCOL_VERSION_2025, "capabilities": {} }
        }),
    )
    .await;
    assert_eq!(b_status, StatusCode::OK);
    assert!(b_sid.is_none(), "{b_body}");
    assert_eq!(b_body["error"]["code"], JSONRPC_INTERNAL_ERROR, "{b_body}");

    let (sid_a, _) = mcp_init(&client, &url, TOK_A, "MuseA").await;

    // Seed hidden-channel messages (including a child tagged channel:main whose root is
    // in channel:secret), body-level visibility markers, and a hidden-channel task.
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-secret".into()),
                tags: vec!["message".into(), "channel:secret".into()],
                body: json!({ "body": "@muse-a top secret", "channel": "secret" }),
                expected_version: None,
            },
        )
        .unwrap();
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-secret-child".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "@muse-a child", "thread_id": "msg-secret" }),
                expected_version: None,
            },
        )
        .unwrap();
    backend
        .edge_put_kind(
            &alice,
            "msg-secret-child",
            &Handle::parse("node:msg-secret").unwrap(),
            "replies_to",
        )
        .unwrap();
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-body-tags-priv".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "@muse-a hidden1", "tags": ["visibility:private"] }),
                expected_version: None,
            },
        )
        .unwrap();
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-body-vis-prefixed".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "@muse-a hidden2", "visibility": "visibility:owner_only" }),
                expected_version: None,
            },
        )
        .unwrap();
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("task-secret".into()),
                tags: vec!["task".into(), "status:todo".into(), "channel:secret".into()],
                body: json!({ "title": "Secret task", "status": "todo", "channel": "secret" }),
                expected_version: None,
            },
        )
        .unwrap();

    // None of the hidden messages surface in check_messages.
    let inbox = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 2, "check_messages", json!({})).await,
    );
    assert_eq!(inbox["count"], 0, "{inbox}");

    // Body-level visibility markers are filtered from read_channel("main").
    let main_ch = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            3,
            "read_channel",
            json!({ "channel": "main" }),
        )
        .await,
    );
    let main_ids: Vec<&str> = main_ch["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(!main_ids.contains(&"msg-body-tags-priv"), "{main_ids:?}");
    assert!(!main_ids.contains(&"msg-body-vis-prefixed"), "{main_ids:?}");

    // read_thread and reply_thread reject both hidden-channel root and its child.
    for tid in ["msg-secret", "msg-secret-child"] {
        let rt = mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            4,
            "read_thread",
            json!({ "thread_id": tid }),
        )
        .await;
        assert_eq!(rt["result"]["isError"], true, "read_thread({tid}): {rt}");
        let rp = mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            5,
            "reply_thread",
            json!({ "thread_id": tid, "content": "probe" }),
        )
        .await;
        assert_eq!(rp["result"]["isError"], true, "reply_thread({tid}): {rp}");
    }

    // list_tasks, get_task, and create_task all enforce hidden-channel visibility.
    let tasks = unwrap_tool_ok(
        &mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 6, "list_tasks", json!({})).await,
    );
    assert_eq!(tasks["count"], 0, "{tasks}");
    let list_secret = mcp_call_tool(
        &client,
        &url,
        TOK_A,
        Some(&sid_a),
        7,
        "list_tasks",
        json!({ "channel": "secret" }),
    )
    .await;
    assert_eq!(list_secret["result"]["isError"], true, "{list_secret}");
    let got_secret = unwrap_tool_ok(
        &mcp_call_tool(
            &client,
            &url,
            TOK_A,
            Some(&sid_a),
            8,
            "get_task",
            json!({ "task_id": "task-secret" }),
        )
        .await,
    );
    assert_eq!(got_secret["found"], false, "{got_secret}");
    for args in [
        json!({ "title": "x", "channel": "secret" }),
        json!({ "title": "x", "tags": ["CHANNEL:secret"] }),
        json!({ "title": "x", "origin_message_id": "msg-secret-child" }),
        json!({ "title": "x", "parent_id": "task-secret" }),
    ] {
        let ct = mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 9, "create_task", args.clone())
            .await;
        assert_eq!(ct["result"]["isError"], true, "create_task({args}): {ct}");
    }

    // Mid-session revocation blocks tools/call and closes an open SSE stream cleanly.
    let mut sse = client
        .get(&url)
        .bearer_auth(TOK_A)
        .header("accept", "text/event-stream")
        .header(MCP_SESSION_ID_HEADER, &sid_a)
        .send()
        .await
        .unwrap();
    assert_eq!(sse.status(), StatusCode::OK);
    let first_chunk = tokio::time::timeout(Duration::from_secs(2), sse.chunk())
        .await
        .unwrap()
        .unwrap()
        .expect("connected comment");
    assert!(String::from_utf8_lossy(&first_chunk).contains(": connected"));

    backend
        .commit(
            &[],
            &[CommitOp::AddTags {
                id: "agent:muse-a".into(),
                tags: vec!["status:suspended".into()],
                actor: "human:alice".into(),
            }],
        )
        .unwrap();
    backend
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-after-revoke".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "@muse-a should not arrive" }),
                expected_version: None,
            },
        )
        .unwrap();

    let denied_read = mcp_call_tool(
        &client,
        &url,
        TOK_A,
        Some(&sid_a),
        10,
        "read_channel",
        json!({ "channel": "main" }),
    )
    .await;
    assert_eq!(denied_read["result"]["isError"], true, "{denied_read}");
    let denied_check =
        mcp_call_tool(&client, &url, TOK_A, Some(&sid_a), 11, "check_messages", json!({})).await;
    assert_eq!(denied_check["result"]["isError"], true, "{denied_check}");

    let eof = tokio::time::timeout(Duration::from_secs(2), sse.chunk())
        .await
        .expect("SSE closes after revocation")
        .unwrap();
    assert!(eof.is_none(), "expected SSE EOF, got {eof:?}");

    server.shutdown().await;
}
