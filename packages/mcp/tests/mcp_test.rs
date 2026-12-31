//! Hermetic integration tests for `impromptu_mcp` (`packages/mcp/`).

mod fake_mcp_server;
mod image_test;
mod reconnect_test;
use axum::body::Body;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    Capability,
    EmitMsg,
    HelloParams,
    HelloReply,
    PluginPolicyConfig,
    ShutdownParams,
    ToolCallParams,
    ToolCallResult,
    ToolsListParams,
    ToolsListResult,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::tool::DoorClass;
use impromptu_mcp::config::{
    compute_backoff_delay_ms, validate_http_url, validate_resource_uri, McpConfig,
    McpReconnectConfig, McpServerConfig,
};
use impromptu_mcp::guard::{format_tool_result, truncate_utf8};
use impromptu_mcp::manager::door_for_tool;
use impromptu_mcp::protocol::{
    McpCallToolResult, McpContentBlock, McpToolAnnotations, McpToolInfo,
};
use impromptu_mcp::transport::read_bounded_line;
use impromptu_mcp::{build_mcp_plugin, McpManager, MCP_PLUGIN_TOML};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub(crate) fn write_executable(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn mcp_plugin_toml_passes_manifest_and_contract_checks() {
    use impromptu_core::contracts::{EntityScope, PluginGroupKind};
    use std::collections::BTreeSet;

    let dir = tempfile::tempdir().unwrap();
    let (spec, _) = parse_plugin_manifest_str(
        "mcp",
        dir.path(),
        MCP_PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        }),
    )
    .expect("mcp plugin.toml must parse cleanly");
    assert!(spec.allowed.allows(Capability::Tools));
    assert!(spec.allowed.allows(Capability::EventsEmit));
    assert!(spec.emit_allow.iter().all(|p| p != "*"));
    assert!(spec.consumes.is_empty(), "consumes={:?}", spec.consumes);
    assert!(spec.callbacks.is_empty(), "callbacks={:?}", spec.callbacks);
    assert!(spec.tables.is_empty(), "tables={:?}", spec.tables);
    assert!(!spec.groups.is_empty(), "mcp plugin.toml must declare [[groups]]");

    let emit_allow: BTreeSet<&str> = spec.emit_allow.iter().map(String::as_str).collect();
    let top_emits: BTreeSet<&str> = spec.emits.iter().map(String::as_str).collect();
    let top_lifecycle: BTreeSet<&str> = spec.lifecycle_emits.iter().map(String::as_str).collect();
    assert_eq!(top_emits, emit_allow);
    assert_eq!(top_lifecycle, top_emits, "every emitted topic must be a clean lifecycle emit");

    let manifest_tools: BTreeSet<&str> = spec.tools.iter().map(|t| t.name.as_str()).collect();
    let mut owned_tools = BTreeSet::new();
    for group in &spec.groups {
        assert_eq!(group.scope.as_deref(), Some("agent"));
        assert_eq!(EntityScope::parse_lossy(group.scope.as_deref()), EntityScope::Agent);
        assert_eq!(group.kind, Some(PluginGroupKind::Capability));
        assert!(group.requires.is_empty(), "unexpected requires={:?}", group.requires);
        assert!(group.on.is_empty(), "unexpected on={:?}", group.on);
        assert!(group.state_reads.is_empty() && group.state_writes.is_empty());
        for tool in &group.tools {
            assert!(manifest_tools.contains(tool.as_str()), "undeclared group tool {tool}");
            assert!(owned_tools.insert(tool.as_str()), "duplicate group tool owner {tool}");
        }
        let g_emits: BTreeSet<&str> = group.emits.iter().map(String::as_str).collect();
        let g_lifecycle: BTreeSet<&str> = group.lifecycle_emits.iter().map(String::as_str).collect();
        assert!(g_emits.is_subset(&emit_allow), "unpermitted emits={g_emits:?}");
        assert_eq!(g_emits, g_lifecycle, "non-lifecycle orphan emits in group '{}'", group.name);
    }
    assert_eq!(owned_tools, manifest_tools);
}

