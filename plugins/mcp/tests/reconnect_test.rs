use super::*;

#[test]
fn resource_uri_validation_and_backoff_bounds() {
    assert_eq!(
        validate_resource_uri("  mem://notes/1  ").unwrap(),
        "mem://notes/1"
    );
    assert_eq!(
        validate_resource_uri("file:///tmp/a.txt").unwrap(),
        "file:///tmp/a.txt"
    );
    assert!(validate_resource_uri("").is_err());
    assert!(validate_resource_uri("no_scheme").is_err());
    assert!(validate_resource_uri("123:foo").is_err());
    assert!(validate_resource_uri("-:bar").is_err());
    assert!(validate_resource_uri("mem://bad\nuri").is_err());
    assert!(validate_resource_uri(&format!("mem://{}", "a".repeat(5000))).is_err());

    let policy = McpReconnectConfig {
        enabled: true,
        max_retries: 5,
        base_delay_ms: 100,
        max_delay_ms: 350,
        jitter_pct: 20,
    };
    let d0 = compute_backoff_delay_ms(0, &policy, 20);
    assert!((80..=120).contains(&d0), "d0={d0}");
    let d1 = compute_backoff_delay_ms(1, &policy, 40);
    assert!((160..=240).contains(&d1), "d1={d1}");
    let d2 = compute_backoff_delay_ms(2, &policy, 100);
    assert!((280..=350).contains(&d2), "d2={d2}");
    let d_huge = compute_backoff_delay_ms(99, &policy, 999);
    assert!((1..=350).contains(&d_huge), "d_huge={d_huge}");
}

#[tokio::test]
async fn stdio_subscribe_unsubscribe_drop_reconnect_and_resubscribe() {
    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("events.log");
    let srv_sh = dir.path().join("crash_mcp.sh");
    write_executable(
        &srv_sh,
        &format!(
            r#"#!/bin/sh
LOG="{}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      echo "INIT" >> "$LOG"
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2024-11-05","capabilities":{{"tools":{{}},"resources":{{"subscribe":true}}}},"serverInfo":{{"name":"crash-stdio","version":"1.0"}}}}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{{"name":"crash_once","description":"Drop connection"}}]}}}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      echo "CRASH" >> "$LOG"
      exit 1
      ;;
    *'"method":"resources/subscribe"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      uri=$(printf '%s' "$line" | sed -n 's/.*"uri":"\([^"]*\)".*/\1/p')
      echo "SUB:$uri" >> "$LOG"
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
      printf '{{"jsonrpc":"2.0","method":"notifications/resources/updated","params":{{"uri":"%s"}}}}\n' "$uri"
      ;;
    *'"method":"resources/unsubscribe"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      uri=$(printf '%s' "$line" | sed -n 's/.*"uri":"\([^"]*\)".*/\1/p')
      echo "UNSUB:$uri" >> "$LOG"
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
      ;;
  esac
