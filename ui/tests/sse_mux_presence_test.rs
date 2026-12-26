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

fn parse_sse_store_events(buf: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut cur_event = "";
    for raw in buf.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(ev) = line.strip_prefix("event:") {
            cur_event = ev.trim();
        } else if let Some(data) = line.strip_prefix("data:") {
            if cur_event == "store_event" {
                if let Ok(v) = serde_json::from_str::<Value>(data.trim()) {
                    out.push(v);
                }
            }
        } else if line.is_empty() {
            cur_event = "";
        }
    }
    out
}

#[tokio::test]
async fn sse_multi_client_live_fanout_and_last_event_id_catchup() {
    // Use a very long fallback poll interval so assertions prove immediate push fan-out,
    // not periodic polling.
    let u = Ui::start_seeded("sse_multi_client_fanout.db", |_, _| {}, |mut c| {
        c.poll_ms = 60_000;
        c
    })
    .await;
    let init_meta = u.store.sync_meta().unwrap();

    // Two independent SSE sessions (e.g. mobile A and desktop B; no SharedWorker).
    let mut mobile = SseConn::connect(u.addr, "/api/events?stores=default").await.unwrap();
    let mut desktop = SseConn::connect(u.addr, "/api/events?stores=default").await.unwrap();
    for (name, conn) in [("mobile", &mut mobile), ("desktop", &mut desktop)] {
        let hdrs = conn.headers.to_ascii_lowercase();
        assert!(
            hdrs.contains("cache-control: no-cache, no-transform"),
            "{name} SSE missing no-cache, no-transform header:\n{}",
            conn.headers
        );
        assert!(
            hdrs.contains("x-accel-buffering: no"),
            "{name} SSE missing x-accel-buffering: no header:\n{}",
            conn.headers
        );
        conn.until(3, |b| b.contains("event: ready"), "expected ready frame").await;
    }

    let addr = u.addr;
    let post_json = |method: &'static str, path: String, body: Option<Value>| async move {
        let encoded = body.map(|v| v.to_string());
        raw_http(
            addr,
            method,
            &path,
            &[("content-type", "application/json")],
            encoded.as_deref(),
        )
        .await
    };

    // 1. POST /api/node (create + update).
    let r_create = post_json(
        "POST",
        "/api/node".into(),
        Some(json!({"id": "cross-task-1", "tags": ["task"], "body": {"title": "v1"}})),
    )
    .await;
    assert_eq!(r_create.status, 201, "create node: {}", r_create.body());
    let r_upd = post_json(
        "POST",
        "/api/node".into(),
        Some(json!({"id": "cross-task-1", "tags": ["task"], "body": {"title": "v2"}, "expected_version": 1})),
    )
    .await;
    assert_eq!(r_upd.status, 200, "update node: {}", r_upd.body());

    // 2. POST /api/tags/apply (add + remove).
    let r_tag_add = post_json(
        "POST",
        "/api/tags/apply".into(),
        Some(json!({"node_id": "cross-task-1", "add": ["urgent"]})),
    )
    .await;
    assert_eq!(r_tag_add.status, 200, "tag add: {}", r_tag_add.body());
    let r_tag_rm = post_json(
        "POST",
        "/api/tags/apply".into(),
        Some(json!({"node_id": "cross-task-1", "remove": ["urgent"]})),
    )
    .await;
    assert_eq!(r_tag_rm.status, 200, "tag remove: {}", r_tag_rm.body());

    // 3. POST & DELETE /api/edge (including untyped edge).
    let r_edge_put = post_json(
        "POST",
        "/api/edge".into(),
        Some(json!({"src": "cross-task-1", "dst": "agent:worker1", "kind": "assigned_to"})),
    )
    .await;
    assert_eq!(r_edge_put.status, 201, "edge put: {}", r_edge_put.body());
    let r_edge_del = post_json(
        "DELETE",
        "/api/edge".into(),
        Some(json!({"src": "cross-task-1", "dst": "agent:worker1", "kind": "assigned_to"})),
    )
    .await;
    assert_eq!(r_edge_del.status, 200, "edge del: {}", r_edge_del.body());

    // 4. POST /api/commit (goal node) + POST /api/reply (message) + POST /api/nodes/{id}/reactions.
    let r_commit = post_json(
        "POST",
        "/api/commit".into(),
        Some(json!({
            "client_op_id": "cross-op-1",
            "preconditions": [],
            "ops": [{
                "PutNode": {
                    "id": "cross-goal-1",
                    "tags": ["goal"],
                    "body": {"title": "Live sync"}
                }
            }]
        })),
    )
    .await;
    assert_eq!(r_commit.status, 200, "commit: {}", r_commit.body());
    let r_reply = post_json(
        "POST",
        "/api/reply".into(),
        Some(json!({"thread_id": "cross-goal-1", "body": "hello from mobile"})),
    )
    .await;
    assert_eq!(r_reply.status, 201, "reply: {}", r_reply.body());
    let reply_id = serde_json::from_str::<Value>(r_reply.body()).unwrap()["message"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r_rx = post_json(
        "POST",
        format!("/api/nodes/{reply_id}/reactions"),
        Some(json!({"reaction": "👍"})),
    )
    .await;
    assert_eq!(r_rx.status, 200, "reaction: {}", r_rx.body());

    // 5. DELETE /api/nodes/{id}.
    let r_del = post_json("DELETE", "/api/nodes/cross-task-1".into(), None).await;
    assert_eq!(r_del.status, 200, "delete node: {}", r_del.body());

    let head_after_live = u.store.sync_meta().unwrap().head_seq;
    assert!(head_after_live > init_meta.head_seq);

    // Both independent sessions must receive every single event immediately (well below 60s poll).
    let expected_kinds = [
        "node.put",
        "node.tags_added",
        "node.tags_removed",
        "edge.put",
        "edge.deleted",
        "table.put",
        "node.deleted",
    ];
    for (name, conn) in [("mobile", &mut mobile), ("desktop", &mut desktop)] {
        conn.until(
            3,
            |b| {
                parse_sse_store_events(b)
                    .last()
                    .and_then(|v| v["seq"].as_u64())
                    .is_some_and(|s| s >= head_after_live)
            },
            &format!("{name} did not receive live fan-out up to seq {head_after_live}"),
        )
        .await;
        let evs = parse_sse_store_events(&conn.buf);
        let seqs: Vec<u64> = evs.iter().filter_map(|v| v["seq"].as_u64()).collect();
        let expected_seqs: Vec<u64> = ((init_meta.head_seq + 1)..=head_after_live).collect();
        assert_eq!(seqs, expected_seqs, "{name} missed or duplicated seqs");
        for kind in expected_kinds {
            assert!(
                evs.iter().any(|v| v["kind"].as_str() == Some(kind)),
                "{name} missing event kind {kind} in {evs:?}"
            );
        }
        assert!(
            evs.iter().any(|v| v["payload"]["id"].as_str() == Some(reply_id.as_str())),
            "{name} missing reply message event"
        );
    }

    // 6. Disconnect mobile, write two more mutations from desktop, then verify:
    //    (a) `since_seq` query replays strictly missed events in order,
    //    (b) `Last-Event-ID` advances a stale `cursors=` single-store query (no duplicates),
    //    (c) `Last-Event-ID` advances a stale `since=` query (no duplicates),
    //    (d) conflicting `since` and `since_seq` returns 400.
    let live_meta = u.store.sync_meta().unwrap();
    drop(mobile);
    let r_m1 = post_json(
        "POST",
        "/api/node".into(),
        Some(json!({"id": "missed-1", "tags": ["note"], "body": {"n": 1}})),
    )
    .await;
    assert_eq!(r_m1.status, 201, "missed-1: {}", r_m1.body());
    let r_m2 = post_json(
        "POST",
        "/api/node".into(),
        Some(json!({"id": "missed-2", "tags": ["note"], "body": {"n": 2}})),
    )
    .await;
    assert_eq!(r_m2.status, 201, "missed-2: {}", r_m2.body());
    let head_final = u.store.sync_meta().unwrap().head_seq;
    let expected_missed: Vec<u64> = ((head_after_live + 1)..=head_final).collect();
    assert!(expected_missed.len() >= 2, "expected >= 2 missed events, got {expected_missed:?}");

    let last_id_str = head_after_live.to_string();
    let stale_cursor_url = format!(
        "/api/events?stores=default&cursors=default.{}.{}@{}",
        live_meta.store_uid, init_meta.head_seq, live_meta.schema_version
    );
    let since_seq_url = format!("/api/events?stores=default&since_seq={head_after_live}");
    let stale_since_url = format!("/api/events?stores=default&since={}", init_meta.head_seq);
    for (label, path, hdrs) in [
        ("since_seq", since_seq_url.as_str(), &[][..]),
        ("cursors+Last-Event-ID", stale_cursor_url.as_str(), &[("Last-Event-ID", last_id_str.as_str())][..]),
        ("since+Last-Event-ID", stale_since_url.as_str(), &[("Last-Event-ID", last_id_str.as_str())][..]),
    ] {
        let mut rec = SseConn::connect_with_headers(u.addr, path, hdrs).await.unwrap();
        rec.until(
            3,
            |b| {
                parse_sse_store_events(b)
                    .last()
                    .and_then(|v| v["seq"].as_u64())
                    .is_some_and(|s| s >= head_final)
            },
            &format!("{label} did not replay up to {head_final}"),
        )
        .await;
        let rec_evs = parse_sse_store_events(&rec.buf);
        let seqs: Vec<u64> = rec_evs
            .iter()
            .filter_map(|v| v["seq"].as_u64())
            .collect();
        assert_eq!(seqs, expected_missed, "{label} replayed unexpected seqs");
        for id in ["missed-1", "missed-2"] {
            assert!(
                rec_evs.iter().any(|v| v["payload"]["id"].as_str() == Some(id)),
                "{label} missing replayed node {id} in {rec_evs:?}"
            );
        }
    }

    let conflict = raw_http(u.addr, "GET", "/api/events?since=1&since_seq=2", &[], None).await;
    assert_eq!(conflict.status, 400, "conflicting since/since_seq: {}", conflict.body());

    // 7. Burst > 128 writes (exceeding old bounded wake_tx capacity) still drains completely on desktop.
    for i in 0..160 {
        u.store
            .commit(
                &[],
                &[CommitOp::EmitEvent {
                    kind: "burst.tick".into(),
                    actor: "human:owner".into(),
                    target: format!("node:b_{i}"),
                    payload: json!({"i": i}),
                }],
            )
            .unwrap();
    }
    let head_burst = u.store.sync_meta().unwrap().head_seq;
    desktop
        .until(
            3,
            |b| {
                parse_sse_store_events(b)
                    .last()
                    .and_then(|v| v["seq"].as_u64())
                    .is_some_and(|s| s >= head_burst)
            },
            "desktop missed burst events",
        )
        .await;
    let desktop_seqs: Vec<u64> = parse_sse_store_events(&desktop.buf)
        .iter()
        .filter_map(|v| v["seq"].as_u64())
        .collect();
    let expected_all: Vec<u64> = ((init_meta.head_seq + 1)..=head_burst).collect();
    assert_eq!(desktop_seqs, expected_all, "desktop burst replay must be gap-free");

    drop(desktop);
    u.end().await;
}