#[test]
fn config_enforces_tls_loopback_guard_and_validates_names() {
    assert!(validate_http_url("ok_https", "https://mcp.example.com/mcp", false).is_ok());
    assert!(validate_http_url("ok_loopback", "http://127.0.0.1:8080/mcp", false).is_ok());
    assert!(validate_http_url("ok_ipv6_loopback", "http://[::1]:8080/mcp", false).is_ok());
    assert!(validate_http_url("ok_localhost", "http://localhost:3000/mcp", false).is_ok());
    let err = validate_http_url("bad_http", "http://mcp.example.com/mcp", false).unwrap_err();
    assert!(err.contains("allow_insecure_http"), "err={err}");
    assert!(validate_http_url("override_http", "http://mcp.example.com/mcp", true).is_ok());

    for bad in ["bad server!", "a.b"] {
        let bad_name = McpConfig::from_plugin_value(&json!({
            "servers": {
                bad: { "url": "https://mcp.example.com/mcp" }
            }
        }))
        .unwrap_err();
        assert!(
            bad_name.contains("invalid MCP server name"),
            "err={bad_name}"
        );
    }
}

#[test]
fn door_for_tool_fails_closed_on_destructive_hint() {
    let srv_read = McpServerConfig {
        default_door: Some(DoorClass::Read),
        ..Default::default()
    };
    let destructive = McpToolInfo {
        name: "drop_all".into(),
        description: None,
        input_schema: None,
        annotations: Some(McpToolAnnotations {
            read_only_hint: Some(true),
            destructive_hint: Some(true),
        }),
    };
    assert_eq!(door_for_tool(&srv_read, &destructive), DoorClass::OneWay);

    let read_only = McpToolInfo {
        name: "list_all".into(),
        description: None,
        input_schema: None,
        annotations: Some(McpToolAnnotations {
            read_only_hint: Some(true),
            destructive_hint: Some(false),
        }),
    };
    assert_eq!(
        door_for_tool(&McpServerConfig::default(), &read_only),
        DoorClass::Read
    );
    assert_eq!(
        door_for_tool(
            &McpServerConfig::default(),
            &McpToolInfo {
                name: "mutate".into(),
                description: None,
                input_schema: None,
                annotations: None,
            }
        ),
        DoorClass::TwoWay
    );
}

#[tokio::test]
async fn stdio_line_reader_rejects_oversized_frame_without_oom() {
    let payload = "x".repeat(512);
    let mut reader = tokio::io::BufReader::new(std::io::Cursor::new(payload.as_bytes()));
    let err = read_bounded_line(&mut reader, 128).await.unwrap_err();
    assert!(err.contains("exceeded 128 byte limit"), "err={err}");

    let mut ok_reader = tokio::io::BufReader::new(std::io::Cursor::new(b"{\"ok\":true}\n"));
    let line = read_bounded_line(&mut ok_reader, 128)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(line, "{\"ok\":true}\n");
}

