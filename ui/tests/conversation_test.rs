//! HTTP, validation, auth/CSRF, `/api/state`, and SSE tests for `/api/reply`.

use crate::common::*;
use impromptu_store::NodePutReq;
use impromptu_tape::{traces_db_path_for_store, TraceDb};

#[tokio::test]
async fn conversation_api_reply_query_state_and_sse() {
    let u = Ui::start_cfg("conv_api.db", |c| c).await;
    let human = impromptu_store::human_caller();
    u.store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-1".into()),
                tags: vec!["task".into()],
                body: json!({ "title": "Wire UI", "status": "open" }),
                ..Default::default()
            },
        )
        .unwrap();
    u.store
        .node_put(
            &human,
            NodePutReq {
                id: Some("thread-1".into()),
                tags: vec!["note".into()],
                body: json!({ "title": "Main thread" }),
                ..Default::default()
            },
        )
        .unwrap();

    // TraceDb entries must never leak into Conversation.
    let tdb = TraceDb::open(traces_db_path_for_store(&u.db)).unwrap();
    tdb.append("worker-1", 1, 0, "model.thought", json!({ "text": "internal thought" })).unwrap();
    tdb.append("worker-1", 1, 1, "tool.call", json!({ "name": "bash" })).unwrap();

    let mut sse = SseConn::ready(u.addr).await.unwrap();

    // Validation errors on /api/reply.
    let empty_err = u.req("POST", "/api/reply", Some(r#"{"body":"   "}"#), 400).await;
    assert_eq!(empty_err["ok"], false);
    u.req("POST", "/api/reply", Some(r#"{"body":"hi","extra":1}"#), 400).await;
    u.req("POST", "/api/reply", Some(r#"{"body":"hi","node_id":"missing-node"}"#), 404).await;
    u.req("POST", "/api/reply", Some(r#"{"body":"hi","store":"other.db"}"#), 400).await;

    // Cross-origin POST /api/reply must be blocked by CSRF middleware.
    let csrf =
        raw_http(u.addr, "POST", "/api/reply", &[("Origin", "https://evil.example")], Some(r#"{"body":"hi"}"#))
            .await;
    assert_eq!(csrf.status, 403);

    // Valid reply creates a message node, emits StoreEventKind::Message, and preserves TraceDb separation.
    let r1 = u
        .req(
            "POST",
            "/api/reply",
            Some(r#"{"body":"Hello team","thread_id":"thread-1","node_id":"task-1","to":["worker-1"]}"#),
            201,
        )
        .await;
    assert_eq!(r1["ok"], true);
    assert!(r1["message"]["tags"].as_array().unwrap().iter().any(|t| t == "message"));
    assert_eq!(r1["conversation_message"]["body"], "Hello team");
    assert_eq!(r1["conversation_message"]["author"], "human");
    assert_eq!(r1["conversation_message"]["thread_id"], "thread-1");
    assert_eq!(r1["conversation_message"]["node_id"], "task-1");
    assert_eq!(r1["conversation_message"]["to"], json!(["agent:worker-1"]));
    assert_eq!(r1["event"]["kind"], "message");

    // SSE receives store_event (kind=message) + refresh, without trace_delta.
    let sse_buf = sse
        .until(
            2,
            |b| b.contains("event: store_event") && b.contains("\"kind\":\"message\"") && b.contains("Hello team"),
            "store_event message",
        )
        .await;
    assert!(!sse_buf.contains("event: trace_delta"));

    // Second message without thread/node.
    u.req("POST", "/api/reply", Some(r#"{"body":"General ping","to":["role:lead"]}"#), 201).await;

    // /api/state exposes conversation cleanly without internal TraceDb entries.
    let st = u.req("GET", "/api/state", None, 200).await;
    let conv = st["conversation"].as_array().unwrap();
    assert_eq!(conv.len(), 2);
    assert_eq!(conv[0]["body"], "Hello team");
    assert_eq!(conv[0]["thread_id"], "thread-1");
    assert_eq!(conv[0]["node_id"], "task-1");
    assert_eq!(conv[1]["body"], "General ping");
    assert_eq!(conv[1]["to"], json!(["role:lead"]));
    let conv_str = serde_json::to_string(conv).unwrap();
    assert!(!conv_str.contains("internal thought"));
    assert!(!conv_str.contains("model.thought"));
}

#[tokio::test]
async fn conversation_routes_require_auth_when_remote_token_configured() {
    let u = Ui::start_cfg("conv_auth.db", |mut c| {
        c.allow_remote = true;
        c.auth_token = Some("conv-secret-token".into());
        c
    })
    .await;

    let unauth_get = raw_http(u.addr, "GET", "/api/state", &[], None).await;
    assert_eq!(unauth_get.status, 401);

    let unauth_post =
        raw_http(u.addr, "POST", "/api/reply", &[], Some(r#"{"body":"hi"}"#)).await;
    assert_eq!(unauth_post.status, 401);

    let auth = [("Authorization", "Bearer conv-secret-token")];
    let ok_post =
        raw_http(u.addr, "POST", "/api/reply", &auth, Some(r#"{"body":"authed hello"}"#)).await;
    assert_eq!(ok_post.status, 201);

    let ok_get = raw_http(u.addr, "GET", "/api/state", &auth, None).await;
    assert_eq!(ok_get.status, 200);
    assert!(ok_get.body().contains("authed hello"));
}

#[tokio::test]
async fn viewer_username_bootstrap_header_override_and_wake_router_human_post() {
    let u = Ui::start_cfg("viewer_user.db", |mut c| {
        c.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
        c.with_human_user("cfguser")
    })
    .await;

    // 1. Default shell, /api/state, and /api/ui/plugins expose configured user_name + viewer.
    let shell_default = raw_http(u.addr, "GET", "/", &[], None).await;
    assert_eq!(shell_default.status, 200);
    assert!(
        shell_default
            .body()
            .contains(r#"<meta name="imp-user-name" content="cfguser">"#),
        "expected imp-user-name meta in shell HTML: {}",
        &shell_default.body()[..shell_default.body().len().min(800)]
    );
    assert!(shell_default.body().contains(r#""user_name":"cfguser""#));

    let st_default = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_default["user_name"], "cfguser");
    assert_eq!(st_default["viewer"]["user_name"], "cfguser");
    assert_eq!(st_default["viewer"]["principal"], "human:cfguser");

    let pl_default = u.req("GET", "/api/mvp/plugins", None, 200).await;
    assert_eq!(pl_default["user_name"], "cfguser");
    assert_eq!(pl_default["viewer"]["user_name"], "cfguser");

    // 2. Authenticated/proxy request header overrides configured user & OS $USER and strips @domain.
    let proxy_hdrs = [("X-Forwarded-User", "  Jdoe@example.com  ")];
    let shell_hdr = raw_http(u.addr, "GET", "/", &proxy_hdrs, None).await;
    assert_eq!(shell_hdr.status, 200);
    assert!(
        shell_hdr
            .body()
            .contains(r#"<meta name="imp-user-name" content="jdoe" data-source="header">"#),
        "expected header-sourced imp-user-name meta"
    );
    assert!(shell_hdr.body().contains(r#""user_name":"jdoe""#));

    let st_hdr = raw_http(u.addr, "GET", "/api/state", &proxy_hdrs, None).await;
    assert_eq!(st_hdr.status, 200);
    let st_hdr_json: serde_json::Value = serde_json::from_str(st_hdr.body()).unwrap();
    assert_eq!(st_hdr_json["user_name"], "jdoe");
    assert_eq!(st_hdr_json["viewer"]["user_name"], "jdoe");
    assert_eq!(st_hdr_json["viewer"]["principal"], "human:jdoe");

    // 3. Human message committed via /api/commit with body.author="human:jdoe" keeps a canonical
    //    `human:*` owner/principal so WakeRouter still delivers `human_post` wakes to channel lead.
    let now = epoch_ms();
    let commit_body = json!({
        "ops": [
            {
                "PutNode": {
                    "id": "msg-jdoe-1",
                    "tags": ["message"],
                    "body": {
                        "body": "Hello from jdoe",
                        "author": "human:jdoe",
                        "channel": "main",
                        "created_at": now
                    }
                }
            }
        ]
    })
    .to_string();
    let commit_resp = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &[("content-type", "application/json"), ("x-forwarded-user", "jdoe@example.com")],
        Some(&commit_body),
    )
    .await;
    assert_eq!(commit_resp.status, 200, "commit failed: {}", commit_resp.body());
    let node = u.store.node_get("msg-jdoe-1").unwrap().unwrap();
    assert!(impromptu_store::is_human_principal(&node.owner), "owner={}", node.owner);
    assert_eq!(node.body["author"], "human:jdoe");
    assert!(impromptu_store::is_human_principal(node.body["author"].as_str().unwrap()));

    // Verify WakeRouter recognizes the committed principal + body as a `human_post` and wakes `lead`.
    let hook_store = impromptu_store::in_memory_store();
    impromptu_swarm::configure_swarm_store(&hook_store);
    hook_store.install_hook_plugin(&impromptu_swarm::WakeRouter::default()).unwrap();
    hook_store
        .install_hook_plugin(&impromptu_swarm::AttentionCap {
            enabled: true,
            window_ms: 0,
            max_open_ideas_per_scope: 20,
            deliver_leading_edge: true,
        })
        .unwrap();
    let admin = impromptu_store::Caller::human("admin").unwrap();
    impromptu_swarm::actor_upsert(
        &hook_store,
        &admin,
        impromptu_swarm::ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    hook_store
        .node_put(
            &impromptu_store::Caller::new(node.owner.clone()),
            impromptu_store::NodePutReq {
                id: Some("msg-jdoe-wake".into()),
                tags: vec!["message".into()],
                body: node.body.clone(),
                expected_version: None,
            },
        )
        .unwrap();
    let evs = hook_store.events_since(0, None).unwrap();
    let lead_woke = evs.iter().any(|ev| {
        ev.kind == impromptu_swarm::EVENT_WAKE_DELIVER
            && ev.target == "agent:lead"
            && ev.payload["reason"].as_str() == Some("human_post")
    });
    assert!(
        lead_woke,
        "expected WakeRouter to deliver human_post wake to agent:lead; evs={evs:?}"
    );
}
