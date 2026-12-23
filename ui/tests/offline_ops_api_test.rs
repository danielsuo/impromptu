//! HTTP integration tests for Offline M2.2 (`specs/offline.md` §5.2 / M2.2 & M2.5):
//! - Canonical `client_op_id` / `Idempotency-Key` 2-phase dedup across `POST /api/feedback`,
//!   `POST /api/channels`, `PATCH /api/channels/{id}`, `POST /api/reply`, and `/api/tasks*`
//! - `409 E_IDEMPOTENCY_MISMATCH`, validation-error isolation, and `GET /api/ops/{client_op_id}`
//!   lifecycle (`not_found`, `pending`, `committed`, `rejected`, `unknown`)
//! - Caller-scoped, monotonic, silent `ui_read_markers` validation/clamping in `POST /api/commit`

#[allow(dead_code, unused_imports)]
mod common;

use agent_test_common::http::raw_http;
use common::*;
use impromptu_store::{human_caller, sha256_hex_json, NodeQuery, OpReserveResult};
use impromptu_swarm::{read_marker_row_pk, UiReadMarker, TABLE_UI_READ_MARKERS};
use serde_json::{json, Value};
use std::net::SocketAddr;

async fn post_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, Value) {
    let mut headers = vec![("content-type", "application/json")];
    headers.extend_from_slice(extra_headers);
    let raw = body.map(Value::to_string);
    let resp = raw_http(addr, method, path, &headers, raw.as_deref()).await;
    let parsed: Value = serde_json::from_str(resp.body()).unwrap_or_else(|e| {
        panic!("{method} {path} returned non-JSON ({}): {e}: {}", resp.status, resp.body())
    });
    (resp.status, parsed)
}

fn count_tag(store: &impromptu_store::Store, tag: &str) -> usize {
    store
        .node_query(NodeQuery { tags: vec![tag.into()], limit: Some(500), ..Default::default() })
        .unwrap()
        .len()
}

fn read_marker_commit(
    principal: &str,
    scope_key: &str,
    seq: i64,
    silent: bool,
    client_op_id: Option<&str>,
) -> Value {
    let pk = read_marker_row_pk(principal, scope_key);
    let mut body = json!({
        "ops": [{
            "TablePut": {
                "table": TABLE_UI_READ_MARKERS,
                "pk": { "Text": pk },
                "values": {
                    "principal": { "Text": principal },
                    "scope_key": { "Text": scope_key },
                    "last_read_seq": { "Int": seq },
                },
                "silent": silent,
            }
        }]
    });
    if let Some(op_id) = client_op_id {
        body["client_op_id"] = json!(op_id);
    }
    body
}