fn parse_sse_named_events(buf: &str, want: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut cur_event = "";
    for raw in buf.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(ev) = line.strip_prefix("event:") {
            cur_event = ev.trim();
        } else if let Some(data) = line.strip_prefix("data:") {
            if cur_event == want {
                if let Ok(v) = serde_json::from_str::<Value>(data.trim()) {
                    out.push(v);
                }
            }
        } else if line.is_empty() {
            cur_event = "";
        }
    }
    out
}

#[tokio::test]
async fn sse_uds_rpc_backend_tag_filters_node_deleted_and_pushes_immediate_chrome_summary() {
    use std::time::{Duration, Instant};

    // `Ui::start` connects over the out-of-process store UDS (`RpcStoreBackend`, where
    // `deleted_node_tags` returns `None`).
    let u = Ui::start_cfg("uds_sse.db", |c| c).await;
    let rpc_store = u.store.clone();

    // 1. P1-4: UDS-backed `/api/events` with `include_tags=task` and `exclude_tags=agent`
    //    accurately delivers task `node.deleted` and suppresses non-`agent:`-prefixed agent deletes.
    let mut inc_sse =
        SseConn::connect_with_headers(u.addr, "/api/events?include_tags=task", &[]).await.unwrap();
    let mut exc_sse =
        SseConn::connect_with_headers(u.addr, "/api/events?exclude_tags=agent", &[]).await.unwrap();
    inc_sse.until(3, |b| b.contains("event: hello"), "inc hello").await;
    exc_sse.until(3, |b| b.contains("event: hello"), "exc hello").await;

    rpc_store
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("worker-99".into()),
                    tags: vec!["agent".into(), "actor".into()],
                    owner: "agent:default".into(),
                    body: json!({"hb": 1}),
                },
                CommitOp::DeleteNode {
                    id: "worker-99".into(),
                    actor: "agent:default".into(),
                },
                CommitOp::PutNode {
                    id: Some("card-77".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:default".into(),
                    body: json!({"title": "Card 77"}),
                },
                CommitOp::DeleteNode {
                    id: "card-77".into(),
                    actor: "agent:default".into(),
                },
            ],
        )
        .unwrap();

    for (label, sse) in [("include_tags=task", &mut inc_sse), ("exclude_tags=agent", &mut exc_sse)]
    {
        sse.until(
            3,
            |b| {
                parse_sse_store_events(b)
                    .iter()
                    .any(|v| v["kind"] == "node.deleted" && v["target"] == "card-77")
            },
            label,
        )
        .await;
        let kinds_targets: Vec<(String, String)> = parse_sse_store_events(&sse.buf)
            .iter()
            .map(|v| {
                (
                    v["kind"].as_str().unwrap_or_default().to_string(),
                    v["target"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        assert_eq!(
            kinds_targets,
            vec![
                ("node.put".into(), "card-77".into()),
                ("node.deleted".into(), "card-77".into()),
            ],
            "{label} must deliver card-77 delete and suppress non-agent:-prefixed worker-99 delete"
        );
    }
    drop(inc_sse);
    drop(exc_sse);

    // 2. P2-4: `chrome_summary=1&exclude_prefixes=agent:&exclude_tags=heartbeat` pushes immediate
    //    `chrome_summary` updates (well below the 2s fallback poll) when `agent:w1` gains/loses
    //    `waiting:human` or a `heartbeat`-tagged task enters `status:in_progress`, while still
    //    suppressing all filtered `store_event` frames.
    let mut cs_sse = SseConn::connect_with_headers(
        u.addr,
        "/api/events?chrome_summary=1&exclude_prefixes=agent:&exclude_tags=heartbeat",
        &[],
    )
    .await
    .unwrap();
    cs_sse
        .until(
            3,
            |b| !parse_sse_named_events(b, "chrome_summary").is_empty(),
            "initial chrome_summary",
        )
        .await;

    let t0 = Instant::now();
    rpc_store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:default".into()),
                tags: vec!["actor".into(), "agent".into(), "waiting:human:owner".into()],
                owner: "agent:default".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    cs_sse
        .until(
            3,
            |b| {
                parse_sse_named_events(b, "chrome_summary")
                    .iter()
                    .any(|v| v["waiting_count"].as_u64() == Some(1))
            },
            "agent:w1 waiting:human chrome_summary",
        )
        .await;
    assert!(
        t0.elapsed() < Duration::from_millis(1200),
        "agent:default waiting:human:owner chrome_summary must arrive via push, not 2s fallback poll (took {:?})",
        t0.elapsed()
    );

    // Clearing `waiting:human:owner` on `agent:default` also pushes `waiting_count: 0` immediately.
    let t0b = Instant::now();
    rpc_store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:default".into()),
                tags: vec!["actor".into(), "agent".into()],
                owner: "agent:default".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    cs_sse
        .until(
            3,
            |b| {
                let evs = parse_sse_named_events(b, "chrome_summary");
                evs.len() >= 3 && evs.last().and_then(|v| v["waiting_count"].as_u64()) == Some(0)
            },
            "agent:default waiting cleared chrome_summary",
        )
        .await;
    assert!(
        t0b.elapsed() < Duration::from_millis(1200),
        "agent:default waiting clear must arrive via push, not 2s fallback poll (took {:?})",
        t0b.elapsed()
    );

    let t1 = Instant::now();
    rpc_store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("task:hb-1".into()),
                tags: vec!["task".into(), "heartbeat".into(), "status:in_progress".into()],
                owner: "agent:default".into(),
                body: json!({"title": "HB task", "status": "in_progress"}),
            }],
        )
        .unwrap();
    cs_sse
        .until(
            3,
            |b| {
                parse_sse_named_events(b, "chrome_summary")
                    .iter()
                    .any(|v| v["active_tasks"].as_u64() == Some(1))
            },
            "heartbeat-tagged task chrome_summary",
        )
        .await;
    assert!(
        t1.elapsed() < Duration::from_millis(1200),
        "heartbeat-tagged task chrome_summary must arrive via push, not 2s fallback poll (took {:?})",
        t1.elapsed()
    );
    assert!(
        parse_sse_store_events(&cs_sse.buf).is_empty(),
        "excluded agent: and heartbeat commits must emit 0 store_event frames"
    );

    drop(cs_sse);
    drop(rpc_store);
    u.end().await;
}