done
"#,
            log_file.display()
        ),
    );

    let (client_r, srv_w) = tokio::io::duplex(64 * 1024);
    let (srv_r, client_w) = tokio::io::duplex(64 * 1024);

    let mgr = McpManager::new().unwrap();
    let mgr_task = Arc::clone(&mgr);
    let plugin_task =
        tokio::spawn(async move { build_mcp_plugin(mgr_task).serve_io(srv_r, srv_w).await });

    let updated_count = Arc::new(AtomicUsize::new(0));
    let reconnected = Arc::new(AtomicBool::new(false));
    let (upd_c, recon_c) = (Arc::clone(&updated_count), Arc::clone(&reconnected));
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |ev: EmitMsg| {
            let upd = Arc::clone(&upd_c);
            let rec = Arc::clone(&recon_c);
            async move {
                if ev.kind == "mcp.resource_updated" {
                    upd.fetch_add(1, Ordering::SeqCst);
                } else if ev.kind == "mcp.tools_changed"
                    && ev.payload["params"]["reconnected"] == true
                {
                    rec.store(true, Ordering::Release);
                }
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(client_r), client_w, host_reg);

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                config: json!({
                    "reconnect": {
                        "enabled": true,
                        "max_retries": 4,
                        "base_delay_ms": 20,
                        "max_delay_ms": 50,
                        "jitter_pct": 0
                    },
                    "servers": {
                        "local": {
                            "command": [srv_sh.to_string_lossy()],
                            "max_subscriptions": 1
                        }
                    }
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 1. Subscribe to `mem://doc1`.
    let sub_out: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_subscribe".into(),
                args: json!({ "server": "local", "uri": "mem://doc1" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(sub_out.text.as_deref().unwrap().contains("mem://doc1"));

    // Cap enforcement: 2nd distinct URI fails closed when `max_subscriptions = 1`.
    let cap_err = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_subscribe".into(),
                args: json!({ "server": "local", "uri": "mem://doc2" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(cap_err.message.contains("max subscription limit"), "{cap_err:?}");

    // Subscribe + unsubscribe roundtrip.
    let unsub_out: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_unsubscribe".into(),
                args: json!({ "server": "local", "uri": "mem://doc1" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(unsub_out.text.as_deref().unwrap().contains("\"unsubscribed\": true"));

    // Re-subscribe `mem://doc1` so reconnect will automatically re-subscribe it!
    let _: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp_subscribe".into(),
                args: json!({ "server": "local", "uri": "mem://doc1" }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();

    // Trigger unexpected stdio crash; tool call returns error, background reconnect restores session + subscription.
    let _ = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "mcp.local.crash_once".into(),
                args: json!({}),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap_err();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline
        && (!reconnected.load(Ordering::Acquire) || updated_count.load(Ordering::SeqCst) < 3)
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(reconnected.load(Ordering::Acquire), "expected reconnect event");
    assert!(
        updated_count.load(Ordering::SeqCst) >= 3,
        "expected initial + re-subscribe notifications, got {}",
        updated_count.load(Ordering::SeqCst)
    );

    let snaps = mgr.snapshots().await;
    assert!(snaps[0].connected);
    assert_eq!(snaps[0].subscribed_resources, vec!["mem://doc1"]);

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "test".into() }).unwrap(),
        )
        .await;
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(3), plugin_task).await;
    mgr.shutdown().await;

    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(log.matches("INIT").count() >= 2, "{log}");
    assert!(log.matches("SUB:mem://doc1").count() >= 3, "{log}");
    assert!(log.contains("UNSUB:mem://doc1"), "{log}");
}

#[tokio::test]
async fn http_reconnect_resubscribe_and_max_retries_fail_closed() {
    let down = Arc::new(AtomicBool::new(false));
    let sub_calls = Arc::new(AtomicUsize::new(0));
    let init_calls = Arc::new(AtomicUsize::new(0));
    let (down_c, sub_c, init_c) = (Arc::clone(&down), Arc::clone(&sub_calls), Arc::clone(&init_calls));

    let app = Router::new().route(
        "/mcp",
        post(move |Json(body): Json<Value>| {
            let down = Arc::clone(&down_c);
            let subs = Arc::clone(&sub_c);
            let inits = Arc::clone(&init_c);
            async move {
                if down.load(Ordering::Acquire) {
                    return Response::builder()
                        .status(StatusCode::SERVICE_UNAVAILABLE)
                        .body(Body::from("temporarily down"))
                        .unwrap();
                }
                let method = body.get("method").and_then(Value::as_str).unwrap_or("");
                let id = body.get("id").and_then(Value::as_u64);
                let result = match method {
                    "initialize" => {
                        inits.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "protocolVersion": "2024-11-05",
                            "capabilities": { "tools": {}, "resources": { "subscribe": true } },
                            "serverInfo": { "name": "http-rec", "version": "1.0" }
                        })
                    }
                    "notifications/initialized" => {
                        return Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap();
                    }
                    "tools/list" => json!({ "tools": [] }),
                    "resources/subscribe" => {
                        subs.fetch_add(1, Ordering::SeqCst);
                        json!({})
                    }
                    "resources/unsubscribe" => json!({}),
                    "resources/read" => json!({
                        "contents": [{ "uri": "mem://live", "mimeType": "text/plain", "text": "ok-after-reconnect" }]
                    }),
                    _ => json!({}),
                };
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("mcp-session-id", "sess-rec")
                    .body(Body::from(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()))
                    .unwrap()
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let mgr = McpManager::new().unwrap();
    let mut servers = BTreeMap::new();
    servers.insert(
        "http_srv".to_string(),
        McpServerConfig {
            url: Some(format!("http://{addr}/mcp")),
            reconnect: Some(McpReconnectConfig {
                enabled: true,
                max_retries: 2,
                base_delay_ms: 25,
                max_delay_ms: 50,
                jitter_pct: 0,
            }),
            ..Default::default()
        },
    );
    mgr.connect_all(McpConfig { servers, ..Default::default() }).await;
    mgr.subscribe_resource("http_srv", "mem://live").await.unwrap();
    assert_eq!(sub_calls.load(Ordering::SeqCst), 1);

    // 1. Outage -> recovery within retry budget -> auto re-subscribe & read succeeds.
    down.store(true, Ordering::Release);
    assert!(mgr.read_resource("http_srv", "mem://live").await.is_err());
    tokio::time::sleep(Duration::from_millis(15)).await;
    down.store(false, Ordering::Release);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let snaps = mgr.snapshots().await;
        if snaps[0].connected && sub_calls.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(init_calls.load(Ordering::SeqCst) >= 2);
    assert_eq!(sub_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        mgr.read_resource("http_srv", "mem://live").await.unwrap(),
        "ok-after-reconnect"
    );

    // 2. Permanent outage -> fail closed after `max_retries = 2` without spinning.
    down.store(true, Ordering::Release);
    assert!(mgr.read_resource("http_srv", "mem://live").await.is_err());
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline2 {
        let snaps = mgr.snapshots().await;
        if snaps[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("reconnect exhausted after 2 attempt(s)"))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let snaps = mgr.snapshots().await;
    assert!(!snaps[0].connected);
    assert_eq!(snaps[0].reconnect_attempts, 2);
    assert!(
        snaps[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("reconnect exhausted after 2 attempt(s)"),
        "{snaps:?}"
    );

    mgr.shutdown().await;
    srv_handle.abort();
}

#[tokio::test]
async fn concurrent_subscribe_enforces_cap_and_refresh_cancels_active_reconnect() {
    let down = Arc::new(AtomicBool::new(false));
    let sub_delay = Arc::new(AtomicBool::new(true));
    let (down_c, sub_delay_c) = (Arc::clone(&down), Arc::clone(&sub_delay));

    let app = Router::new().route(
        "/mcp",
        post(move |Json(body): Json<Value>| {
            let down = Arc::clone(&down_c);
            let slow_sub = Arc::clone(&sub_delay_c);
            async move {
                if down.load(Ordering::Acquire) {
                    return Response::builder()
                        .status(StatusCode::SERVICE_UNAVAILABLE)
                        .body(Body::from("down"))
                        .unwrap();
                }
                let method = body.get("method").and_then(Value::as_str).unwrap_or("");
                let id = body.get("id").and_then(Value::as_u64);
                let result = match method {
                    "initialize" => json!({
                        "protocolVersion": "2024-11-05",
                        "capabilities": { "tools": {}, "resources": { "subscribe": true } },
                        "serverInfo": { "name": "conc-srv", "version": "1.0" }
                    }),
                    "notifications/initialized" => {
                        return Response::builder().status(StatusCode::ACCEPTED).body(Body::empty()).unwrap();
                    }
                    "tools/list" => json!({ "tools": [] }),
                    "resources/subscribe" => {
                        if slow_sub.load(Ordering::Acquire) {
                            tokio::time::sleep(Duration::from_millis(40)).await;
                        }
                        json!({})
                    }
                    "resources/unsubscribe" => json!({}),
                    "resources/read" => json!({
                        "contents": [{ "uri": "mem://refreshed", "mimeType": "text/plain", "text": "healthy-after-refresh" }]
                    }),
                    _ => json!({}),
                };
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("mcp-session-id", "sess-conc")
                    .body(Body::from(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()))
                    .unwrap()
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let mgr = McpManager::new().unwrap();
    let mut servers = BTreeMap::new();
    servers.insert(
        "http_srv".to_string(),
        McpServerConfig {
            url: Some(format!("http://{addr}/mcp")),
            max_subscriptions: Some(1),
            reconnect: Some(McpReconnectConfig {
                enabled: true,
                max_retries: 3,
                base_delay_ms: 150,
                max_delay_ms: 300,
                jitter_pct: 0,
            }),
            ..Default::default()
        },
    );
    mgr.connect_all(McpConfig { servers, ..Default::default() }).await;

    // Concurrent subscribes when `max_subscriptions = 1`: at most 1 succeeds and subscriptions len <= 1.
    let (r1, r2) = tokio::join!(
        mgr.subscribe_resource("http_srv", "mem://one"),
        mgr.subscribe_resource("http_srv", "mem://two")
    );
    assert_eq!(
        usize::from(r1.is_ok()) + usize::from(r2.is_ok()),
        1,
        "exactly 1 concurrent subscribe may succeed: r1={r1:?}, r2={r2:?}"
    );
    let subs = mgr.subscriptions(Some("http_srv")).await;
    assert_eq!(subs.get("http_srv").map_or(0, Vec::len), 1, "{subs:?}");

    // Drop connection -> starts reconnect sleep (150ms); recover server and call `refresh` mid-reconnect.
    sub_delay.store(false, Ordering::Release);
    down.store(true, Ordering::Release);
    assert!(mgr.read_resource("http_srv", "mem://refreshed").await.is_err());
    tokio::time::sleep(Duration::from_millis(20)).await;
    down.store(false, Ordering::Release);
    let snaps = mgr.refresh(Some("http_srv")).await.unwrap();
    assert!(snaps[0].connected, "{snaps:?}");
    assert!(snaps[0].error.is_none(), "{snaps:?}");

    // Wait past the cancelled reconnect task's 150ms backoff; healthy refreshed server must remain connected.
    tokio::time::sleep(Duration::from_millis(220)).await;
    let snaps_after = mgr.snapshots().await;
    assert!(snaps_after[0].connected, "{snaps_after:?}");
    assert!(snaps_after[0].error.is_none(), "{snaps_after:?}");
    assert_eq!(
        mgr.read_resource("http_srv", "mem://refreshed").await.unwrap(),
        "healthy-after-refresh"
    );

    mgr.shutdown().await;
    srv_handle.abort();
}