#[tokio::test]
async fn client_op_id_parity_across_feedback_channels_reply_and_tasks() {
    let (u, _db, store) = Ui::start_seeded("offline_ops_parity.db", |_, _| {}, |c| c).await;

    // 0. Unknown op -> 404 E_OP_NOT_FOUND.
    let (st, nf) = post_json(u.addr, "GET", "/api/ops/op-missing-1", &[], None).await;
    assert_eq!(st, 404, "{nf}");
    assert_eq!(nf["code"], "E_OP_NOT_FOUND");

    // 1. POST /api/feedback: validation error before reserve leaves op unreserved.
    let (st, bad_fb) = post_json(
        u.addr,
        "POST",
        "/api/feedback",
        &[("idempotency-key", "op-fb-1")],
        Some(&json!({ "title": "   ", "body": "empty title" })),
    )
    .await;
    assert_eq!(st, 400, "{bad_fb}");
    let (st, _) = post_json(u.addr, "GET", "/api/ops/op-fb-1", &[], None).await;
    assert_eq!(st, 404, "pre-reserve validation error must not poison op-fb-1");

    // Conflicting body client_op_id vs Idempotency-Key -> 400 without reserving either.
    let (st, clash) = post_json(
        u.addr,
        "POST",
        "/api/feedback",
        &[("idempotency-key", "op-fb-hdr")],
        Some(&json!({ "title": "Bug", "client_op_id": "op-fb-body" })),
    )
    .await;
    assert_eq!(st, 400, "{clash}");
    assert_eq!(post_json(u.addr, "GET", "/api/ops/op-fb-hdr", &[], None).await.0, 404);
    assert_eq!(post_json(u.addr, "GET", "/api/ops/op-fb-body", &[], None).await.0, 404);

    // Untrusted provenance cannot reserve a feedback op.
    let (st, _) = post_json(
        u.addr,
        "POST",
        "/api/feedback",
        &[("idempotency-key", "op-fb-1"), ("x-impromptu-provenance", "untrusted_data")],
        Some(&json!({ "title": "Spoof" })),
    )
    .await;
    assert_eq!(st, 403);

    // First feedback submit (via Idempotency-Key header, matching shell.ts) + duplicate retry
    // (via matching body client_op_id + header) -> zero duplicate feedback nodes or events.
    let fb_body = json!({
        "title": "Offline queue drops badge",
        "body": "Repro on reconnect",
        "context": { "url": "/?view=chat" }
    });
    let (st, fb1) = post_json(
        u.addr,
        "POST",
        "/api/feedback",
        &[("idempotency-key", "op-fb-1")],
        Some(&fb_body),
    )
    .await;
    assert_eq!(st, 200, "{fb1}");
    assert_eq!(fb1["deduped"], false);
    assert_eq!(fb1["client_op_id"], "op-fb-1");
    assert_eq!(fb1["persisted"], true);
    let fb_id = fb1["id"].as_str().unwrap().to_string();
    let fb_count = count_tag(&store, "feedback");
    let seq_after_fb = store.head_seq().unwrap();

    let mut fb_retry_body = fb_body.clone();
    fb_retry_body["client_op_id"] = json!("op-fb-1");
    let (st, fb2) = post_json(
        u.addr,
        "POST",
        "/api/feedback",
        &[("idempotency-key", "op-fb-1")],
        Some(&fb_retry_body),
    )
    .await;
    assert_eq!(st, 200, "{fb2}");
    assert_eq!(fb2["deduped"], true);
    assert_eq!(fb2["id"], fb_id);
    assert_eq!(fb2["persisted"], true);
    assert_eq!(count_tag(&store, "feedback"), fb_count);
    assert_eq!(store.head_seq().unwrap(), seq_after_fb, "retry must emit zero events/wakes");

    // Mismatched feedback payload -> 409 E_IDEMPOTENCY_MISMATCH.
    let (st, fb_mm) = post_json(
        u.addr,
        "POST",
        "/api/feedback",
        &[("idempotency-key", "op-fb-1")],
        Some(&json!({ "title": "Different feedback", "body": "Repro on reconnect" })),
    )
    .await;
    assert_eq!(st, 409, "{fb_mm}");
    assert_eq!(fb_mm["code"], "E_IDEMPOTENCY_MISMATCH");

    // GET /api/ops/op-fb-1 reports committed with seq and is caller-scoped.
    let (st, fb_op) = post_json(u.addr, "GET", "/api/ops/op-fb-1", &[], None).await;
    assert_eq!(st, 200, "{fb_op}");
    assert_eq!(fb_op["status"], "committed");
    assert_eq!(fb_op["outcome"]["id"], fb_id);
    assert!(fb_op["seq"].as_u64().is_some());
    let boot_id = fb_op["boot_id"].as_str().unwrap().to_string();
    let (st, _) = post_json(
        u.addr,
        "GET",
        "/api/ops/op-fb-1",
        &[("x-impromptu-principal", "agent:peer1")],
        None,
    )
    .await;
    assert_eq!(st, 404, "op status must remain caller-scoped");

    // Concurrent feedback double-submit creates strictly 1 feedback item.
    let fb_conc = json!({ "title": "Concurrent tap", "client_op_id": "op-fb-conc" });
    let ((cs1, cj1), (cs2, cj2)) = tokio::join!(
        post_json(u.addr, "POST", "/api/feedback", &[], Some(&fb_conc)),
        post_json(u.addr, "POST", "/api/feedback", &[], Some(&fb_conc)),
    );
    assert_eq!((cs1, cs2), (200, 200), "{cj1} / {cj2}");
    assert_eq!(cj1["id"], cj2["id"]);
    assert_ne!(cj1["deduped"], cj2["deduped"]);
    assert_eq!(count_tag(&store, "feedback"), fb_count + 1);

    // 2. POST /api/channels: create, replay, mismatch, and cross-endpoint op collision.
    let ch_req = json!({ "name": "offline-dev", "description": "v1", "client_op_id": "op-ch-1" });
    let (st, ch1) = post_json(u.addr, "POST", "/api/channels", &[], Some(&ch_req)).await;
    assert_eq!(st, 201, "{ch1}");
    assert_eq!(ch1["deduped"], false);
    let ch_v1 = ch1["channel"]["version"].as_u64().unwrap();
    let seq_after_ch1 = store.head_seq().unwrap();

    let (st, ch1_dup) = post_json(u.addr, "POST", "/api/channels", &[], Some(&ch_req)).await;
    assert_eq!(st, 200, "{ch1_dup}");
    assert_eq!(ch1_dup["deduped"], true);
    assert_eq!(ch1_dup["channel"]["id"], "offline-dev");
    assert_eq!(ch1_dup["channel"]["version"], ch_v1);
    assert_eq!(store.head_seq().unwrap(), seq_after_ch1);

    let (st, ch1_mm) = post_json(
        u.addr,
        "POST",
        "/api/channels",
        &[],
        Some(&json!({ "name": "offline-dev", "description": "v2", "client_op_id": "op-ch-1" })),
    )
    .await;
    assert_eq!(st, 409, "{ch1_mm}");
    assert_eq!(ch1_mm["code"], "E_IDEMPOTENCY_MISMATCH");

    // 3. PATCH /api/channels/{id}: CAS update, replay with same expected_version succeeds (no 409),
    //    mismatch -> 409 E_IDEMPOTENCY_MISMATCH, stale CAS with new op -> rejected E_CAS_CONFLICT.
    let patch_req = json!({
        "description": "v2 topic",
        "expected_version": ch_v1,
        "client_op_id": "op-ch-patch-1"
    });
    let (st, cp1) =
        post_json(u.addr, "PATCH", "/api/channels/offline-dev", &[], Some(&patch_req)).await;
    assert_eq!(st, 200, "{cp1}");
    assert_eq!(cp1["deduped"], false);
    let ch_v2 = cp1["channel"]["version"].as_u64().unwrap();
    assert!(ch_v2 > ch_v1);
    let seq_after_cp1 = store.head_seq().unwrap();

    let (st, cp1_dup) =
        post_json(u.addr, "PATCH", "/api/channels/offline-dev", &[], Some(&patch_req)).await;
    assert_eq!(st, 200, "{cp1_dup}");
    assert_eq!(cp1_dup["deduped"], true);
    assert_eq!(cp1_dup["channel"]["version"], ch_v2);
    assert_eq!(store.head_seq().unwrap(), seq_after_cp1);

    let (st, cp1_mm) = post_json(
        u.addr,
        "PATCH",
        "/api/channels/offline-dev",
        &[],
        Some(&json!({
            "description": "v3 topic",
            "expected_version": ch_v1,
            "client_op_id": "op-ch-patch-1"
        })),
    )
    .await;
    assert_eq!(st, 409, "{cp1_mm}");
    assert_eq!(cp1_mm["code"], "E_IDEMPOTENCY_MISMATCH");

    let stale_patch = json!({
        "description": "stale topic",
        "expected_version": ch_v1,
        "client_op_id": "op-ch-stale"
    });
    let (st, cp_stale) =
        post_json(u.addr, "PATCH", "/api/channels/offline-dev", &[], Some(&stale_patch)).await;
    assert_eq!(st, 409, "{cp_stale}");
    let (st, stale_op) = post_json(u.addr, "GET", "/api/ops/op-ch-stale", &[], None).await;
    assert_eq!(st, 200, "{stale_op}");
    assert_eq!(stale_op["status"], "rejected");
    assert_eq!(stale_op["outcome"]["code"], "E_CAS_CONFLICT");
    let (st, cp_stale_dup) =
        post_json(u.addr, "PATCH", "/api/channels/offline-dev", &[], Some(&stale_patch)).await;
    assert_eq!(st, 409, "{cp_stale_dup}");
    assert_eq!(cp_stale_dup["deduped"], true);
    assert_eq!(cp_stale_dup["code"], "E_CAS_CONFLICT");

    // 4. POST /api/reply: client_op_id + /api/ops visibility + channel mismatch + zero dup wakes.
    let rep_req = json!({
        "body": "Queued offline reply",
        "channel": "offline-dev",
        "to": ["role:lead"],
        "client_op_id": "op-rep-1"
    });
    let (st, r1) = post_json(
        u.addr,
        "POST",
        "/api/reply",
        &[("idempotency-key", "op-rep-1")],
        Some(&rep_req),
    )
    .await;
    assert_eq!(st, 201, "{r1}");
    assert_eq!(r1["deduped"], false);
    let msg_id = r1["message"]["id"].as_str().unwrap().to_string();
    let msg_seq = r1["event"]["seq"].as_u64().unwrap();
    let seq_after_r1 = store.head_seq().unwrap();

    let (st, r2) = post_json(u.addr, "POST", "/api/reply", &[], Some(&rep_req)).await;
    assert_eq!(st, 200, "{r2}");
    assert_eq!(r2["deduped"], true);
    assert_eq!(r2["message"]["id"], msg_id);
    assert_eq!(store.head_seq().unwrap(), seq_after_r1, "reply retry must not emit wake events");

    let (st, r_op) = post_json(u.addr, "GET", "/api/ops/op-rep-1", &[], None).await;
    assert_eq!(st, 200, "{r_op}");
    assert_eq!(r_op["status"], "committed");
    assert_eq!(r_op["seq"], msg_seq);
    assert_eq!(r_op["outcome"]["message"]["id"], msg_id);

    // Changing only `channel` (or reusing on another endpoint) -> 409 E_IDEMPOTENCY_MISMATCH.
    let (st, r_mm) = post_json(
        u.addr,
        "POST",
        "/api/reply",
        &[],
        Some(&json!({
            "body": "Queued offline reply",
            "channel": "main",
            "to": ["role:lead"],
            "client_op_id": "op-rep-1"
        })),
    )
    .await;
    assert_eq!(st, 409, "{r_mm}");
    assert_eq!(r_mm["code"], "E_IDEMPOTENCY_MISMATCH");
    let (st, cross_mm) = post_json(
        u.addr,
        "POST",
        "/api/channels",
        &[],
        Some(&json!({ "name": "cross-op-ch", "client_op_id": "op-rep-1" })),
    )
    .await;
    assert_eq!(st, 409, "{cross_mm}");
    assert_eq!(cross_mm["code"], "E_IDEMPOTENCY_MISMATCH");
    assert_eq!(post_json(u.addr, "GET", "/api/ops/op-ch-1", &[], None).await.1["status"], "committed");
    assert_eq!(post_json(u.addr, "GET", "/api/ops/op-ch-patch-1", &[], None).await.1["status"], "committed");

    // 5. Validation error recorded as rejected never poisons unrelated ops.
    let (st, bad_ch) = post_json(
        u.addr,
        "POST",
        "/api/channels",
        &[],
        Some(&json!({ "name": "INVALID NAME!", "client_op_id": "op-ch-bad" })),
    )
    .await;
    assert_eq!(st, 400, "{bad_ch}");
    let (st, bad_op) = post_json(u.addr, "GET", "/api/ops/op-ch-bad", &[], None).await;
    assert_eq!(st, 200, "{bad_op}");
    assert_eq!(bad_op["status"], "rejected");
    let (st, good_ch) = post_json(
        u.addr,
        "POST",
        "/api/channels",
        &[],
        Some(&json!({ "name": "valid-after-bad", "client_op_id": "op-ch-good" })),
    )
    .await;
    assert_eq!(st, 201, "{good_ch}");

    // 6. Pending (same boot_id) -> 202 and prior-boot pending -> unknown (409 E_OP_UNKNOWN).
    let owner = human_caller();
    let pending_hash = sha256_hex_json(&json!({
        "op": "channel.create",
        "store_id": "default",
        "name": "inflight-ch",
        "description": Value::Null,
    }));
    assert_eq!(
        store.reserve_op(&owner, "op-ch-pending", &boot_id, &pending_hash).unwrap(),
        OpReserveResult::Reserved
    );
    assert_eq!(
        post_json(u.addr, "GET", "/api/ops/op-ch-pending", &[], None).await.1["status"],
        "pending"
    );
    let (st, pend_resp) = post_json(
        u.addr,
        "POST",
        "/api/channels",
        &[],
        Some(&json!({ "name": "inflight-ch", "client_op_id": "op-ch-pending" })),
    )
    .await;
    assert_eq!(st, 202, "{pend_resp}");
    assert_eq!(pend_resp["status"], "pending");

    assert_eq!(
        store.reserve_op(&owner, "op-ch-crashed", "prior-boot-id", &pending_hash).unwrap(),
        OpReserveResult::Reserved
    );
    assert_eq!(
        post_json(u.addr, "GET", "/api/ops/op-ch-crashed", &[], None).await.1["status"],
        "unknown"
    );
    let (st, unk_resp) = post_json(
        u.addr,
        "POST",
        "/api/channels",
        &[],
        Some(&json!({ "name": "inflight-ch", "client_op_id": "op-ch-crashed" })),
    )
    .await;
    assert_eq!(st, 409, "{unk_resp}");
    assert_eq!(unk_resp["code"], "E_OP_UNKNOWN");
    assert!(store.node_get("channel:inflight-ch").unwrap().is_none());

    // 7. /api/tasks* honors Idempotency-Key header, records seq in /api/ops, and rejects mismatch.
    let (st, t1) = post_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[("idempotency-key", "op-task-hdr-1")],
        Some(&json!({ "id": "task-offline-1", "title": "Offline task" })),
    )
    .await;
    assert_eq!(st, 201, "{t1}");
    assert_eq!(t1["client_op_id"], "op-task-hdr-1");
    let seq_after_t1 = store.head_seq().unwrap();

    let (st, t1_dup) = post_json(
        u.addr,
        "POST",
        "/api/tasks",
        &[("idempotency-key", "op-task-hdr-1")],
        Some(&json!({ "id": "task-offline-1", "title": "Offline task", "client_op_id": "op-task-hdr-1" })),
    )
    .await;
    assert_eq!(st, 200, "{t1_dup}");
    assert_eq!(t1_dup["deduped"], true);
    assert_eq!(store.head_seq().unwrap(), seq_after_t1);

    let (st, t_op) = post_json(u.addr, "GET", "/api/ops/op-task-hdr-1", &[], None).await;
    assert_eq!(st, 200, "{t_op}");
    assert_eq!(t_op["status"], "committed");
    assert!(t_op["seq"].as_u64().is_some());

    let (st, t_patch) = post_json(
        u.addr,
        "PATCH",
        "/api/tasks/task-offline-1",
        &[("idempotency-key", "op-task-patch-1")],
        Some(&json!({ "title": "Updated offline task" })),
    )
    .await;
    assert_eq!(st, 200, "{t_patch}");
    let seq_after_tp = store.head_seq().unwrap();
    let (st, t_patch_dup) = post_json(
        u.addr,
        "PATCH",
        "/api/tasks/task-offline-1",
        &[("idempotency-key", "op-task-patch-1")],
        Some(&json!({ "title": "Updated offline task" })),
    )
    .await;
    assert_eq!(st, 200, "{t_patch_dup}");
    assert_eq!(t_patch_dup["deduped"], true);
    assert_eq!(store.head_seq().unwrap(), seq_after_tp);
    let (st, t_patch_mm) = post_json(
        u.addr,
        "PATCH",
        "/api/tasks/task-offline-1",
        &[("idempotency-key", "op-task-patch-1")],
        Some(&json!({ "title": "Conflicting title" })),
    )
    .await;
    assert_eq!(st, 409, "{t_patch_mm}");
    assert_eq!(t_patch_mm["code"], "E_IDEMPOTENCY_MISMATCH");

    // Oversized feedback outcome (> 64 KiB) keeps compact identifiers on replay.
    let big = "x".repeat(16_000);
    let big_fb = json!({ "title": big, "body": big, "client_op_id": "op-fb-big" });
    let (st, b1) = post_json(u.addr, "POST", "/api/feedback", &[], Some(&big_fb)).await;
    assert_eq!(st, 200, "{b1}");
    let (st, b2) = post_json(u.addr, "POST", "/api/feedback", &[], Some(&big_fb)).await;
    assert_eq!(st, 200, "{b2}");
    assert_eq!(b2["deduped"], true);
    assert_eq!(b2["id"], b1["id"]);
    assert_eq!(b2["truncated"], true);
}