#[tokio::test]
async fn multi_user_m01_sse_chrome_summary_isolates_waiting_approvals_and_diff_attention() {
    use impromptu_store::{Caller, NodePutReq};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("mu_sse.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.rbac]
enabled = false

[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:alice"]

[plugins.rbac.tenancy.members]
"human:bob" = "member"
"human:ops" = "admin"

[plugins.tasks.badge]
preset = "needs_you"
"#,
    )
    .unwrap();

    let cfg_clone = cfg_path.clone();
    let u = Ui::start_seeded(
        "mu_m01_sse.db",
        |s, _| {
            let lead = Caller::new("agent:lead");
            for (id, wait) in [
                ("t-bob", "waiting:human:bob"),
                ("t-alice", "waiting:human:alice"),
                ("t-owner-role", "waiting:role:owner"),
                ("t-admin-role", "waiting:role:admin"),
                ("t-role-human", "waiting:role:human"),
                ("t-legacy-owner", "waiting:human:owner"),
                ("t-cfguser", "waiting:human:cfguser"),
            ] {
                s.node_put(
                    &lead,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec!["task".into(), "status:in_progress".into(), wait.into()],
                        body: json!({ "title": id, "status": "in_progress", "priority": 1 }),
                        expected_version: None,
                    },
                )
                .unwrap();
            }
            s.node_put(
                &lead,
                NodePutReq {
                    id: Some("inbox-aod-bob".into()),
                    tags: vec!["inbox".into(), "status:pending".into(), "waiting:human:bob".into()],
                    body: json!({
                        "inbox_kind": "tool_access_request",
                        "status": "pending",
                        "tool": "run_shell_command",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
            s.node_put(
                &lead,
                NodePutReq {
                    id: Some("diff:review:bob-1".into()),
                    tags: vec!["diff_review".into()],
                    body: json!({
                        "change_key": "ck-bob-1",
                        "review": {
                            "state": "pending",
                            "participants": [
                                { "id": "bob", "principal": "human:bob", "kind": "human", "in_attention": true },
                                { "id": "alice", "principal": "agent:alice", "kind": "agent", "in_attention": true }
                            ],
                            "attention_set": [{ "participant_id": "bob" }, { "participant_id": "alice" }]
                        }
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        },
        move |mut c| {
            c.config_path = Some(cfg_clone.clone());
            c.with_human_user("cfguser")
        },
    )
    .await;

    let first_cs = |addr, hdrs: Vec<(&'static str, &'static str)>, label: &'static str| async move {
        let mut sse = SseConn::connect_with_headers(addr, "/api/events?chrome_summary=1", &hdrs)
            .await
            .unwrap();
        sse.until(5, |b| !parse_sse_named_events(b, "chrome_summary").is_empty(), label).await;
        let cs = parse_sse_named_events(&sse.buf, "chrome_summary").pop().unwrap();
        (sse, cs)
    };

    // Alice (owner): t-alice + t-owner-role (2), 0 approvals, 0 diff_attention (agent:alice ignored).
    let (mut sse_alice, alice_cs) = first_cs(
        u.addr,
        vec![("x-impromptu-principal", "human:alice"), ("x-forwarded-user", "bob")],
        "alice initial chrome_summary",
    )
    .await;
    assert_eq!(alice_cs["waiting_for_me_count"], 2, "{alice_cs}");
    assert_eq!(alice_cs["open_approvals"], 0, "{alice_cs}");
    assert_eq!(alice_cs["diff_attention"], 0, "{alice_cs}");
    assert_eq!(alice_cs["tasks"]["needs_you_counts"]["total"], 2, "{alice_cs}");

    // Bob (member): t-bob + inbox-aod-bob (2), 1 approval, 1 diff_attention.
    let (mut sse_bob, bob_cs) = first_cs(
        u.addr,
        vec![("x-impromptu-principal", "human:bob")],
        "bob initial chrome_summary",
    )
    .await;
    assert_eq!(bob_cs["waiting_for_me_count"], 2, "{bob_cs}");
    assert_eq!(bob_cs["open_approvals"], 1, "{bob_cs}");
    assert_eq!(bob_cs["diff_attention"], 1, "{bob_cs}");
    assert_eq!(bob_cs["tasks"]["needs_you_counts"]["total"], 2, "{bob_cs}");

    // Ops (admin): t-admin-role only (1).
    let (_sse_ops, ops_cs) = first_cs(
        u.addr,
        vec![("x-impromptu-principal", "human:ops")],
        "ops initial chrome_summary",
    )
    .await;
    assert_eq!(ops_cs["waiting_for_me_count"], 1, "{ops_cs}");
    assert_eq!(ops_cs["open_approvals"], 0, "{ops_cs}");
    assert_eq!(ops_cs["diff_attention"], 0, "{ops_cs}");

    // Bare/omitted header: strictly 0 across all viewer-scoped counts.
    for hdrs in [vec![], vec![("x-impromptu-principal", "human")]] {
        let (_sse, cs) = first_cs(u.addr, hdrs, "anon chrome_summary").await;
        assert_eq!(cs["waiting_for_me_count"], 0, "{cs}");
        assert_eq!(cs["open_approvals"], 0, "{cs}");
        assert_eq!(cs["diff_attention"], 0, "{cs}");
    }

    // Live new `waiting:human:bob` task increments Bob's waiting_for_me_count (2 -> 3),
    // never Alice's (stays 2 even after active_tasks advances to 8).
    u.store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some("t-bob-2".into()),
                tags: vec!["task".into(), "status:in_progress".into(), "waiting:human:bob".into()],
                body: json!({ "title": "Bob second", "status": "in_progress", "priority": 1 }),
                expected_version: None,
            },
        )
        .unwrap();
    sse_bob
        .until(
            5,
            |b| {
                parse_sse_named_events(b, "chrome_summary")
                    .iter()
                    .any(|v| v["active_tasks"].as_u64() == Some(8))
            },
            "bob updated chrome_summary",
        )
        .await;
    let bob_latest = parse_sse_named_events(&sse_bob.buf, "chrome_summary").pop().unwrap();
    assert_eq!(bob_latest["waiting_for_me_count"], 3, "{bob_latest}");
    assert_eq!(bob_latest["tasks"]["needs_you_counts"]["total"], 3, "{bob_latest}");

    sse_alice
        .until(
            5,
            |b| {
                parse_sse_named_events(b, "chrome_summary")
                    .iter()
                    .any(|v| v["active_tasks"].as_u64() == Some(8))
            },
            "alice updated chrome_summary",
        )
        .await;
    let alice_latest = parse_sse_named_events(&sse_alice.buf, "chrome_summary").pop().unwrap();
    assert_eq!(alice_latest["waiting_for_me_count"], 2, "{alice_latest}");
    assert_eq!(alice_latest["tasks"]["needs_you_counts"]["total"], 2, "{alice_latest}");
    u.end().await;

    // Also verify tasks-disabled SSE fallback path isolates waiting_for_me_count & open_approvals.
    let dis_cfg = tmp.path().join("mu_sse_dis.toml");
    std::fs::write(
        &dis_cfg,
        "[plugins.tasks]\nenabled = false\n[plugins.rbac]\nenabled = false\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:alice\"]\n[plugins.rbac.tenancy.members]\n\"human:bob\" = \"member\"\n",
    )
    .unwrap();
    let dis_clone = dis_cfg.clone();
    let u_dis = Ui::start_seeded(
        "mu_m01_sse_dis.db",
        |s, _| {
            s.node_put(
                &Caller::new("agent:lead"),
                NodePutReq {
                    id: Some("inbox-aod-bob".into()),
                    tags: vec!["inbox".into(), "status:pending".into(), "waiting:human:bob".into()],
                    body: json!({ "inbox_kind": "tool_access_request", "status": "pending" }),
                    expected_version: None,
                },
            )
            .unwrap();
        },
        move |mut c| {
            c.config_path = Some(dis_clone.clone());
            c
        },
    )
    .await;
    let (_sa, a_dis) = first_cs(u_dis.addr, vec![("x-impromptu-principal", "human:alice")], "alice dis").await;
    assert_eq!(a_dis["waiting_for_me_count"], 0, "{a_dis}");
    assert_eq!(a_dis["open_approvals"], 0, "{a_dis}");
    let (_sb, b_dis) = first_cs(u_dis.addr, vec![("x-impromptu-principal", "human:bob")], "bob dis").await;
    assert_eq!(b_dis["waiting_for_me_count"], 1, "{b_dis}");
    assert_eq!(b_dis["open_approvals"], 1, "{b_dis}");
    u_dis.end().await;
}

