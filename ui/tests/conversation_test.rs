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