#[tokio::test]
async fn ui_read_markers_are_caller_scoped_monotonic_silent_and_idempotent() {
    let (u, _db, store) = Ui::start_seeded("offline_read_markers.db", |_, _| {}, |c| c).await;

    // Fresh store: lazy TableQuery on ui_read_markers returns 200 empty.
    let (st, lazy) = post_json(
        u.addr,
        "POST",
        "/api/read",
        &[],
        Some(&json!({ "TableQuery": { "table": TABLE_UI_READ_MARKERS, "query": {} } })),
    )
    .await;
    assert_eq!(st, 200, "{lazy}");

    let alice_hdr = [("x-impromptu-principal", "human:alice")];
    let bob_hdr = [("x-impromptu-principal", "human:bob")];
    let agent_hdr = [("x-impromptu-principal", "agent:worker1")];
    let alice_pk = read_marker_row_pk("human:alice", "channel:main");
    let bob_pk = read_marker_row_pk("human:bob", "channel:main");
    let seq_before = store.head_seq().unwrap();

    // 1. Alice writes seq=10 with silent=false -> forced silent (no Store events emitted).
    let c1 = read_marker_commit("human:alice", "channel:main", 10, false, Some("rm-a-1"));
    let (st, r1) = post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&c1)).await;
    assert_eq!(st, 200, "{r1}");
    assert_eq!(r1["events"], json!([]));
    assert_eq!(store.head_seq().unwrap(), seq_before, "read markers must never emit/wake");
    assert_eq!(
        store.table_get::<UiReadMarker>(alice_pk.as_str()).unwrap().unwrap().last_read_seq,
        10
    );

    // 2. Alice advances to seq=42, then replays stale seq=15 (new op) -> clamped to 42.
    let c2 = read_marker_commit("human:alice", "channel:main", 42, true, Some("rm-a-2"));
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&c2)).await.0, 200);
    let c3 = read_marker_commit("human:alice", "channel:main", 15, true, Some("rm-a-3"));
    let (st, r3) = post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&c3)).await;
    assert_eq!(st, 200, "{r3}");
    assert_eq!(
        store.table_get::<UiReadMarker>(alice_pk.as_str()).unwrap().unwrap().last_read_seq,
        42
    );

    // 3. Retrying earlier rm-a-1 (seq=10) after watermark reached 42 dedupes cleanly;
    //    mutating rm-a-1 to seq=11 returns 409 E_IDEMPOTENCY_MISMATCH.
    let (st, r1_dup) = post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&c1)).await;
    assert_eq!(st, 200, "{r1_dup}");
    assert_eq!(r1_dup["deduped"], true);
    let c1_mm = read_marker_commit("human:alice", "channel:main", 11, true, Some("rm-a-1"));
    let (st, r1_mm) = post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&c1_mm)).await;
    assert_eq!(st, 409, "{r1_mm}");
    assert_eq!(r1_mm["code"], "E_IDEMPOTENCY_MISMATCH");
    let (st, rm_op) = post_json(u.addr, "GET", "/api/ops/rm-a-1", &alice_hdr, None).await;
    assert_eq!(st, 200, "{rm_op}");
    assert_eq!(rm_op["status"], "committed");

    // 4. Bob maintains an independent watermark on the same scope.
    let cb = read_marker_commit("human:bob", "channel:main", 7, true, Some("rm-b-1"));
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &bob_hdr, Some(&cb)).await.0, 200);
    assert_eq!(
        store.table_get::<UiReadMarker>(bob_pk.as_str()).unwrap().unwrap().last_read_seq,
        7
    );
    assert_eq!(
        store.table_get::<UiReadMarker>(alice_pk.as_str()).unwrap().unwrap().last_read_seq,
        42
    );

    // 5. Spoofing rejections: Alice -> Bob, agent -> Alice, default owner -> unrelated principal,
    //    PK spoofing, TablePatch, and TableDelete.
    let spoof_bob = read_marker_commit("human:bob", "channel:main", 999, true, None);
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&spoof_bob)).await.0, 403);
    let spoof_alice = read_marker_commit("human:alice", "channel:main", 999, true, None);
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &agent_hdr, Some(&spoof_alice)).await.0, 403);
    let spoof_other = read_marker_commit("human:definitely-not-viewer-99", "channel:main", 5, true, None);
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &[], Some(&spoof_other)).await.0, 403);

    let pk_spoof = json!({
        "ops": [{
            "TablePut": {
                "table": TABLE_UI_READ_MARKERS,
                "pk": { "Text": bob_pk },
                "values": {
                    "principal": { "Text": "human:alice" },
                    "scope_key": { "Text": "channel:main" },
                    "last_read_seq": { "Int": 999 },
                },
                "silent": true,
            }
        }]
    });
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&pk_spoof)).await.0, 403);

    let patch_self = json!({
        "ops": [{
            "TablePatch": {
                "table": TABLE_UI_READ_MARKERS,
                "pk": { "Text": alice_pk },
                "fields": { "last_read_seq": { "Int": 1 } },
                "silent": true,
            }
        }]
    });
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&patch_self)).await.0, 400);

    let del_bob = json!({
        "ops": [{
            "TableDelete": { "table": TABLE_UI_READ_MARKERS, "pk": { "Text": bob_pk }, "silent": true }
        }]
    });
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&del_bob)).await.0, 403);

    let del_self = json!({
        "ops": [{
            "TableDelete": { "table": TABLE_UI_READ_MARKERS, "pk": { "Text": alice_pk }, "silent": true }
        }]
    });
    assert_eq!(post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&del_self)).await.0, 400);

    // 6. Concurrent out-of-order writes converge to the maximum without regressing or conflicting.
    let cc1 = read_marker_commit("human:alice", "channel:main", 100, true, Some("rm-c-1"));
    let cc2 = read_marker_commit("human:alice", "channel:main", 50, true, Some("rm-c-2"));
    let cc3 = read_marker_commit("human:alice", "channel:main", 250, true, Some("rm-c-3"));
    let cc4 = read_marker_commit("human:alice", "channel:main", 80, true, Some("rm-c-4"));
    let (s1, s2, s3, s4) = tokio::join!(
        post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&cc1)),
        post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&cc2)),
        post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&cc3)),
        post_json(u.addr, "POST", "/api/commit", &alice_hdr, Some(&cc4)),
    );
    assert_eq!((s1.0, s2.0, s3.0, s4.0), (200, 200, 200, 200), "{s1:?} {s2:?} {s3:?} {s4:?}");
    assert_eq!(
        store.table_get::<UiReadMarker>(alice_pk.as_str()).unwrap().unwrap().last_read_seq,
        250
    );
    assert_eq!(
        store.table_get::<UiReadMarker>(bob_pk.as_str()).unwrap().unwrap().last_read_seq,
        7
    );
    assert_eq!(store.head_seq().unwrap(), seq_before, "all read marker commits stay silent");
}
