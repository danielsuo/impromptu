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

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

#[tokio::test]
async fn btw_side_question_reply_idempotency_feed_exclusion_and_lineage() {
    let (u, _db, store) = Ui::start_seeded("thread_btw_api.db", |_, _| {}, |c| c).await;
    store
        .commit_as(
            &impromptu_store::Caller::new("lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some("t_btw_root".into()),
                tags: vec!["message".into(), "channel:main".into(), "waiting:human:owner".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Parent proposal", "channel": "main" }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &human_caller(),
            &[],
            &[CommitOp::PutNode {
                id: Some("task_btw_1".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                owner: "human:owner".into(),
                body: json!({ "title": "Cache rollout", "description": "Tune TTL", "thread_id": "t_btw_root" }),
            }],
        )
        .unwrap();
    reply_in_store(
        &store,
        &impromptu_store::Caller::new("lead"),
        ReplyReq {
            body: "Pre-fork note".into(),
            thread_id: Some("t_btw_root".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // Warm parent thread feed and record its pre-fork ETag before /btw.
    let _ = raw_http(u.addr, "GET", "/api/feed?thread_root_id=t_btw_root", &[], None).await;
    let pfeed_pre = raw_http(u.addr, "GET", "/api/feed?thread_root_id=t_btw_root", &[], None).await;
    assert_eq!(pfeed_pre.status, 200, "{}", pfeed_pre.body());
    let pfeed_pre_etag = header_value(&pfeed_pre.headers, "etag")
        .expect("pre-fork parent thread feed etag")
        .to_string();

    // 1. POST /api/reply side_question=true with Idempotency-Key.
    let req_body = json!({
        "body": "Does TTL reset on read?",
        "thread_id": "t_btw_root",
        "source_view": "chat",
        "side_question": true,
        "branch_id": "branch-op-1",
        "client_op_id": "op-btw-1",
        "attachments": [{ "blobId": "b".repeat(64), "name": "a.txt", "mime": "text/plain", "size": 5 }]
    })
    .to_string();
    let r1 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json"), ("idempotency-key", "op-btw-1")],
        Some(&req_body),
    )
    .await;
    assert_eq!(r1.status, 201, "btw reply failed: {}", r1.body());
    let j1: Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(j1["branch"]["id"], "branch-op-1");
    assert_eq!(j1["branch"]["side_question"], true);
    assert_eq!(j1["branch"]["read_only"], true);
    assert_eq!(j1["branch"]["parent_id"], "t_btw_root");
    assert_eq!(j1["message"]["body"]["thread_id"], "branch-op-1");
    assert_eq!(j1["conversation_message"]["source_view"], "chat");
    assert!(store.node_get("t_btw_root").unwrap().unwrap().has_tag("waiting:human:owner"));

    // Idempotent replay succeeds with same branch & message; changed side_question returns 409.
    let r2 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json"), ("idempotency-key", "op-btw-1")],
        Some(&req_body),
    )
    .await;
    assert!(r2.status == 200 || r2.status == 201, "replay: {} {}", r2.status, r2.body());
    let j2: Value = serde_json::from_str(r2.body()).unwrap();
    assert_eq!(j2["branch"]["id"], "branch-op-1");
    assert_eq!(j2["message"]["id"], j1["message"]["id"]);

    let bad_replay = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json"), ("idempotency-key", "op-btw-1")],
        Some(&json!({
            "body": "Does TTL reset on read?",
            "thread_id": "t_btw_root",
            "source_view": "chat",
            "client_op_id": "op-btw-1"
        }).to_string()),
    )
    .await;
    assert_eq!(bad_replay.status, 409, "expected 409 mismatch: {}", bad_replay.body());

    // Creating the /btw branch invalidates the parent thread feed ETag so child_branches refreshes.
    let pfeed_after_btw = raw_http(
        u.addr,
        "GET",
        "/api/feed?thread_root_id=t_btw_root",
        &[("If-None-Match", pfeed_pre_etag.as_str())],
        None,
    )
    .await;
    assert_eq!(pfeed_after_btw.status, 200, "parent thread feed ETag must refresh on /btw");
    let pf_after_j: Value = serde_json::from_str(pfeed_after_btw.body()).unwrap();
    assert_eq!(pf_after_j["child_branches"][0]["id"], "branch-op-1");

    // Post-fork parent reply must not leak into lineage.
    reply_in_store(
        &store,
        &impromptu_store::Caller::new("lead"),
        ReplyReq {
            body: "Post-fork note".into(),
            thread_id: Some("t_btw_root".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // 2. Excluded from main /api/feed; thread feed stops at branch-op-1; parent exposes child_branches.
    let feed = raw_http(u.addr, "GET", "/api/feed?channel=main", &[], None).await;
    assert_eq!(feed.status, 200);
    let fj: Value = serde_json::from_str(feed.body()).unwrap();
    let post_ids: Vec<&str> = fj["posts"].as_array().unwrap().iter().filter_map(|p| p["id"].as_str()).collect();
    assert_eq!(post_ids, vec!["t_btw_root"]);

    let bfeed = raw_http(u.addr, "GET", "/api/feed?thread_root_id=branch-op-1", &[], None).await;
    assert_eq!(bfeed.status, 200, "{}", bfeed.body());
    let bfj: Value = serde_json::from_str(bfeed.body()).unwrap();
    assert_eq!(bfj["thread_root_id"], "branch-op-1");
    assert_eq!(bfj["root"]["body"]["side_question"], true);
    assert_eq!(bfj["replies"].as_array().unwrap().len(), 1);

    let pfeed = raw_http(u.addr, "GET", "/api/feed?thread_root_id=t_btw_root", &[], None).await;
    assert_eq!(pfeed.status, 200);
    let pfj: Value = serde_json::from_str(pfeed.body()).unwrap();
    assert_eq!(pfj["replies"].as_array().unwrap().len(), 2);
    assert_eq!(pfj["child_branches"][0]["id"], "branch-op-1");
    assert_eq!(pfj["child_branches"][0]["side_question"], true);

    // 3. Lineage respects cutoff; task-parent lineage includes task title/description; standalone works.
    let lin = raw_http(u.addr, "GET", "/api/threads/branch-op-1/lineage", &[], None).await;
    assert_eq!(lin.status, 200);
    let lj: Value = serde_json::from_str(lin.body()).unwrap();
    let texts: Vec<&str> = lj["messages"].as_array().unwrap().iter().filter_map(|m| m["text"].as_str()).collect();
    assert!(texts.contains(&"Parent proposal"), "{texts:?}");
    assert!(texts.contains(&"Pre-fork note"), "{texts:?}");
    assert!(texts.contains(&"Does TTL reset on read?"), "{texts:?}");
    assert!(!texts.contains(&"Post-fork note"), "{texts:?}");

    let rt = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&json!({
            "body": "Task aside?",
            "node_id": "task_btw_1",
            "thread_id": "t_btw_root",
            "channel": "main",
            "source_view": "tasks",
            "side_question": true,
            "branch_id": "branch-task-1"
        }).to_string()),
    )
    .await;
    assert_eq!(rt.status, 201, "{}", rt.body());
    let tlin = raw_http(u.addr, "GET", "/api/threads/branch-task-1/lineage", &[], None).await;
    let tlj: Value = serde_json::from_str(tlin.body()).unwrap();
    assert_eq!(tlj["lineage"]["root_id"], "task_btw_1");
    let ttexts: Vec<&str> = tlj["messages"].as_array().unwrap().iter().filter_map(|m| m["text"].as_str()).collect();
    assert!(ttexts.iter().any(|t| t.contains("Cache rollout")), "{ttexts:?}");
    assert!(ttexts.contains(&"Post-fork note"), "{ttexts:?}");

    let rs = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&json!({
            "body": "Standalone aside?",
            "channel": "main",
            "source_view": "settings",
            "side_question": true,
            "branch_id": "branch-solo-1"
        }).to_string()),
    )
    .await;
    assert_eq!(rs.status, 201, "{}", rs.body());
    let feed2 = raw_http(u.addr, "GET", "/api/feed?channel=main", &[], None).await;
    let fj2: Value = serde_json::from_str(feed2.body()).unwrap();
    assert_eq!(fj2["posts"].as_array().unwrap().len(), 1);

    // 4. ?side_question=1 filters out normal forks and produces a distinct conditional ETag.
    let plain_fork = raw_http(
        u.addr,
        "POST",
        "/api/threads/t_btw_root/fork",
        &[("content-type", "application/json")],
        Some(r#"{"branch_id":"branch-plain-1","title":"Regular fork"}"#),
    )
    .await;
    assert_eq!(plain_fork.status, 201, "{}", plain_fork.body());

    let br_all = raw_http(u.addr, "GET", "/api/threads/branches?parent_id=t_btw_root", &[], None).await;
    assert_eq!(br_all.status, 200, "{}", br_all.body());
    let br_all_etag = header_value(&br_all.headers, "etag").expect("branches etag").to_string();
    let br_all_j: Value = serde_json::from_str(br_all.body()).unwrap();
    assert_eq!(br_all_j["count"], 2);

    let br_sq = raw_http(
        u.addr,
        "GET",
        "/api/threads/branches?parent_id=t_btw_root&side_question=1",
        &[("If-None-Match", br_all_etag.as_str())],
        None,
    )
    .await;
    assert_eq!(br_sq.status, 200, "side_question=1 must not 304 against unfiltered ETag");
    let br_sq_etag = header_value(&br_sq.headers, "etag").expect("sq branches etag").to_string();
    assert_ne!(br_sq_etag, br_all_etag);
    let br_sq_j: Value = serde_json::from_str(br_sq.body()).unwrap();
    assert_eq!(br_sq_j["count"], 1);
    assert_eq!(br_sq_j["items"][0]["id"], "branch-op-1");

    let br_sq_304 = raw_http(
        u.addr,
        "GET",
        "/api/threads/branches?parent_id=t_btw_root&side_question=true",
        &[("If-None-Match", br_sq_etag.as_str())],
        None,
    )
    .await;
    assert_eq!(br_sq_304.status, 304, "matching side_question ETag should return 304");

    u.end().await;
}

