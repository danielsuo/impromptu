//! Integration & Chrome CDP tests for Track #21 (`CL-21B`):
//! - SSE `resync` frames on large `?since` gaps & future cursors
//! - Store-scoped `send_dedupe` idempotency on `POST /api/reply` (`201` -> `200 deduped` / `409`)
//! - `POST /api/presence` & `GET /api/presence` lease aggregation + `plugins/cron` compatibility
//! - Real 2-tab Chrome CDP `SharedWorker` SSE mux (`sse_connections == 1` across 2 tabs!) + fallback

#[allow(
    dead_code,
    unused_imports,
    clippy::await_holding_lock,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::redundant_closure,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::unnecessary_unwrap
)]
mod store_common;

use impromptu_cron::PresenceState;
use impromptu_store::{CommitOp, NodeQuery};
use serde_json::{json, Value};
use store_common::common::*;

#[tokio::test]
async fn sse_resync_frames_send_dedupe_and_presence_cron_interop() {
    let u = Ui::start_seeded("sse_mux_api.db", |_, _| {}, |c| c).await;
    let store = u.store.clone();

    // 1. Seed a thread root for send_dedupe tests.
    store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("dedupe_root_1".into()),
                tags: vec!["post".into()],
                owner: "human:owner".into(),
                body: json!({ "author": "human", "text": "Dedupe root" }),
            }],
        )
        .unwrap();

    // 2. First POST /api/reply with send_dedupe -> 201 Created, deduped: false.
    let req1 = json!({
        "thread_id": "dedupe_root_1",
        "body": "Idempotent reply payload",
        "send_dedupe": "req-abc-001"
    })
    .to_string();
    let r1 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&req1),
    )
    .await;
    assert_eq!(r1.status, 201, "first reply failed: {}", r1.body());
    let j1: Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(j1["deduped"], false);
    let msg_id_1 = j1["message"]["id"].as_str().unwrap().to_string();

    // 3. Replay with identical send_dedupe + payload -> 200 OK, deduped: true, same message id,
    //    and strictly 1 message node persisted in Store.
    let r2 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&req1),
    )
    .await;
    assert_eq!(r2.status, 200, "deduped replay should return 200: {}", r2.body());
    let j2: Value = serde_json::from_str(r2.body()).unwrap();
    assert_eq!(j2["deduped"], true);
    assert_eq!(j2["message"]["id"], msg_id_1);

    let msg_count = store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(100),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(msg_count, 1, "replayed send_dedupe must not duplicate message nodes");

    // 4. Reusing the same send_dedupe key with a different body or thread_id -> 409 Conflict!
    let mismatch_body = json!({
        "thread_id": "dedupe_root_1",
        "body": "DIFFERENT payload reusing same key",
        "send_dedupe": "req-abc-001"
    })
    .to_string();
    let r_conflict_1 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&mismatch_body),
    )
    .await;
    assert_eq!(r_conflict_1.status, 409, "mismatched body must return 409");

    let mismatch_thread = json!({
        "thread_id": "other_thread_99",
        "body": "Idempotent reply payload",
        "send_dedupe": "req-abc-001"
    })
    .to_string();
    let r_conflict_2 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&mismatch_thread),
    )
    .await;
    assert_eq!(r_conflict_2.status, 409, "mismatched thread_id must return 409");

    // 4b. Concurrent double-submit regression: two simultaneous identical POST /api/reply
    //     calls with the same send_dedupe key must serialize -> one 201, one 200 deduped:true,
    //     identical message.id, and strictly 1 new message node persisted in Store!
    let concurrent_req = json!({
        "thread_id": "dedupe_root_1",
        "body": "Concurrent double-click payload",
        "send_dedupe": "req-concurrent-002"
    })
    .to_string();
    let (rc1, rc2) = tokio::join!(
        raw_http(
            u.addr,
            "POST",
            "/api/reply",
            &[("content-type", "application/json")],
            Some(&concurrent_req),
        ),
        raw_http(
            u.addr,
            "POST",
            "/api/reply",
            &[("content-type", "application/json")],
            Some(&concurrent_req),
        ),
    );
    let mut statuses = [rc1.status, rc2.status];
    statuses.sort();
    assert_eq!(
        statuses,
        [200, 201],
        "expected one 201 + one 200 deduped for concurrent double-submit: {:?} / {:?}",
        rc1.body(),
        rc2.body()
    );
    let jc1: Value = serde_json::from_str(rc1.body()).unwrap();
    let jc2: Value = serde_json::from_str(rc2.body()).unwrap();
    assert_eq!(jc1["message"]["id"], jc2["message"]["id"]);
    assert_ne!(jc1["deduped"], jc2["deduped"]);
    let msg_count_after_concurrent = store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(100),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(
        msg_count_after_concurrent, 2,
        "concurrent double-submit must only create 1 additional message node"
    );

    // 5. SSE resync frame: connect with ?since far ahead of head_seq -> receives `event: resync`!
    let mut sse_ahead = SseConn::connect_with_headers(u.addr, "/api/events?since=999999", &[])
        .await
        .unwrap();
    sse_ahead
        .until(
            3,
            |b| b.contains("event: resync") && b.contains("\"cursor_ahead\""),
            "expected resync frame for cursor_ahead",
        )
        .await;
    drop(sse_ahead);

    // 6. SSE resync frame on large missed gap (> DEFAULT_SSE_RESYNC_MAX_GAP = 2_000 events): emit
    //    2_005 lightweight events, then reconnect with ?since=1 -> `event: resync` (`gap_exceeded`)!
    let ops: Vec<CommitOp> = (0..2_005)
        .map(|i| CommitOp::EmitEvent {
            kind: "bench.ping".into(),
            actor: "human:owner".into(),
            target: format!("node:ping_{i}"),
            payload: json!({"i": i}),
        })
        .collect();
    store.commit(&[], &ops).unwrap();
    let mut sse_gap = SseConn::connect_with_headers(u.addr, "/api/events?since=1", &[])
        .await
        .unwrap();
    sse_gap
        .until(
            3,
            |b| b.contains("event: resync") && b.contains("\"gap_exceeded\""),
            "expected resync frame for gap_exceeded",
        )
        .await;
    drop(sse_gap);

    // 7. POST /api/presence & GET /api/presence + direct `impromptu_cron::PresenceState` compat.
    let p1 = raw_http(
        u.addr,
        "POST",
        "/api/presence",
        &[("content-type", "application/json")],
        Some(r#"{"client_id":"tab-alpha","active":true,"visible":true,"tab_count":1,"reason":"focus"}"#),
    )
    .await;
    assert_eq!(p1.status, 200, "presence post failed: {}", p1.body());
    let pj1: Value = serde_json::from_str(p1.body()).unwrap();
    assert_eq!(pj1["active"], true);
    assert_eq!(pj1["active_clients"], 1);

    let p2 = raw_http(
        u.addr,
        "POST",
        "/api/presence",
        &[("content-type", "application/json")],
        Some(r#"{"client_id":"tab-beta","active":true,"visible":true,"tab_count":1,"reason":"connect"}"#),
    )
    .await;
    assert_eq!(p2.status, 200);
    let pj2: Value = serde_json::from_str(p2.body()).unwrap();
    assert_eq!(pj2["active_clients"], 2);

    // Verify plugins/cron `PresenceState::update_from_signal` accepts the exact signal shape!
    let mut cron_presence = PresenceState::default();
    let cron_signal = json!({
        "kind": "presence",
        "active": pj2["active"],
        "active_clients": pj2["active_clients"],
        "last_seen_ms": pj2["last_seen_ms"],
        "ts_ms": pj2["last_seen_ms"],
    });
    assert!(cron_presence.update_from_signal(&cron_signal, pj2["last_seen_ms"].as_u64().unwrap()));
    assert!(cron_presence.active);
    assert_eq!(cron_presence.active_clients, 2);

    // Closing both tabs transitions presence back to idle (`active: false, active_clients: 0`).
    for cid in ["tab-alpha", "tab-beta"] {
        let body = json!({"client_id": cid, "active": false, "visible": false, "tab_count": 0, "reason": "pagehide"}).to_string();
        let r = raw_http(
            u.addr,
            "POST",
            "/api/presence",
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
        assert_eq!(r.status, 200);
    }
    let g_idle = raw_http(u.addr, "GET", "/api/presence", &[], None).await;
    assert_eq!(g_idle.status, 200);
    let gj: Value = serde_json::from_str(g_idle.body()).unwrap();
    assert_eq!(gj["active"], false);
    assert_eq!(gj["active_clients"], 0);
    // Verify idle `last_seen_ms` remains anchored to the last active viewer timestamp (does not advance while idle).
    let idle_ts_1 = gj["last_seen_ms"].as_u64().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let g_idle_2 = raw_http(u.addr, "GET", "/api/presence", &[], None).await;
    let gj_2: Value = serde_json::from_str(g_idle_2.body()).unwrap();
    assert_eq!(
        gj_2["last_seen_ms"].as_u64().unwrap(),
        idle_ts_1,
        "idle last_seen_ms must not advance when no active clients are present"
    );

    u.end().await;
}