#[tokio::test]
async fn http_transport_rejects_redirects_with_policy_none() {
    let app = Router::new().route(
        "/mcp",
        post(|| async {
            Response::builder()
                .status(StatusCode::FOUND)
                .header(header::LOCATION, "http://example.com/steal")
                .body(Body::empty())
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mgr = McpManager::new().unwrap();
    let mut servers = BTreeMap::new();
    servers.insert(
        "redir".to_string(),
        McpServerConfig {
            url: Some(format!("http://{addr}/mcp")),
            ..Default::default()
        },
    );
    mgr.connect_all(McpConfig {
        servers,
        ..Default::default()
    })
    .await;
    let snaps = mgr.snapshots().await;
    assert_eq!(snaps.len(), 1);
    assert!(!snaps[0].connected);
    assert!(
        snaps[0].error.as_deref().unwrap_or("").contains("HTTP 302"),
        "expected HTTP 302 rejection without following redirect: {:?}",
        snaps[0].error
    );
    mgr.shutdown().await;
    srv_handle.abort();
}

#[test]
fn guard_truncates_multibyte_utf8_and_redacts_error_secrets() {
    let input = "🦀".repeat(200);
    let (out, truncated) = truncate_utf8(&input, 260);
    assert!(truncated);
    assert!(out.len() <= 260, "len={} > 260", out.len());
    assert!(out.contains("[mcp output truncated:"), "out={out}");

    // Caps smaller than the truncation notice itself must still stay <= max_bytes on a char boundary.
    assert_eq!(truncate_utf8("\0", 0), (String::new(), true));
    assert_eq!(truncate_utf8("🦀🦀", 5), ("🦀".to_string(), true));

    let err_res = McpCallToolResult {
        content: vec![McpContentBlock {
            kind: "text".into(),
            text: Some("boom: Authorization: Bearer supersecret_token_12345".into()),
            mime_type: None,
            uri: None,
            data: None,
            resource: None,
            extra: BTreeMap::new(),
        }],
        structured_content: None,
        is_error: true,
    };
    let err = format_tool_result(&err_res, 4096).unwrap_err();
    assert!(
        !err.contains("supersecret_token_12345"),
        "secret leaked in {err}"
    );
    assert!(err.contains("[REDACTED]"), "expected redaction in {err}");
}

#[tokio::test]
async fn stdio_mcp_end_to_end_via_plugin_builder_serve_io() {
    let dir = tempfile::tempdir().unwrap();
    let srv_sh = dir.path().join("fake_mcp.sh");
    write_executable(
        &srv_sh,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fake-stdio","version":"1.0"}}}\n' "$id"
      ;;
    *'"method":"notifications/initialized"'*)
      printf '{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{"reason":"ready"}}\n'
      ;;
    *'"method":"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"msg":{"type":"string"}}},"annotations":{"readOnlyHint":true}}]}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      pad="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"stdio-reply:%s%s"}]}}\n' "$id" "$pad" "$pad"
      ;;
    *'"method":"resources/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"resources":[{"uri":"mem://note","name":"note","mimeType":"text/plain"}]}}\n' "$id"
      ;;
    *'"method":"resources/read"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"contents":[{"uri":"mem://note","mimeType":"text/plain","text":"resource-body"}]}}\n' "$id"
      ;;
    *'"method":"prompts/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"prompts":[{"name":"greet","description":"Greet user"}]}}\n' "$id"
      ;;
    *'"method":"prompts/get"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"description":"Greeting","messages":[{"role":"user","content":{"type":"text","text":"hello from prompt"}}]}}\n' "$id"
      ;;
  esac
done
"#,
    );

    let (client_r, srv_w) = tokio::io::duplex(64 * 1024);
    let (srv_r, client_w) = tokio::io::duplex(64 * 1024);

    let mgr = McpManager::new().unwrap();
    let mgr_task = Arc::clone(&mgr);
    let plugin_task =
        tokio::spawn(async move { build_mcp_plugin(mgr_task).serve_io(srv_r, srv_w).await });

    let saw_tools_changed = Arc::new(AtomicBool::new(false));
    let saw_c = Arc::clone(&saw_tools_changed);
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |ev: EmitMsg| {
            let saw = Arc::clone(&saw_c);
            async move {
                if ev.kind == "mcp.tools_changed" {
                    saw.store(true, Ordering::Release);
                }
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(client_r), client_w, host_reg);

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                config: json!({
                    "max_output_bytes": 256,
                    "servers": {
                        "local": { "command": [srv_sh.to_string_lossy()] }
                    }
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(hello.methods.iter().any(|m| m.method == METHOD_TOOLS_LIST));
    assert!(hello.methods.iter().any(|m| m.method == METHOD_TOOLS_CALL));
    let echo_decl = hello
        .tools
        .iter()
        .find(|t| t.name == "mcp.local.echo")
        .expect("expected dynamic mcp.local.echo tool in HelloReply.tools");
    assert_eq!(
        echo_decl.door.as_deref(),
        Some(DoorClass::Read.as_str())
    );

    let listed: ToolsListResult = peer
        .call_typed(METHOD_TOOLS_LIST, &ToolsListParams {}, None, None)
        .await
        .unwrap();
    assert!(listed.tools.iter().any(|t| t.name == "mcp.local.echo"));

    let call_out: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp.local.echo".into(),
                args: json!({ "msg": "hi" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let call_text = call_out.text.as_deref().unwrap_or("");
    assert!(call_text.contains("stdio-reply:"));
    assert!(
        call_text.contains("[mcp output truncated:"),
        "expected output-size guard: {call_text}"
    );
    assert!(call_text.len() <= 256, "len={} > 256", call_text.len());

    let srvs: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_servers".into(),
                args: json!({}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(srvs
        .text
        .as_deref()
        .unwrap_or("")
        .contains("\"connected\": true"));

    let res_read: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_read_resource".into(),
                args: json!({ "server": "local", "uri": "mem://note" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res_read.text.as_deref(), Some("resource-body"));

    let prompt_get: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_get_prompt".into(),
                args: json!({ "server": "local", "name": "greet" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(prompt_get
        .text
        .as_deref()
        .unwrap_or("")
        .contains("hello from prompt"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !saw_tools_changed.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        saw_tools_changed.load(Ordering::Acquire),
        "expected mcp.tools_changed notification"
    );

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams {
                reason: "test".into(),
            })
            .unwrap(),
        )
        .await;
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(3), plugin_task).await;
    mgr.shutdown().await;
}

#[tokio::test]
async fn streamable_http_json_and_sse_with_pagination_and_session_id() {
    let saw_session = Arc::new(AtomicBool::new(false));
    let saw_sess_c = Arc::clone(&saw_session);
    let app = Router::new().route(
        "/mcp",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let saw_sess = Arc::clone(&saw_sess_c);
            async move {
                let method = body.get("method").and_then(Value::as_str).unwrap_or("");
                let id = body.get("id").and_then(Value::as_u64);
                if method == "initialize" {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("mcp-session-id", "sess-42")
                        .body(Body::from(
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2024-11-05",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "http-mcp", "version": "1.0" }
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap();
                }
                if headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) == Some("sess-42") {
                    saw_sess.store(true, Ordering::Release);
                }
                if method == "notifications/initialized" {
                    return Response::builder()
                        .status(StatusCode::ACCEPTED)
                        .body(Body::empty())
                        .unwrap();
                }
                if method == "tools/list" {
                    let cursor = body.pointer("/params/cursor").and_then(Value::as_str);
                    let res = if cursor.is_none() {
                        json!({
                            "tools": [{ "name": "ping", "description": "Page 1" }],
                            "nextCursor": "p2"
                        })
                    } else {
                        json!({
                            "tools": [{ "name": "sse_echo", "description": "Page 2 SSE" }]
                        })
                    };
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({ "jsonrpc": "2.0", "id": id, "result": res }).to_string(),
                        ))
                        .unwrap();
                }
                if method == "tools/call" {
                    let name = body
                        .pointer("/params/name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if name == "sse_echo" {
                        let sse = format!(
                            "event: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
                            json!({
                                "jsonrpc": "2.0",
                                "method": "notifications/resources/updated",
                                "params": { "uri": "mem://sse" }
                            }),
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "content": [{ "type": "text", "text": "from-sse" }] }
                            })
                        );
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap();
                    }
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "content": [{ "type": "text", "text": "pong" }] }
                            })
                            .to_string(),
                        ))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Body::empty())
                    .unwrap()
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let mgr = McpManager::new().unwrap();
    let mut rx = mgr.take_notification_rx().unwrap();
    let mut servers = BTreeMap::new();
    servers.insert(
        "web".to_string(),
        McpServerConfig {
            url: Some(format!("http://{addr}/mcp")),
            ..Default::default()
        },
    );
    mgr.connect_all(McpConfig {
        servers,
        ..Default::default()
    })
    .await;

    let decls = mgr.tool_decls().await;
    assert_eq!(decls.len(), 2, "expected paginated tools: {decls:?}");
    assert_eq!(
        mgr.call_tool("mcp.web.ping", json!({})).await.unwrap(),
        "pong"
    );
    assert_eq!(
        mgr.call_tool("mcp.web.sse_echo", json!({})).await.unwrap(),
        "from-sse"
    );
    assert!(
        saw_session.load(Ordering::Acquire),
        "expected Mcp-Session-Id propagation"
    );
    let note = rx
        .try_recv()
        .expect("expected SSE intermediate notification");
    assert_eq!(note.server, "web");
    assert_eq!(note.method, "notifications/resources/updated");

    mgr.shutdown().await;
    srv_handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_transport_shutdown_and_drop_reap_process_group_grandchildren() {
    use impromptu_mcp::config::McpServerConfig;
    use impromptu_mcp::transport::StdioTransport;

    fn is_live_non_zombie(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
            return !status.lines().any(|l| l.starts_with("State:\tZ"));
        }
        std::process::Command::new("sh")
            .args(["-c", &format!("kill -0 {pid} 2>/dev/null")])
            .status()
            .is_ok_and(|s| s.success())
    }

    async fn wait_for_pid(path: &std::path::Path) -> u32 {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(raw) = std::fs::read_to_string(path) {
                if let Ok(pid) = raw.trim().parse::<u32>() {
                    return pid;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for grandchild pid file {}",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait_for_exit(pid: u32) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while is_live_non_zombie(pid) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "detached grandchild pid {pid} survived process-group teardown"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    for (idx, via_shutdown) in [true, false].into_iter().enumerate() {
        let pid_file = tmp.path().join(format!("grandchild_{idx}.pid"));
        let cfg = McpServerConfig {
            command: vec![
                "sh".into(),
                "-c".into(),
                format!("sleep 60 & echo $! > '{}'; exec cat", pid_file.display()),
            ],
            ..McpServerConfig::default()
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let transport = StdioTransport::spawn("pgid-test", &cfg, tx).unwrap();
        let gpid = wait_for_pid(&pid_file).await;
        assert!(is_live_non_zombie(gpid));
        if via_shutdown {
            transport.shutdown().await;
        } else {
            drop(transport);
        }
        wait_for_exit(gpid).await;
    }
}

/// Subprocess entrypoint invoked ONLY by `FakeMcpStdioHarness`'s generated wrapper script.
#[test]
#[ignore]
fn fake_mcp_stdio_subprocess() {
    fake_mcp_server::run_fake_mcp_stdio_from_env();
}

#[tokio::test]
async fn fake_mcp_server_http_and_stdio_protocol_and_faults() {
    use fake_mcp_server::{FakeMcpConfig, FakeMcpFault, FakeMcpHttpServer};

    let srv = FakeMcpHttpServer::start(FakeMcpConfig {
        expected_bearer: Some("test-mcp-token".to_string()),
        sse_tool_calls: true,
        ..Default::default()
    })
    .await;

    // 1. Missing bearer token fails closed on connect.
    let bad_mgr = McpManager::new().unwrap();
    bad_mgr
        .connect_all(McpConfig {
            servers: BTreeMap::from([(
                "unauth".to_string(),
                McpServerConfig {
                    url: Some(srv.url.clone()),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        })
        .await;
    assert!(bad_mgr.tool_decls().await.is_empty());
    bad_mgr.shutdown().await;

    // 2. Authenticated Streamable-HTTP: paginated tools, SSE call + notification, resources, prompts.
    let mgr = McpManager::new().unwrap();
    let mut rx = mgr.take_notification_rx().unwrap();
    mgr.connect_all(McpConfig {
        servers: BTreeMap::from([(
            "fake".to_string(),
            McpServerConfig {
                url: Some(srv.url.clone()),
                headers: BTreeMap::from([(
                    "Authorization".to_string(),
                    "Bearer test-mcp-token".to_string(),
                )]),
                ..Default::default()
            },
        )]),
        ..Default::default()
    })
    .await;
    assert_eq!(mgr.tool_decls().await.len(), 2);
    assert_eq!(
        mgr.call_tool("mcp.fake.echo", json!({ "msg": "ping" }))
            .await
            .unwrap(),
        "echo:ping"
    );
    let note = rx.try_recv().expect("expected SSE notification");
    assert_eq!(note.method, "notifications/resources/updated");
    assert!(mgr.call_tool("mcp.fake.fail", json!({})).await.is_err());
    assert_eq!(mgr.list_resources("fake", None).await.unwrap().len(), 1);
    assert_eq!(
        mgr.read_resource("fake", "mem://readme").await.unwrap(),
        "fake-mcp-resource-body"
    );
    assert!(mgr.read_resource("fake", "mem://missing").await.is_err());
    assert_eq!(mgr.list_prompts("fake", None).await.unwrap().len(), 1);
    assert!(mgr
        .get_prompt("fake", "greet", Some(json!({ "who": "imp" })))
        .await
        .unwrap()
        .contains("hello imp"));

    // 3. Fault injection: JSON-RPC error, malformed JSON, HTTP 500.
    srv.enqueue_fault(FakeMcpFault::JsonRpcError {
        code: -32603,
        message: "injected internal error".to_string(),
    });
    assert!(mgr.call_tool("mcp.fake.echo", json!({})).await.is_err());

    srv.enqueue_fault(FakeMcpFault::MalformedJson);
    assert!(mgr.call_tool("mcp.fake.echo", json!({})).await.is_err());

    srv.enqueue_fault(FakeMcpFault::HttpStatus(
        StatusCode::INTERNAL_SERVER_ERROR,
        "boom".to_string(),
    ));
    assert!(mgr.call_tool("mcp.fake.echo", json!({})).await.is_err());

    assert!(srv.recorded().iter().any(|r| {
        r.method == "tools/call" && r.session_id.as_deref() == Some("fake-sess-1")
    }));
    mgr.shutdown().await;

    // 4. Pure-Rust stdio fake MCP server round-trip.
    #[cfg(unix)]
    {
        let tmp = tempfile::tempdir().unwrap();
        let stdio = fake_mcp_server::FakeMcpStdioHarness::new(tmp.path());
        let smgr = McpManager::new().unwrap();
        smgr.connect_all(McpConfig {
            servers: BTreeMap::from([(
                "local".to_string(),
                McpServerConfig {
                    command: vec![stdio.bin_path.to_string_lossy().into_owned()],
                    ..Default::default()
                },
            )]),
            ..Default::default()
        })
        .await;
        assert_eq!(
            smgr.call_tool("mcp.local.echo", json!({ "msg": "stdio" }))
                .await
                .unwrap(),
            "echo:stdio"
        );
        assert_eq!(
            smgr.read_resource("local", "mem://readme").await.unwrap(),
            "fake-mcp-resource-body"
        );
        smgr.shutdown().await;
        let methods = stdio.read_methods();
        assert!(methods.iter().any(|m| m == "initialize"));
        assert!(methods.iter().any(|m| m == "tools/call"));
    }
}

