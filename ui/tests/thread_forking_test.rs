//! Integration & Chrome CDP tests for Track #12 (`CL-12B`):
//! Lightweight thread forking (`POST /api/threads/{id}/fork`), branch lineage
//! (`GET /api/threads/{id}/lineage`, `GET /api/threads/branches`), and the pure-ES2022
//! `ui/widgets/branches/` drawer + Slack thread `Fork` action.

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
mod common;

use agent_test_common::http::raw_http;
use common::*;
use impromptu_store::{human_caller, CommitOp, NodeQuery};
use impromptu_swarm::{reply_in_store, ReplyReq};
use serde_json::{json, Value};

#[tokio::test]
async fn thread_fork_cas_lineage_cutoff_zero_duplication_and_isolation() {
    let (u, _db, store) = Ui::start_seeded("thread_fork_api.db", |_, _| {}, |c| c).await;

    // 1. Seed a root thread with two replies.
    store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("thread_root_1".into()),
                tags: vec!["post".into()],
                owner: "human:owner".into(),
                body: json!({
                    "author": "human",
                    "channel": "general",
                    "text": "Design proposal: caching layer for Store queries"
                }),
            }],
        )
        .unwrap();
    let m1 = reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            to: vec!["node:thread_root_1".into()],
            body: "Option A: in-memory LRU cache".into(),
            thread_id: Some("thread_root_1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let _m2 = reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            to: vec!["node:thread_root_1".into()],
            body: "Option B: SQLite prepared statement pool".into(),
            thread_id: Some("thread_root_1".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let before_msg_count = store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(500),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(before_msg_count, 2);

    // 2. Stale expected_parent_version CAS must return 409 Conflict.
    let stale_fork = raw_http(
        u.addr,
        "POST",
        "/api/threads/thread_root_1/fork",
        &[("content-type", "application/json")],
        Some(r#"{"title":"Stale","expected_parent_version":999}"#),
    )
    .await;
    assert_eq!(stale_fork.status, 409, "expected 409 conflict: {}", stale_fork.body());

    // 3. Fork from m1 anchor with structured BranchSummary -> 201 Created, zero message duplication.
    let fork_payload = json!({
        "branch_id": "branch_opt_a",
        "branch_anchor": m1.message.id,
        "title": "Explore Option A (LRU)",
        "summary": {
            "summary": "Testing bounded LRU cache for hot node lookups",
            "lessons": ["Keep invalidation tied to head_seq"],
            "abandoned_attempts": ["Unbounded HashMap"],
            "open_questions": ["Target hit rate?"]
        },
        "expected_parent_version": 1
    })
    .to_string();
    let fork_resp = raw_http(
        u.addr,
        "POST",
        "/api/threads/thread_root_1/fork",
        &[("content-type", "application/json")],
        Some(&fork_payload),
    )
    .await;
    assert_eq!(fork_resp.status, 201, "fork failed: {}", fork_resp.body());
    let fork_j: Value = serde_json::from_str(fork_resp.body()).unwrap();
    assert_eq!(fork_j["branch"]["id"], "branch_opt_a");
    assert_eq!(fork_j["branch"]["isolated"], true);
    assert_eq!(fork_j["branch"]["isolated_branch"], true);
    assert_eq!(fork_j["branch"]["anchor_cutoff_id"], m1.message.id);
    assert_eq!(fork_j["branch"]["anchor_cutoff_empty"], false);
    assert!(fork_j["branch"]["anchor_cutoff_at"].as_i64().is_some());
    assert_eq!(fork_j["lineage"]["root_id"], "thread_root_1");

    // Zero message duplication after forking.
    let after_msg_count = store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(500),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(after_msg_count, 2, "forking must not duplicate messages");

    // Duplicate custom branch_id must return 409 Conflict.
    let dup_fork = raw_http(
        u.addr,
        "POST",
        "/api/threads/thread_root_1/fork",
        &[("content-type", "application/json")],
        Some(&fork_payload),
    )
    .await;
    assert_eq!(dup_fork.status, 409, "duplicate branch_id should return 409");

    // 4. Post a branch-local reply on branch_opt_a AND a post-fork reply on thread_root_1.
    let br_reply = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(r#"{"thread_id":"branch_opt_a","body":"LRU prototype achieves 94% hit rate"}"#),
    )
    .await;
    assert_eq!(br_reply.status, 201, "branch reply failed: {}", br_reply.body());

    let _post_fork_parent = reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            to: vec!["node:thread_root_1".into()],
            body: "Parent post-fork chatter that must stay out of branch_opt_a".into(),
            thread_id: Some("thread_root_1".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // 5. Nested fork: thread_root_1 -> branch_opt_a -> branch_opt_a_sub.
    let child_fork = raw_http(
        u.addr,
        "POST",
        "/api/threads/branch_opt_a/fork",
        &[("content-type", "application/json")],
        Some(r#"{"branch_id":"branch_opt_a_sub","title":"Tune Eviction Policy","summary":{"summary":"Comparing S3-FIFO vs LRU"}}"#),
    )
    .await;
    assert_eq!(child_fork.status, 201, "child fork failed: {}", child_fork.body());

    // 6. GET /api/threads/branch_opt_a_sub/lineage verifies hops, inherited summaries, and cutoff!
    let lin_resp = raw_http(
        u.addr,
        "GET",
        "/api/threads/branch_opt_a_sub/lineage?include_messages=true&include_ancestors=true",
        &[],
        None,
    )
    .await;
    assert_eq!(lin_resp.status, 200, "lineage failed: {}", lin_resp.body());
    let lin_j: Value = serde_json::from_str(lin_resp.body()).unwrap();
    assert_eq!(lin_j["lineage"]["root_id"], "thread_root_1");
    assert_eq!(lin_j["lineage"]["hops"].as_array().unwrap().len(), 2);
    assert_eq!(lin_j["lineage"]["inherited_summaries"].as_array().unwrap().len(), 2);
    assert_eq!(lin_j["tree_branches"].as_array().unwrap().len(), 2);
    let msgs = lin_j["messages"].as_array().unwrap();
    assert!(
        msgs.iter().any(|m| m["text"].as_str().unwrap_or("").contains("Option A")),
        "expected inherited anchor message Option A in {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m["text"].as_str().unwrap_or("").contains("94% hit rate")),
        "expected inherited branch_opt_a message in {msgs:?}"
    );
    assert!(
        !msgs.iter().any(|m| m["text"].as_str().unwrap_or("").contains("Option B")),
        "Option B came after m1 anchor cutoff and must NOT appear in branch_opt_a_sub"
    );
    assert!(
        !msgs.iter().any(|m| m["text"].as_str().unwrap_or("").contains("post-fork chatter")),
        "post-fork parent reply must NOT leak into branch_opt_a_sub"
    );

    // 7. GET /api/threads/branches?parent_id=thread_root_1 returns direct children.
    let br_list = raw_http(u.addr, "GET", "/api/threads/branches?parent_id=thread_root_1", &[], None).await;
    assert_eq!(br_list.status, 200);
    let br_list_j: Value = serde_json::from_str(br_list.body()).unwrap();
    assert_eq!(br_list_j["count"], 1);
    assert_eq!(br_list_j["items"][0]["id"], "branch_opt_a");

    u.end().await;
}

