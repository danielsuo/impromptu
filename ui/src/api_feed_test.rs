use super::*;
use impromptu_store::{Caller, CommitOp, MemoryBackend};
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};

#[test]
fn channel_pagination_is_o_page_on_5k_posts() {
    let clock = Arc::new(AtomicI64::new(0));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
    let store = Store::from_backend(Arc::new(backend));
    let alice = Caller::new("agent:alice");

    for chunk_start in (1..=5000).step_by(500) {
        clock.store(chunk_start as i64, Ordering::Relaxed);
        let ops: Vec<CommitOp> = (chunk_start..(chunk_start + 500))
            .map(|i| CommitOp::PutNode {
                id: Some(format!("p-{i:04}")),
                tags: vec!["post".into(), "perfchan".into()],
                owner: "agent:alice".into(),
                body: json!({ "text": format!("Post #{i}"), "author": "agent:alice" }),
            })
            .collect();
        store.commit_as(&alice, &[], &ops).unwrap();
    }

    let q1 = FeedQueryParams {
        channel: Some("perfchan".into()),
        limit: Some(30),
        ..Default::default()
    };
    let (st1, v1, stats1) = query_channel_feed_with_stats(&store, &q1, "perfchan")
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(v1["channel"], json!(MAIN_CHANNEL));
    assert_eq!(v1["posts"].as_array().unwrap().len(), 30);
    assert_eq!(v1["has_more"], json!(true));
    assert!(stats1.node_tag_batches <= 2);
    assert!(stats1.node_gets <= 35, "expected O(page) node_gets, got {stats1:?}");
    assert!(stats1.edge_lists <= 35, "expected O(page) edge_lists, got {stats1:?}");

    let nc = &v1["next_cursor"];
    let q2 = FeedQueryParams {
        channel: Some("perfchan".into()),
        limit: Some(30),
        before_ts: nc["before_ts"].as_i64(),
        before_id: nc["before_id"].as_str().map(str::to_string),
        ..Default::default()
    };
    let (st2, v2, stats2) = query_channel_feed_with_stats(&store, &q2, "perfchan")
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st2, StatusCode::OK);
    let p1_ids: HashSet<&str> =
        v1["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    let p2_ids: Vec<&str> =
        v2["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(p2_ids.len(), 30);
    assert!(p2_ids.iter().all(|id| !p1_ids.contains(id)));
    assert!(stats2.node_tag_batches <= 2);
    assert!(stats2.node_gets <= 35);
}

#[test]
fn single_main_channel_merges_legacy_channels_preserves_threads_and_excludes_internal() {
    let clock = Arc::new(AtomicI64::new(100));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
    let store = Store::from_backend(Arc::new(backend));
    let alice = Caller::new("human:alice");

    let commit = |ts: i64, id: &str, tags: Vec<&str>, body: Value| {
        clock.store(ts, Ordering::Relaxed);
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    owner: "human:alice".into(),
                    body,
                }],
            )
            .unwrap();
    };

    commit(
        101,
        "m-general",
        vec!["post", "general"],
        json!({"text": "legacy general", "channel": "general"}),
    );
    commit(
        102,
        "m-ui",
        vec!["post", "ui-polish"],
        json!({"text": "legacy ui", "channel": "ui-polish"}),
    );
    commit(
        103,
        "m-imp",
        vec!["message", "channel:impromptu"],
        json!({"text": "legacy impromptu", "channel": "impromptu"}),
    );
    clock.store(104, Ordering::Relaxed);
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("m-reply".into()),
                    tags: vec!["post".into()],
                    owner: "human:alice".into(),
                    body: json!({"text": "threaded reply", "parent_id": "m-general"}),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "m-reply".into(),
                    dst: impromptu_store::Handle::Node("m-general".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();
    commit(
        105,
        "m-reply-no-edge",
        vec!["post"],
        json!({"text": "body-only reply", "parent_id": "m-general"}),
    );
    commit(106, "m-fb", vec!["post", "feedback"], json!({"text": "should not leak"}));
    commit(
        107,
        "m-main",
        vec!["message", "channel:main"],
        json!({"text": "new main", "channel": "main"}),
    );

    let (st, v, _) = query_channel_feed_with_stats(
        &store,
        &FeedQueryParams {
            channel: Some("ui-polish".into()),
            limit: Some(20),
            ..Default::default()
        },
        "ui-polish",
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["channel"], json!(MAIN_CHANNEL));
    let ids: Vec<&str> =
        v["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["m-general", "m-ui", "m-imp", "m-main"]);

    let (tst, tv) = query_thread_feed(
        &store,
        &FeedQueryParams::default(),
        "m-general",
        DEFAULT_STALE_AFTER_SECS,
    )
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(tst, StatusCode::OK);
    let reply_ids: Vec<&str> =
        tv["replies"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(reply_ids, vec!["m-reply"]);
}

#[test]
fn post_consolidation_feed_preserves_order_and_excludes_post_task_note() {
    let clock = Arc::new(AtomicI64::new(1000));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
    let store = Store::from_backend(Arc::new(backend));
    let alice = Caller::new("human:alice");
    let commit = |ts: i64, id: &str, tags: Vec<&str>, body: Value| {
        clock.store(ts, Ordering::Relaxed);
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    owner: "human:alice".into(),
                    body,
                }],
            )
            .unwrap();
    };
    commit(1000, "p1", vec!["post", "ui-polish"], json!({"text": "old post", "channel": "ui-polish"}));
    commit(1500, "p-task", vec!["post", "task"], json!({"text": "task-post"}));
    commit(1600, "p-note", vec!["post", "note"], json!({"text": "note-post"}));
    commit(2000, "m1", vec!["message", "channel:ops"], json!({"body": "msg 1", "channel": "ops"}));
    commit(3000, "m2", vec!["message", "channel:main"], json!({"body": "msg 2", "channel": "main"}));

    clock.store(4000, Ordering::Relaxed);
    let rep = impromptu_swarm::consolidate_main_channel(&store).unwrap();
    assert_eq!(rep.migrated_messages, 2);

    let (st1, v1, _) = query_channel_feed_with_stats(
        &store,
        &FeedQueryParams { limit: Some(2), ..Default::default() },
        MAIN_CHANNEL,
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st1, StatusCode::OK);
    let p1_ids: Vec<&str> =
        v1["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(p1_ids, vec!["m1", "m2"]);
    assert_eq!(v1["has_more"], json!(true));

    let nc = &v1["next_cursor"];
    let (st2, v2, _) = query_channel_feed_with_stats(
        &store,
        &FeedQueryParams {
            limit: Some(2),
            before_ts: nc["before_ts"].as_i64(),
            before_id: nc["before_id"].as_str().map(str::to_string),
            ..Default::default()
        },
        MAIN_CHANNEL,
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st2, StatusCode::OK);
    let p2_ids: Vec<&str> =
        v2["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(p2_ids, vec!["p1"]);
    assert_eq!(v2["has_more"], json!(false));
    assert_eq!(v2["posts"][0]["body"]["created_at"], json!(1000));
}

#[test]
fn channel_and_thread_feed_attach_live_activity_and_clear_on_end_or_stale() {
    use impromptu_store::{Caller, MemoryBackend, NodePutReq};
    use impromptu_swarm::{
        actor_upsert, configure_swarm_store, promote_turn_activity, record_turn_end,
        record_turn_start, ActorUpsertReq,
    };
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;

    let clk = Arc::new(AtomicI64::new(1_700_000_000_000));
    let c = Arc::clone(&clk);
    let store = Store::from_backend(Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))),
    ));
    configure_swarm_store(&store);
    let alice = Caller::human("alice").unwrap();
    actor_upsert(
        &store,
        &alice,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    for (id, ts) in [("m-idle", 1_000), ("m-active", 2_000)] {
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![MESSAGE_TAG.into()],
                    body: json!({ "body": id, "created_at": ts }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    record_turn_start(&store, "lead", &json!({ "node_id": "m-active" }), None).unwrap();
    let (_, v, _) =
        query_channel_feed_with_opts(&store, &FeedQueryParams::default(), MAIN_CHANNEL, 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    let posts = v["posts"].as_array().unwrap();
    let idle = posts.iter().find(|p| p["id"] == "m-idle").unwrap();
    let active = posts.iter().find(|p| p["id"] == "m-active").unwrap();
    assert_eq!(idle["activity"], Value::Null);
    assert_eq!(active["activity"], json!({ "phase": "looking", "agents": ["lead"] }));

    promote_turn_activity(&store, "lead").unwrap();
    let (_, tv) = query_thread_feed(&store, &FeedQueryParams::default(), "m-active", 60)
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(tv["root"]["activity"], json!({ "phase": "working", "agents": ["lead"] }));

    // Exceeding stale_after_secs (60s) hides stale activity without mutating the store.
    clk.fetch_add(61_000, Ordering::SeqCst);
    let (_, stale_v) = query_thread_feed(&store, &FeedQueryParams::default(), "m-active", 60)
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(stale_v["root"]["activity"], Value::Null);

    // Fresh heartbeat + record_turn_end clears immediately.
    clk.fetch_sub(60_000, Ordering::SeqCst);
    record_turn_end(&store, "lead", None).unwrap();
    let (_, done_v) = query_thread_feed(&store, &FeedQueryParams::default(), "m-active", 60)
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(done_v["root"]["activity"], Value::Null);
    assert_eq!(done_v["thread_activity"], Value::Null);

    // Reply-level activity attaches strictly to the active reply in thread feed while
    // channel feed rolls up to the parent root with a sticky first-in primary slot.
    actor_upsert(
        &store,
        &alice,
        ActorUpsertReq {
            id: Some("worker1".into()),
            handles: vec!["agent:worker1".into(), "role:worker".into()],
            ..Default::default()
        },
    )
    .unwrap();
    for (id, ts) in [("r-old", 3_000), ("r-a", 4_000), ("r-b", 5_000)] {
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![MESSAGE_TAG.into()],
                    body: json!({ "body": id, "thread_id": "m-active", "reply_to": "m-active", "created_at": ts }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .edge_put_kind(
                &alice,
                id,
                &impromptu_store::Handle::Node("m-active".into()),
                "reply_to",
            )
            .unwrap();
    }
    record_turn_start(
        &store,
        "lead",
        &json!({ "thread_id": "m-active", "node_id": "r-a" }),
        None,
    )
    .unwrap();
    promote_turn_activity(&store, "lead").unwrap();
    clk.fetch_add(250, Ordering::SeqCst);
    record_turn_start(
        &store,
        "worker1",
        &json!({ "thread_id": "m-active", "node_id": "r-b" }),
        None,
    )
    .unwrap();
    promote_turn_activity(&store, "worker1").unwrap();

    let (_, rv) = query_thread_feed(&store, &FeedQueryParams::default(), "m-active", 60)
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(rv["root"]["activity"], Value::Null);
    assert_eq!(
        rv["thread_activity"],
        json!({ "phase": "working", "agents": ["lead", "worker1"] })
    );
    let replies = rv["replies"].as_array().unwrap();
    let reply_act = |id: &str| replies.iter().find(|r| r["id"] == id).unwrap()["activity"].clone();
    assert_eq!(reply_act("r-old"), Value::Null);
    assert_eq!(reply_act("r-a"), json!({ "phase": "working", "agents": ["lead"] }));
    assert_eq!(reply_act("r-b"), json!({ "phase": "working", "agents": ["worker1"] }));

    let (_, cv, _) =
        query_channel_feed_with_opts(&store, &FeedQueryParams::default(), MAIN_CHANNEL, 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    let root_post = cv["posts"].as_array().unwrap().iter().find(|p| p["id"] == "m-active").unwrap();
    assert_eq!(
        root_post["activity"],
        json!({ "phase": "working", "agents": ["lead", "worker1"] })
    );

    record_turn_end(&store, "lead", None).unwrap();
    let (_, cv2, _) =
        query_channel_feed_with_opts(&store, &FeedQueryParams::default(), MAIN_CHANNEL, 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    let root_post2 = cv2["posts"].as_array().unwrap().iter().find(|p| p["id"] == "m-active").unwrap();
    assert_eq!(root_post2["activity"], json!({ "phase": "working", "agents": ["worker1"] }));
}

#[test]
fn channel_and_thread_cursor_pagination_handles_ties_live_tail_and_bad_cursor() {
    let clock = Arc::new(AtomicI64::new(5_000));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::SeqCst)));
    let store = Store::from_backend(Arc::new(backend));
    let alice = Caller::new("human:alice");

    // 7 channel roots sharing the exact same millisecond (5_000), plus mixed ASCII case/order.
    let mut expected_roots = vec!["m-A", "m-B", "m-a", "m-b", "m-c", "m-d", "m-e"];
    expected_roots.sort();
    let root_ops: Vec<CommitOp> = expected_roots
        .iter()
        .map(|id| CommitOp::PutNode {
            id: Some((*id).to_string()),
            tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
            owner: "human:alice".into(),
            body: json!({ "body": format!("root {id}") }),
        })
        .collect();
    store.commit_as(&alice, &[], &root_ops).unwrap();

    // Edit the oldest root at a later timestamp; immutable node_tag_index created_at stays 5_000.
    clock.store(9_000, Ordering::SeqCst);
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("m-A".into()),
                tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "root m-A edited" }),
            }],
        )
        .unwrap();

    // 5 replies to m-e sharing the exact same millisecond (6_000).
    clock.store(6_000, Ordering::SeqCst);
    let expected_replies = vec!["r-1", "r-2", "r-3", "r-4", "r-5"];
    let mut rep_ops = Vec::new();
    for id in &expected_replies {
        rep_ops.push(CommitOp::PutNode {
            id: Some((*id).to_string()),
            tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
            owner: "human:alice".into(),
            body: json!({ "body": format!("reply {id}"), "thread_id": "m-e" }),
        });
        rep_ops.push(CommitOp::PutEdge {
            actor: "human:alice".into(),
            src: (*id).to_string(),
            dst: impromptu_store::Handle::Node("m-e".into()),
            kind: Some("reply_to".into()),
        });
    }
    store.commit_as(&alice, &[], &rep_ops).unwrap();

    // before_id without before_ts must fail fast with 400 Bad Request on both endpoints.
    let bad = FeedQueryParams { before_id: Some("m-c".into()), ..Default::default() };
    assert_eq!(
        query_channel_feed(&store, &bad, MAIN_CHANNEL, 60).unwrap_err().0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        query_thread_feed(&store, &bad, "m-e", 60).unwrap_err().0,
        StatusCode::BAD_REQUEST
    );

    // Page backward through channel roots (limit=3), inserting a live tail message mid-walk.
    let mut collected_roots: Vec<String> = Vec::new();
    let mut cursor: Option<(i64, String)> = None;
    let mut pages = 0usize;
    let mut edited_created_at = None;
    loop {
        let q = FeedQueryParams {
            limit: Some(3),
            before_ts: cursor.as_ref().map(|c| c.0),
            before_id: cursor.as_ref().map(|c| c.1.clone()),
            ..Default::default()
        };
        let (_, val) = query_channel_feed(&store, &q, MAIN_CHANNEL, 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        let posts = val["posts"].as_array().unwrap();
        let mut page_ids = Vec::new();
        for p in posts {
            let id = p["id"].as_str().unwrap().to_string();
            if id == "m-A" {
                edited_created_at = p["created_at"].as_i64();
            }
            page_ids.push(id);
        }
        page_ids.extend(collected_roots);
        collected_roots = page_ids;
        pages += 1;
        if pages == 1 {
            clock.store(12_000, Ordering::SeqCst);
            store
                .commit_as(
                    &alice,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("m-live".into()),
                        tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                        owner: "human:alice".into(),
                        body: json!({ "body": "live tail" }),
                    }],
                )
                .unwrap();
        }
        if val["has_more"] == json!(true) {
            let nc = &val["next_cursor"];
            cursor = Some((
                nc["before_ts"].as_i64().unwrap(),
                nc["before_id"].as_str().unwrap().to_string(),
            ));
        } else {
            assert_eq!(val["next_cursor"], Value::Null);
            break;
        }
        assert!(pages <= 5, "channel cursor failed to terminate");
    }
    assert_eq!(pages, 3);
    assert_eq!(collected_roots, expected_roots);
    assert_eq!(edited_created_at, Some(5_000));

    // Page backward through tied thread replies (limit=2), inserting a live reply mid-walk.
    let mut collected_replies: Vec<String> = Vec::new();
    let mut rcur: Option<(i64, String)> = None;
    let mut rpages = 0usize;
    loop {
        let q = FeedQueryParams {
            limit: Some(2),
            before_ts: rcur.as_ref().map(|c| c.0),
            before_id: rcur.as_ref().map(|c| c.1.clone()),
            ..Default::default()
        };
        let (_, val) = query_thread_feed(&store, &q, "m-e", 60)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
        assert_eq!(val["root"]["created_at"], json!(5_000));
        let mut page_ids: Vec<String> = val["replies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                assert_eq!(r["created_at"], json!(6_000));
                r["id"].as_str().unwrap().to_string()
            })
            .collect();
        page_ids.extend(collected_replies);
        collected_replies = page_ids;
        rpages += 1;
        if rpages == 1 {
            clock.store(13_000, Ordering::SeqCst);
            store
                .commit_as(
                    &alice,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some("r-live".into()),
                            tags: vec![MESSAGE_TAG.into(), "channel:main".into()],
                            owner: "human:alice".into(),
                            body: json!({ "body": "live reply", "thread_id": "m-e" }),
                        },
                        CommitOp::PutEdge {
                            actor: "human:alice".into(),
                            src: "r-live".into(),
                            dst: impromptu_store::Handle::Node("m-e".into()),
                            kind: Some("reply_to".into()),
                        },
                    ],
                )
                .unwrap();
        }
        if val["has_more"] == json!(true) {
            let nc = &val["next_cursor"];
            rcur = Some((
                nc["before_ts"].as_i64().unwrap(),
                nc["before_id"].as_str().unwrap().to_string(),
            ));
        } else {
            assert_eq!(val["next_cursor"], Value::Null);
            break;
        }
        assert!(rpages <= 5, "thread cursor failed to terminate");
    }
    assert_eq!(rpages, 3);
    assert_eq!(collected_replies, expected_replies);
}

#[test]
fn thread_feed_resolves_nested_reply_id_routed_channel_and_deleted_404() {
    let clock = Arc::new(AtomicI64::new(1000));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
    let store = Store::from_backend(Arc::new(backend));
    let alice = Caller::new("human:alice");

    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("channel:impromptu".into()),
                    tags: vec!["channel".into(), "user_channel".into()],
                    owner: "human:alice".into(),
                    body: json!({ "name": "impromptu", "label": "impromptu", "source": "user" }),
                },
                CommitOp::PutNode {
                    id: Some("task-99".into()),
                    tags: vec!["task".into(), "channel:impromptu".into()],
                    owner: "human:alice".into(),
                    body: json!({ "title": "Old task", "channel": "impromptu" }),
                },
                CommitOp::PutNode {
                    id: Some("old-root".into()),
                    tags: vec!["message".into()],
                    owner: "human:alice".into(),
                    body: json!({ "text": "Old root", "node_id": "task-99", "created_at": 1000 }),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "old-root".into(),
                    dst: impromptu_store::Handle::Node("task-99".into()),
                    kind: None,
                },
            ],
        )
        .unwrap();
    clock.store(1001, Ordering::Relaxed);
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r1".into()),
                    tags: vec!["message".into()],
                    owner: "human:alice".into(),
                    body: json!({ "text": "Reply 1", "reply_to": "old-root", "created_at": 1001 }),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "r1".into(),
                    dst: impromptu_store::Handle::Node("old-root".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();
    clock.store(1002, Ordering::Relaxed);
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r2".into()),
                    tags: vec!["message".into()],
                    owner: "human:alice".into(),
                    body: json!({ "text": "Nested reply 2", "reply_to": "r1", "created_at": 1002 }),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "r2".into(),
                    dst: impromptu_store::Handle::Node("r1".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();

    let (st, v) = query_thread_feed(&store, &FeedQueryParams::default(), "r2", DEFAULT_STALE_AFTER_SECS)
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["thread_root_id"], json!("old-root"));
    assert_eq!(v["channel"], json!("impromptu"));
    assert_eq!(v["root"]["id"], json!("old-root"));
    let r_ids: Vec<&str> = v["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert_eq!(r_ids, vec!["r1", "r2"]);

    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::DeleteNode {
                id: "old-root".into(),
                actor: alice.principal.clone(),
            }],
        )
        .unwrap();
    let err = query_thread_feed(&store, &FeedQueryParams::default(), "old-root", DEFAULT_STALE_AFTER_SECS)
        .unwrap_err();
    assert_eq!(err.0, StatusCode::NOT_FOUND);
}

#[test]
fn channel_feed_hides_escalation_replies_from_root_and_shows_in_thread() {
    let clock = Arc::new(AtomicI64::new(1000));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
    let store = Store::from_backend(Arc::new(backend));
    let human = Caller::new("human:owner");
    let lead = Caller::new("agent:lead");
    let root_id = "msg-01a29a13-9c20-7019-b8fb-d1eb19c5a1ff";
    store
        .commit_as(
            &human,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("channel:jax-native".into()),
                    tags: vec!["channel".into(), "user_channel".into()],
                    owner: human.principal.clone(),
                    body: json!({ "name": "jax-native", "label": "jax-native", "source": "user" }),
                },
                CommitOp::PutNode {
                    id: Some(root_id.into()),
                    tags: vec!["message".into(), "channel:jax-native".into()],
                    owner: human.principal.clone(),
                    body: json!({ "body": "Root question", "channel": "jax-native", "created_at": 1000 }),
                },
            ],
        )
        .unwrap();
    clock.store(1001, Ordering::Relaxed);
    store
        .commit_as(
            &human,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r1".into()),
                    tags: vec!["message".into(), "channel:jax-native".into()],
                    owner: human.principal.clone(),
                    body: json!({
                        "body": "Follow-up reply",
                        "channel": "jax-native",
                        "node_id": root_id,
                        "thread_id": root_id,
                        "created_at": 1001
                    }),
                },
                CommitOp::PutEdge {
                    actor: human.principal.clone(),
                    src: "r1".into(),
                    dst: impromptu_store::Handle::Node(root_id.into()),
                    kind: None,
                },
            ],
        )
        .unwrap();
    clock.store(1002, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[
                // Legacy escalation shape (`thread_id` omitted, `node_id: root_id`)
                CommitOp::PutNode {
                    id: Some("node-1797884258111-6".into()),
                    tags: vec!["message".into(), "channel:jax-native".into()],
                    owner: lead.principal.clone(),
                    body: json!({
                        "body": "⚠️ **@lead** could not respond (429)",
                        "channel": "jax-native",
                        "node_id": root_id,
                        "created_at": 1002
                    }),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "node-1797884258111-6".into(),
                    dst: impromptu_store::Handle::Node(root_id.into()),
                    kind: None,
                },
            ],
        )
        .unwrap();
    clock.store(1003, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[
                // Fixed escalation shape (`thread_id: root_id`, `node_id: root_id`)
                CommitOp::PutNode {
                    id: Some("err-fixed".into()),
                    tags: vec!["message".into(), "channel:jax-native".into()],
                    owner: lead.principal.clone(),
                    body: json!({
                        "body": "⚠️ **@lead** could not respond (503)",
                        "channel": "jax-native",
                        "node_id": root_id,
                        "thread_id": root_id,
                        "created_at": 1003
                    }),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "err-fixed".into(),
                    dst: impromptu_store::Handle::Node(root_id.into()),
                    kind: None,
                },
            ],
        )
        .unwrap();

    clock.store(1004, Ordering::Relaxed);
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("self-root-citing-node".into()),
                tags: vec!["message".into(), "channel:jax-native".into()],
                owner: human.principal.clone(),
                body: json!({
                    "body": "New root post referencing earlier thread",
                    "channel": "jax-native",
                    "thread_id": "self-root-citing-node",
                    "node_id": root_id,
                    "created_at": 1004
                }),
            }],
        )
        .unwrap();

    let (st, feed, _) = query_channel_feed_with_stats(&store, &FeedQueryParams::default(), "jax-native")
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st, StatusCode::OK);
    let root_ids: Vec<&str> = feed["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert_eq!(root_ids, vec![root_id, "self-root-citing-node"]);

    let (st, thread) = query_thread_feed(&store, &FeedQueryParams::default(), root_id, DEFAULT_STALE_AFTER_SECS)
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st, StatusCode::OK);
    let replies = thread["replies"].as_array().unwrap();
    let reply_ids: Vec<&str> = replies.iter().map(|x| x["id"].as_str().unwrap()).collect();
    assert_eq!(reply_ids, vec!["r1", "node-1797884258111-6", "err-fixed"]);
    assert_eq!(replies[1]["body"]["thread_id"], json!(root_id));
}

#[test]
fn default_limit_is_multi_screen_and_sparse_channels_and_reply_summaries_are_page_scoped() {
    let clock = Arc::new(AtomicI64::new(1000));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
    let store = Store::from_backend(Arc::new(backend));
    let alice = Caller::new("human:alice");
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker");
    let reviewer = Caller::new("agent:reviewer");

    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("channel:sparse".into()),
                    tags: vec!["channel".into(), "user_channel".into()],
                    owner: "human:alice".into(),
                    body: json!({ "name": "sparse", "label": "sparse", "source": "user" }),
                },
                CommitOp::PutNode {
                    id: Some("channel:imp::flywheel".into()),
                    tags: vec!["channel".into(), "plugin_channel".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "id": "imp::flywheel",
                        "source": "plugin",
                        "plugin": "flywheel",
                        "label": "flywheel",
                        "enabled": true,
                        "show_in_chat": true,
                        "visible": true,
                        "order": 10
                    }),
                },
                CommitOp::PutNode {
                    id: Some("unrelated-note".into()),
                    tags: vec!["note".into(), "global_only_tag".into()],
                    owner: "human:alice".into(),
                    body: json!({ "title": "not in feed" }),
                },
            ],
        )
        .unwrap();

    // 3 sparse roots at the very beginning of history (two sharing the same timestamp).
    clock.store(1001, Ordering::Relaxed);
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("sp-a".into()),
                    tags: vec!["message".into(), "channel:sparse".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "sparse a", "channel": "sparse" }),
                },
                CommitOp::PutNode {
                    id: Some("sp-b".into()),
                    tags: vec!["message".into(), "channel:sparse".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "sparse b", "channel": "sparse" }),
                },
            ],
        )
        .unwrap();
    clock.store(1002, Ordering::Relaxed);
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("sp-c".into()),
                tags: vec!["message".into(), "channel:sparse".into()],
                owner: "human:alice".into(),
                body: json!({ "body": "sparse c", "channel": "sparse" }),
            }],
        )
        .unwrap();

    // 90 `main` roots (alternating untagged legacy and `channel:main`), plus a task-linked root
    // and a nested thread with a pruned plugin-channel reply subtree on `m-090`.
    for i in 1..=90 {
        clock.store(2000 + (i / 2) as i64, Ordering::Relaxed);
        let tags = if i % 2 == 0 {
            vec!["message".into(), "channel:main".into()]
        } else {
            vec!["message".into()]
        };
        store
            .commit_as(
                &alice,
                &[],
                &[CommitOp::PutNode {
                    id: Some(format!("m-{i:03}")),
                    tags,
                    owner: "human:alice".into(),
                    body: json!({ "body": format!("main #{i}") }),
                }],
            )
            .unwrap();
    }

    // 90 replies on `m-090` (including nested reply + 4 distinct authors) + 1 flywheel reply
    // subtree that must be excluded from `main`'s reply_summaries and thread feed.
    for i in 1..=90 {
        clock.store(3000 + (i / 2) as i64, Ordering::Relaxed);
        let caller = match i {
            1 => &lead,
            2 => &worker,
            3 => &reviewer,
            _ => &alice,
        };
        let parent = if i == 90 { "mr-089".to_string() } else { "m-090".to_string() };
        let rid = format!("mr-{i:03}");
        store
            .commit_as(
                caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(rid.clone()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: caller.principal.clone(),
                        body: json!({ "body": format!("rep #{i}"), "reply_to": parent }),
                    },
                    CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: rid,
                        dst: impromptu_store::Handle::Node(parent),
                        kind: Some("reply_to".into()),
                    },
                ],
            )
            .unwrap();
    }
    clock.store(3500, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("mr-fw".into()),
                    tags: vec!["message".into(), "channel:imp::flywheel".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "fw", "channel": "imp::flywheel", "reply_to": "m-090" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "mr-fw".into(),
                    dst: impromptu_store::Handle::Node("m-090".into()),
                    kind: Some("reply_to".into()),
                },
                CommitOp::PutNode {
                    id: Some("mr-fw-child".into()),
                    tags: vec!["message".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "under fw", "reply_to": "mr-fw" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "mr-fw-child".into(),
                    dst: impromptu_store::Handle::Node("mr-fw".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();

    // 120 newer flywheel roots + 1 reply on `m-001` (not on page 1 -> omitted from page 1 summaries).
    clock.store(4000, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("mr-old".into()),
                    tags: vec!["message".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "old reply", "reply_to": "m-001" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "mr-old".into(),
                    dst: impromptu_store::Handle::Node("m-001".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();
    let fw_ops: Vec<CommitOp> = (1..=120)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("fw-{i:03}")),
            tags: vec!["message".into(), "channel:imp::flywheel".into()],
            owner: "agent:lead".into(),
            body: json!({ "body": format!("fw #{i}"), "channel": "imp::flywheel" }),
        })
        .collect();
    clock.store(5000, Ordering::Relaxed);
    store.commit_as(&lead, &[], &fw_ops).unwrap();

    // Default channel feed returns 75 roots (multi-screen), then remaining 15 with zero gaps/dupes.
    let (st1, m1, stats1) =
        query_channel_feed_with_stats(&store, &FeedQueryParams::default(), "main")
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st1, StatusCode::OK);
    let p1: Vec<&str> =
        m1["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(p1.len(), DEFAULT_CHANNEL_LIMIT);
    assert_eq!(DEFAULT_CHANNEL_LIMIT, 75);
    assert_eq!(m1["has_more"], json!(true));
    assert_eq!(stats1.node_tag_batches, 1);
    assert!(stats1.node_gets <= 76, "got {stats1:?}");
    // Page-scoped tags exclude unrelated global tags.
    let tag_names: Vec<&str> =
        m1["tags"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(!tag_names.contains(&"global_only_tag"), "tags leaked globally: {tag_names:?}");
    assert!(!tag_names.contains(&"channel:imp::flywheel"), "tags leaked: {tag_names:?}");
    // Page-scoped reply_summaries cover m-090 (pruning mr-fw & mr-fw-child), omit off-page m-001.
    let sum90 = &m1["reply_summaries"]["m-090"];
    assert_eq!(sum90["count"], json!(90));
    assert_eq!(sum90["last_reply_id"], json!("mr-090"));
    assert_eq!(sum90["last_reply_at"], json!(3045));
    assert_eq!(sum90["authors"], json!(["agent:lead", "agent:worker", "agent:reviewer"]));
    assert!(m1["reply_summaries"].get("m-001").is_none());

    let nc = &m1["next_cursor"];
    let (_, m2, _) = query_channel_feed_with_stats(
        &store,
        &FeedQueryParams {
            before_ts: nc["before_ts"].as_i64(),
            before_id: nc["before_id"].as_str().map(str::to_string),
            ..Default::default()
        },
        "main",
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(m2["has_more"], json!(false));
    assert!(m2["next_cursor"].is_null());
    assert_eq!(m2["reply_summaries"]["m-001"]["count"], json!(1));
    let mut all_main: Vec<String> = m2["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    all_main.extend(p1.iter().map(|s| (*s).to_string()));
    let expected_main: Vec<String> = (1..=90).map(|i| format!("m-{i:03}")).collect();
    assert_eq!(all_main, expected_main);

    // Sparse channel fetches all 3 roots across a tie-breaking boundary with bounded stats.
    let (_, sp1, sp_stats) = query_channel_feed_with_stats(
        &store,
        &FeedQueryParams { limit: Some(2), ..Default::default() },
        "sparse",
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(sp1["has_more"], json!(true));
    assert_eq!(sp_stats.node_tag_batches, 1);
    assert_eq!(sp_stats.node_gets, 3);
    let sp1_ids: Vec<&str> =
        sp1["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(sp1_ids, vec!["sp-b", "sp-c"]);
    let snc = &sp1["next_cursor"];
    let (_, sp2, _) = query_channel_feed_with_stats(
        &store,
        &FeedQueryParams {
            limit: Some(2),
            before_ts: snc["before_ts"].as_i64(),
            before_id: snc["before_id"].as_str().map(str::to_string),
            ..Default::default()
        },
        "sparse",
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(sp2["has_more"], json!(false));
    let sp2_ids: Vec<&str> =
        sp2["posts"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(sp2_ids, vec!["sp-a"]);

    // Default thread feed returns 75 newest replies, then remaining 15, excluding flywheel subtree.
    let (_, t1) = query_thread_feed(
        &store,
        &FeedQueryParams::default(),
        "m-090",
        DEFAULT_STALE_AFTER_SECS,
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(DEFAULT_THREAD_LIMIT, 75);
    assert_eq!(t1["replies"].as_array().unwrap().len(), 75);
    assert_eq!(t1["has_more"], json!(true));
    let tnc = &t1["next_cursor"];
    let (_, t2) = query_thread_feed(
        &store,
        &FeedQueryParams {
            before_ts: tnc["before_ts"].as_i64(),
            before_id: tnc["before_id"].as_str().map(str::to_string),
            ..Default::default()
        },
        "m-090",
        DEFAULT_STALE_AFTER_SECS,
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(t2["has_more"], json!(false));
    let mut all_rep: Vec<String> = t2["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    all_rep.extend(
        t1["replies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string()),
    );
    let expected_rep: Vec<String> = (1..=90).map(|i| format!("mr-{i:03}")).collect();
    assert_eq!(all_rep, expected_rep);
}

#[test]
fn feed_and_thread_project_bounded_bidirectional_provenance() {
    use impromptu_swarm::{configure_swarm_store, reply_in_store, ReplyReq};
    use impromptu_tasks::{
        create_task_in_store, update_task_in_store, TaskCreateReq, TaskStatus, TaskUpdateReq,
        TasksConfig,
    };

    let cfg = TasksConfig::default();
    let clock = Arc::new(AtomicI64::new(1_000));
    let c2 = Arc::clone(&clock);
    let store = Store::from_backend(Arc::new(
        MemoryBackend::new().with_clock(Arc::new(move || c2.fetch_add(10, Ordering::Relaxed))),
    ));
    configure_swarm_store(&store);
    let alice = Caller::new("human:alice");
    let lead = Caller::new("agent:lead");

    // Seed 20 older roots (including one with a linked task outside page 1).
    let old_msg = reply_in_store(
        &store,
        &alice,
        ReplyReq { body: "Old request".into(), ..Default::default() },
    )
    .unwrap()
    .message;
    create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-old".into()),
            title: "Old task".into(),
            origin_message_id: Some(old_msg.id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    for i in 0..18 {
        reply_in_store(
            &store,
            &alice,
            ReplyReq { body: format!("Filler {i}"), ..Default::default() },
        )
        .unwrap();
    }

    let root = reply_in_store(
        &store,
        &alice,
        ReplyReq { body: "Build live provenance".into(), ..Default::default() },
    )
    .unwrap()
    .message;
    let rep = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            thread_id: Some(root.id.clone()),
            body: "Include back-links".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .message;
    let t_root = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("t-live".into()),
            title: "Live provenance".into(),
            origin_message_id: Some(root.id.clone()),
            origins: vec![rep.id.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    update_task_in_store(
        &store,
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "t-live".into(),
            status: Some(TaskStatus::InProgress),
            active_form: Some("Wiring api_feed".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // Channel page of size 5 inspects provenance strictly for the 5 returned posts.
    let (st, page, stats) = query_channel_feed_with_stats(
        &store,
        &FeedQueryParams { limit: Some(5), ..Default::default() },
        "main",
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stats.provenance_lookups, 5);
    let dg = page["derived_goals"].as_object().unwrap();
    assert!(!dg.contains_key(&old_msg.id), "off-page message must not be projected");
    let root_dg = dg.get(&root.id).unwrap().as_array().unwrap();
    assert_eq!(root_dg.len(), 1);
    assert_eq!(root_dg[0]["id"], json!("t-live"));
    assert_eq!(root_dg[0]["status"], json!("in_progress"));
    assert_eq!(root_dg[0]["active_form"], json!("Wiring api_feed"));

    // Human thread feed exposes both root & reply `derived_goals` without leaking task audit posts.
    let (_, hthread) =
        query_thread_feed(&store, &FeedQueryParams::default(), &root.id, DEFAULT_STALE_AFTER_SECS)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(hthread["replies"].as_array().unwrap().len(), 1);
    assert_eq!(hthread["derived_goals"][&root.id][0]["id"], json!("t-live"));
    assert_eq!(hthread["derived_goals"][&rep.id][0]["id"], json!("t-live"));
    assert_eq!(hthread["thread_origins"], json!([]));

    // Task thread exposes `thread_origins` linking back to the human message, and flags deletion.
    let task_tid = t_root.task.thread_id.clone().unwrap_or_else(|| t_root.task.id.clone());
    let (_, tthread) =
        query_thread_feed(&store, &FeedQueryParams::default(), &task_tid, DEFAULT_STALE_AFTER_SECS)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    let origins = tthread["thread_origins"].as_array().unwrap();
    assert_eq!(origins.len(), 2);
    assert_eq!(origins[0]["message_id"], json!(root.id));
    assert_eq!(origins[0]["primary"], json!(true));
    assert_eq!(origins[0]["snippet"], json!("Build live provenance"));
    assert_eq!(origins[1]["message_id"], json!(rep.id));
    assert_eq!(origins[1]["thread_id"], json!(root.id));

    store.node_delete(&alice, &root.id, None).unwrap();
    let (_, tthread_after) =
        query_thread_feed(&store, &FeedQueryParams::default(), &task_tid, DEFAULT_STALE_AFTER_SECS)
            .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(tthread_after["thread_origins"][0]["deleted"], json!(true));
    assert!(tthread_after["thread_origins"][1].get("deleted").is_none());
}

#[test]
fn channel_feed_head_ts_covers_off_page_replies_and_clock_skew_in_one_page() {
    let clock = Arc::new(AtomicI64::new(1_000));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
    let store = Store::from_backend(Arc::new(backend));
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker");

    // Older root (page 2 under limit=1) and newer root (page 1).
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("r-old".into()),
                tags: vec!["message".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "old root" }),
            }],
        )
        .unwrap();
    clock.store(2_000, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("r-new".into()),
                tags: vec!["message".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "new root" }),
            }],
        )
        .unwrap();

    // Reply on off-page `r-old` arrives far after `r-new`.
    clock.store(5_000, Ordering::Relaxed);
    store
        .commit_as(
            &worker,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("rep-old-1".into()),
                    tags: vec!["message".into()],
                    owner: "agent:worker".into(),
                    body: json!({ "body": "late reply", "reply_to": "r-old" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:worker".into(),
                    src: "rep-old-1".into(),
                    dst: impromptu_store::Handle::Node("r-old".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();

    // Even if the clock steps backward, `head_ts` still covers `rep-old-1` from the tag probe.
    clock.store(4_500, Ordering::Relaxed);
    let (st, p1) = query_channel_feed(
        &store,
        &FeedQueryParams { limit: Some(1), ..Default::default() },
        MAIN_CHANNEL,
        60,
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p1["posts"].as_array().unwrap().len(), 1);
    assert_eq!(p1["posts"][0]["id"], json!("r-new"));
    assert!(p1["reply_summaries"].get("r-old").is_none());
    assert_eq!(p1["head_ts"], json!(5_000));

    // When the clock advances (e.g. after a later edge/edit), `head_ts` reflects `now_ms`,
    // while a subsequent commit at 6_001 remains strictly above the sampled `head_ts`.
    clock.store(6_000, Ordering::Relaxed);
    let (_, p2) = query_channel_feed(
        &store,
        &FeedQueryParams { limit: Some(1), ..Default::default() },
        MAIN_CHANNEL,
        60,
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(p2["head_ts"], json!(6_000));

    clock.store(6_001, Ordering::Relaxed);
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PutNode {
                id: Some("r-after".into()),
                tags: vec!["message".into()],
                owner: "agent:worker".into(),
                body: json!({ "body": "after mark" }),
            }],
        )
        .unwrap();
    let (_, p3) = query_channel_feed(
        &store,
        &FeedQueryParams { limit: Some(1), ..Default::default() },
        MAIN_CHANNEL,
        60,
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(p3["posts"][0]["created_at"], json!(6_001));
    assert_eq!(p3["head_ts"], json!(6_001));
}

#[test]
fn reply_summaries_use_immutable_node_timestamps_and_emit_mention_ledger() {
    use impromptu_store::Handle;

    let clock = Arc::new(AtomicI64::new(1_000));
    let c2 = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c2.load(Ordering::Relaxed)));
    let store = Store::from_backend(Arc::new(backend));
    let owner = Caller::new("human:owner");
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker");
    let system = Caller::store();

    // Register imp::flywheel so both tag- and body.channel-routed reply subtrees stay pruned.
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("channel:imp::flywheel".into()),
                    tags: vec!["channel".into(), "plugin_channel".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "id": "imp::flywheel",
                        "source": "plugin",
                        "plugin": "flywheel",
                        "label": "flywheel",
                        "enabled": true,
                        "show_in_chat": true,
                        "visible": true,
                        "order": 10
                    }),
                },
                CommitOp::PutNode {
                    id: Some("root-mig".into()),
                    tags: vec!["message".into()],
                    owner: "human:owner".into(),
                    body: json!({ "body": "root", "author": "human:alex", "created_at": 1_000 }),
                },
                CommitOp::PutNode {
                    id: Some("root-long".into()),
                    tags: vec!["message".into()],
                    owner: "human:owner".into(),
                    body: json!({ "body": "long root", "author": "human:alex", "created_at": 1_000 }),
                },
            ],
        )
        .unwrap();

    // r1 (2000): owner reply with body.author=human:alex (legacy reply_to edge, rewritten last).
    clock.store(2_000, Ordering::Relaxed);
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r1-self".into()),
                    tags: vec!["message".into()],
                    owner: "human:owner".into(),
                    body: json!({ "body": "follow up", "author": "human:alex", "created_at": 2_000 }),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "r1-self".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();

    // r2 (3000): agent reply lacking body.created_at, with prose @alex + code/embed/URL/email/role noise,
    // later edited to v2 at 8000 (must keep immutable commit_ts=3000).
    clock.store(3_000, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r2-no-ca".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "initial" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "r2-no-ca".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: None,
                },
            ],
        )
        .unwrap();

    // r3 (4000): owner=human:owner but body.author=agent:lead, routed via body.to + mentions edge.
    clock.store(4_000, Ordering::Relaxed);
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r3-to-edge".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "body": "Inline `@code` <html-inline>@embed</html-inline> https://ex.test/@url a@mail @foo@bar.test @role:alex",
                        "author": "agent:lead",
                        "to": ["human:owner", "agent:worker", "role:lead"],
                        "created_at": 3_995
                    }),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "r3-to-edge".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: Some("replies_to".into()),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "r3-to-edge".into(),
                    dst: Handle::Human("sam".into()),
                    kind: Some("mentions".into()),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "r3-to-edge".into(),
                    dst: Handle::Agent("worker".into()),
                    kind: Some("mentions".into()),
                },
            ],
        )
        .unwrap();

    // r4 (5000): system/audit reply mentioning @alex (must omit mentions).
    clock.store(5_000, Ordering::Relaxed);
    store
        .commit_as(
            &system,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r4-audit".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "store".into(),
                    body: json!({ "body": "System @alex", "created_at": 5_000 }),
                },
                CommitOp::PutEdge {
                    actor: "store".into(),
                    src: "r4-audit".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();

    // r5 (6005 commit, 6000 body.created_at): nested latest reply under r3 with prose @alex.
    clock.store(6_005, Ordering::Relaxed);
    store
        .commit_as(
            &worker,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r5-nested".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:worker".into(),
                    body: json!({ "body": "@ALEX: done!", "created_at": 6_000 }),
                },
                CommitOp::PutEdge {
                    actor: "agent:worker".into(),
                    src: "r5-nested".into(),
                    dst: Handle::Node("r3-to-edge".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();

    // Body-channel-only plugin reply + nested child (must be pruned from main).
    clock.store(7_000, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("r-fw-body".into()),
                    tags: vec!["message".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "@alex hidden", "channel": "imp::flywheel", "created_at": 7_000 }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "r-fw-body".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: Some("replies_to".into()),
                },
                CommitOp::PutNode {
                    id: Some("r-fw-child".into()),
                    tags: vec!["message".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "@alex hidden child", "created_at": 7_001 }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "r-fw-child".into(),
                    dst: Handle::Node("r-fw-body".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();

    // Edit r2 to v2 at 8000 (still no body.created_at).
    clock.store(8_000, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("r2-no-ca".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "agent:lead".into(),
                body: json!({ "body": "Hey @alex, updated" }),
            }],
        )
        .unwrap();

    // Simulate store_migrate rewriting r2's edge at 90_000 and older r1-self's edge LAST at 95_000.
    clock.store(90_000, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::DeleteEdge {
                    actor: "agent:lead".into(),
                    src: "r2-no-ca".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: Some(String::new()),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "r2-no-ca".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();
    clock.store(95_000, Ordering::Relaxed);
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::DeleteEdge {
                    actor: "human:owner".into(),
                    src: "r1-self".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: Some("reply_to".into()),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "r1-self".into(),
                    dst: Handle::Node("root-mig".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();

    // 205 replies on root-long (with rl-001 edge rewritten at 99_000) to verify newest-200 truncation.
    for i in 1..=205 {
        clock.store(10_000 + i as i64, Ordering::Relaxed);
        let id = format!("rl-{i:03}");
        store
            .commit_as(
                &lead,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["message".into(), "channel:main".into()],
                        owner: "agent:lead".into(),
                        body: json!({
                            "body": if i == 205 { "@alex tail" } else { "msg" },
                            "created_at": 10_000 + i as i64
                        }),
                    },
                    CommitOp::PutEdge {
                        actor: "agent:lead".into(),
                        src: id,
                        dst: Handle::Node("root-long".into()),
                        kind: Some("replies_to".into()),
                    },
                ],
            )
            .unwrap();
    }
    clock.store(99_000, Ordering::Relaxed);
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::DeleteEdge {
                    actor: "agent:lead".into(),
                    src: "rl-001".into(),
                    dst: Handle::Node("root-long".into()),
                    kind: Some("replies_to".into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "rl-001".into(),
                    dst: Handle::Node("root-long".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();

    let (st, feed) = query_channel_feed(&store, &FeedQueryParams::default(), MAIN_CHANNEL, 60)
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st, StatusCode::OK);

    let sum = &feed["reply_summaries"]["root-mig"];
    assert_eq!(sum["count"], json!(5));
    assert_eq!(sum["last_reply_id"], json!("r5-nested"));
    assert_eq!(sum["last_reply_at"], json!(6_005));
    assert_eq!(sum["authors"], json!(["human:alex", "agent:lead", "store"]));
    assert!(sum.get("replies_truncated").is_none());
    assert_eq!(
        sum["replies"],
        json!([
            { "id": "r1-self", "seq": 2_000, "author": "human:alex" },
            { "id": "r2-no-ca", "seq": 3_000, "author": "agent:lead", "mentions": ["alex"] },
            { "id": "r3-to-edge", "seq": 3_995, "author": "agent:lead", "mentions": ["human:owner", "human:sam"] },
            { "id": "r4-audit", "seq": 5_000, "author": "store" },
            { "id": "r5-nested", "seq": 6_000, "author": "agent:worker", "mentions": ["alex"] },
        ])
    );

    let long_sum = &feed["reply_summaries"]["root-long"];
    assert_eq!(long_sum["count"], json!(205));
    assert_eq!(long_sum["last_reply_id"], json!("rl-205"));
    assert_eq!(long_sum["last_reply_at"], json!(10_205));
    assert_eq!(long_sum["replies_truncated"], json!(true));
    let long_replies = long_sum["replies"].as_array().expect("root-long replies");
    assert_eq!(long_replies.len(), 200);
    assert_eq!(long_replies[0]["id"], json!("rl-006"));
    assert_eq!(long_replies[199]["id"], json!("rl-205"));
    assert_eq!(long_replies[199]["mentions"], json!(["alex"]));

    // query_thread_feed also reports immutable node_tag_index created_at (3000, not rewritten edge 90_000).
    let (_, tf) = query_thread_feed(&store, &FeedQueryParams::default(), "root-mig", 60)
        .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    let r2 = tf["replies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "r2-no-ca")
        .expect("r2-no-ca in thread feed");
    assert_eq!(r2["created_at"], json!(3_000));
}

#[test]
fn derived_goals_batches_depends_on_and_slims_redundant_and_terminal_fields() {
    use impromptu_store::NodePutReq;
    use impromptu_tasks::{TaskStatus, EDGE_KIND_DEPENDS_ON, EDGE_KIND_DERIVED_FROM};

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let owner = impromptu_store::human_caller();
    let alice = Caller::human("alice").unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("msg-dg-1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                body: json!({ "body": "Ship S5a", "channel": "main", "created_at": 1_000 }),
                expected_version: None,
            },
        )
        .unwrap();
    for (id, st, body) in [
        (
            "task-dg-1",
            TaskStatus::Blocked,
            json!({
                "title": "Blocked 1",
                "status": "blocked",
                "active_form": "Waiting on dep",
                "summary": "Waiting on dep",
                "channel": "main",
            }),
        ),
        (
            "task-dg-2",
            TaskStatus::Blocked,
            json!({
                "title": "Blocked 2",
                "status": "blocked",
                "summary": "Blocked by 1 task: Prereq A",
                "channel": "main",
            }),
        ),
        (
            "task-dg-dep",
            TaskStatus::InProgress,
            json!({ "title": "Prereq A", "status": "in_progress" }),
        ),
        (
            "task-dg-done",
            TaskStatus::Done,
            json!({
                "title": "Done task",
                "status": "done",
                "active_form": "Completed cleanly",
                "summary": "Completed cleanly",
                "thread_id": "fw-done",
                "origin_message_id": "msg-dg-1",
            }),
        ),
    ] {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![TAG_TASK.into(), st.tag().into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }
    let msg_h = impromptu_store::Handle::Node("msg-dg-1".into());
    let dep_h = impromptu_store::Handle::Node("task-dg-dep".into());
    for src in ["task-dg-1", "task-dg-2", "task-dg-done"] {
        store.edge_put_kind(&owner, src, &msg_h, EDGE_KIND_DERIVED_FROM).unwrap();
    }
    store.edge_put_kind(&owner, "task-dg-1", &dep_h, EDGE_KIND_DEPENDS_ON).unwrap();
    store.edge_put_kind(&owner, "task-dg-2", &dep_h, EDGE_KIND_DEPENDS_ON).unwrap();

    let (st, fv, stats) = query_channel_feed_with_stats(
        &store,
        &FeedQueryParams { limit: Some(10), ..Default::default() },
        "main",
    )
    .unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stats.dep_edge_batches, 1, "both blocked tasks batched into 1 read_snapshot");
    assert_eq!(stats.edge_lists, 3);
    let dgs = fv["derived_goals"]["msg-dg-1"].as_array().unwrap();
    let b1 = dgs.iter().find(|x| x["id"] == "task-dg-1").unwrap();
    assert_eq!(b1["kind"], json!("task"));
    assert_eq!(b1["title"], json!("Blocked 1"));
    assert_eq!(b1["status"], json!("blocked"));
    assert_eq!(b1["channel"], json!("main"));
    assert_eq!(b1["active_form"], json!("Waiting on dep"));
    assert_eq!(b1["summary"], json!("Waiting on dep"));
    assert_eq!(b1["blocker"]["category"], json!("dependency"));
    assert_eq!(b1["blocker"]["summary"], json!("Blocked by 1 task: Prereq A"));
    assert!(b1.get("waiting_on").is_none(), "empty waiting_on omitted: {b1}");
    let b2 = dgs.iter().find(|x| x["id"] == "task-dg-2").unwrap();
    assert!(b2.get("summary").is_none(), "summary identical to blocker.summary slimmed: {b2}");
    assert_eq!(b2["blocker"]["summary"], json!("Blocked by 1 task: Prereq A"));
    let dn = dgs.iter().find(|x| x["id"] == "task-dg-done").unwrap();
    assert!(dn.get("active_form").is_none(), "terminal stale active_form slimmed: {dn}");
    assert_eq!(dn["summary"], json!("Completed cleanly"));
    assert_eq!(dn["thread_id"], json!("fw-done"));
    assert_eq!(dn["origin_message_id"], json!("msg-dg-1"));
    assert!(dn["updated_at"].as_i64().is_some());
}

fn feed_header_val<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
    raw_headers.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

#[test]
fn truncate_inline_body_caps_utf8_and_json_escapes_without_panic() {
    let trunc = |v: Value| truncate_inline_body(v).unwrap_or_else(|e| panic!("{}: {}", e.0, e.1));
    // Exact 16 KiB boundary stays untouched; 16 KiB + 1 truncates cleanly.
    let prefix = r#"{"text":""}"#.len();
    let exact = json!({ "text": "a".repeat(MAX_INLINE_FEED_BODY_BYTES - prefix) });
    assert_eq!(serde_json::to_vec(&exact).unwrap().len(), MAX_INLINE_FEED_BODY_BYTES);
    let (out_exact, trunc_exact) = trunc(exact.clone());
    assert_eq!(trunc_exact, None);
    assert_eq!(out_exact, exact);

    let over = json!({ "text": "a".repeat(MAX_INLINE_FEED_BODY_BYTES - prefix + 1) });
    let (out_over, trunc_over) = trunc(over);
    assert_eq!(trunc_over, Some(MAX_INLINE_FEED_BODY_BYTES + 1));
    assert!(serde_json::to_vec(&out_over).unwrap().len() <= MAX_INLINE_FEED_BODY_BYTES);

    // Multi-byte UTF-8 (2B/3B/4B) and JSON escapes straddling every offset around 16 KiB.
    for pad in 0..8 {
        let unit = "é漢🦀\"\\\n\u{0001}";
        let text = format!("{}{}", "x".repeat(pad), unit.repeat(2_000));
        let body = json!({
            "author": "agent:alice",
            "kind": "report",
            "title": "Boundary test",
            "text": text,
            "extra_blob": { "nested": "z".repeat(20_000) },
        });
        let orig_len = serde_json::to_vec(&body).unwrap().len();
        assert!(orig_len > MAX_INLINE_FEED_BODY_BYTES);
        let (capped, truncated) = trunc(body);
        assert_eq!(truncated, Some(orig_len));
        let capped_bytes = serde_json::to_vec(&capped).unwrap();
        assert!(
            capped_bytes.len() <= MAX_INLINE_FEED_BODY_BYTES,
            "pad={pad}: {} > {MAX_INLINE_FEED_BODY_BYTES}",
            capped_bytes.len()
        );
        assert_eq!(capped["author"], json!("agent:alice"));
        assert_eq!(capped["kind"], json!("report"));
        assert_eq!(capped["title"], json!("Boundary test"));
        let got_text = capped["text"].as_str().expect("truncated text remains a string");
        assert!(text.starts_with(got_text), "pad={pad}: must be a valid UTF-8 prefix");
        assert!(got_text.len() < text.len());
    }

    // Raw string, array, and object with no primary text key all respect the 16 KiB cap.
    let raw_s = Value::String("🦀漢".repeat(4_000));
    let raw_s_len = serde_json::to_vec(&raw_s).unwrap().len();
    let (cap_s, tr_s) = trunc(raw_s);
    assert_eq!(tr_s, Some(raw_s_len));
    assert!(serde_json::to_vec(&cap_s).unwrap().len() <= MAX_INLINE_FEED_BODY_BYTES);

    let arr = Value::Array((0..40).map(|i| json!({ "i": i, "p": "q".repeat(1_000) })).collect());
    let arr_len = serde_json::to_vec(&arr).unwrap().len();
    let (cap_arr, tr_arr) = trunc(arr);
    assert_eq!(tr_arr, Some(arr_len));
    assert!(serde_json::to_vec(&cap_arr).unwrap().len() <= MAX_INLINE_FEED_BODY_BYTES);

    let no_primary = json!({ "author": "agent:bob", "payload": "m".repeat(30_000) });
    let np_len = serde_json::to_vec(&no_primary).unwrap().len();
    let (cap_np, tr_np) = trunc(no_primary);
    assert_eq!(tr_np, Some(np_len));
    assert!(serde_json::to_vec(&cap_np).unwrap().len() <= MAX_INLINE_FEED_BODY_BYTES);
    assert_eq!(cap_np["author"], json!("agent:bob"));
}

#[tokio::test]
async fn feed_head_cache_exact_invalidation_isolation_and_node_body_expand() {
    use agent_test_common::http::raw_http;
    use impromptu_store::{open_store_path, NodePutReq};
    use impromptu_swarm::{
        apply_reaction_as_actor, ensure_reaction_tables, ReactReq, ReactionAction,
    };

    let tmp = tempfile::tempdir().unwrap();
    let p_db = tmp.path().join("primary.db");
    let s_db = tmp.path().join("secondary.db");
    let primary = open_store_path(&p_db).unwrap();
    let secondary = open_store_path(&s_db).unwrap();
    ensure_reaction_tables(&primary).unwrap();
    ensure_reaction_tables(&secondary).unwrap();

    let human = impromptu_store::human_caller();
    let alice = Caller::new("agent:alice");
    let put_msg = |store: &Store, caller: &Caller, id: &str, tags: &[&str], body: Value| {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    let secret = "m05-feed-cache-secret";
    let mut cfg = crate::ServerConfig::new(&p_db).with_store("secondary", &s_db);
    cfg.port = 0;
    cfg.auth_token = Some(secret.into());
    cfg.hot_reload = false;
    let srv = crate::start_server(cfg).await.unwrap();
    let addr = srv.addr();
    let bearer = format!("Bearer {secret}");
    let auth: &[(&str, &str)] = &[("Authorization", &bearer)];

    // Register two disjoint user channels: alpha and beta.
    for name in ["alpha", "beta"] {
        let body = json!({ "name": name }).to_string();
        let r = raw_http(
            addr,
            "POST",
            "/api/channels",
            &[("Authorization", &bearer), ("Content-Type", "application/json")],
            Some(body.as_str()),
        )
        .await;
        assert!(r.status == 200 || r.status == 201, "create {name}: {} {}", r.status, r.body());
    }

    // Seed messages across alpha (2), beta (1), main (1), and secondary main (same ID).
    put_msg(&primary, &alice, "a-1", &[MESSAGE_TAG, "channel:alpha"], json!({ "text": "alpha 1" }));
    std::thread::sleep(std::time::Duration::from_millis(2));
    put_msg(&primary, &alice, "a-2", &[MESSAGE_TAG, "channel:alpha"], json!({ "text": "alpha 2" }));
    put_msg(&primary, &alice, "b-1", &[MESSAGE_TAG, "channel:beta"], json!({ "text": "beta 1" }));
    put_msg(&primary, &alice, "shared-1", &[MESSAGE_TAG], json!({ "text": "primary main" }));
    put_msg(&secondary, &alice, "shared-1", &[MESSAGE_TAG], json!({ "text": "secondary main" }));

    let get_json = |path: String, extra: Vec<(&'static str, String)>| {
        let bearer = bearer.clone();
        async move {
            let mut hdrs: Vec<(&str, &str)> = vec![("Authorization", &bearer)];
            for (k, v) in &extra {
                hdrs.push((k, v.as_str()));
            }
            raw_http(addr, "GET", &path, &hdrs, None).await
        }
    };

    // Warm alpha, beta, and main.
    let ra0 = get_json("/api/feed?channel=alpha&limit=2".into(), vec![]).await;
    assert_eq!(ra0.status, 200, "{}", ra0.body());
    let etag_a0 = feed_header_val(&ra0.headers, "etag").unwrap().to_string();
    let rb0 = get_json("/api/feed?channel=beta&limit=2".into(), vec![]).await;
    assert_eq!(rb0.status, 200, "{}", rb0.body());
    let rm0 = get_json("/api/feed?channel=main&limit=2".into(), vec![]).await;
    assert_eq!(rm0.status, 200, "{}", rm0.body());
    let p_path = std::fs::canonicalize(&p_db).unwrap_or_else(|_| p_db.clone());
    let stat_path = if feed_head_cache_stats(&p_db, "alpha").builds > 0 { &p_db } else { &p_path };
    assert_eq!(feed_head_cache_stats(stat_path, "alpha").builds, 1);
    assert_eq!(feed_head_cache_stats(stat_path, "beta").builds, 1);
    assert_eq!(feed_head_cache_stats(stat_path, "main").builds, 1);

    // Repeat GET hits fast path (0 rebuilds) and honors If-None-Match -> 304.
    let ra_304 =
        get_json("/api/feed?channel=alpha&limit=2".into(), vec![("If-None-Match", etag_a0.clone())])
            .await;
    assert_eq!(ra_304.status, 304);
    let sa = feed_head_cache_stats(stat_path, "alpha");
    assert_eq!(sa.builds, 1);
    assert!(sa.fast_hits >= 1, "expected fast_hit, got {sa:?}");

    let assert_unrelated_preserved = |prev_beta_eh: u64, prev_main_eh: u64, step: &'static str| {
        let get_json = &get_json;
        async move {
            let rb = get_json("/api/feed?channel=beta&limit=2".into(), vec![]).await;
            assert_eq!(rb.status, 200, "{step}: {}", rb.body());
            let rm = get_json("/api/feed?channel=main&limit=2".into(), vec![]).await;
            assert_eq!(rm.status, 200, "{step}: {}", rm.body());
            let sb = feed_head_cache_stats(stat_path, "beta");
            let sm = feed_head_cache_stats(stat_path, "main");
            assert_eq!(sb.builds, 1, "{step}: beta must not rebuild ({sb:?})");
            assert_eq!(sm.builds, 1, "{step}: main must not rebuild ({sm:?})");
            assert!(sb.event_hits > prev_beta_eh, "{step}: beta expected event_hit ({sb:?})");
            assert!(sm.event_hits > prev_main_eh, "{step}: main expected event_hit ({sm:?})");
            (sb.event_hits, sm.event_hits)
        }
    };

    // 1. New message in alpha (a-3 pushes a-1 to the limit+1 sentinel, has_more=true).
    std::thread::sleep(std::time::Duration::from_millis(2));
    put_msg(&primary, &alice, "a-3", &[MESSAGE_TAG, "channel:alpha"], json!({ "text": "alpha 3" }));
    let ra1 = get_json("/api/feed?channel=alpha&limit=2".into(), vec![]).await;
    let va1: Value = serde_json::from_str(ra1.body()).unwrap();
    assert_eq!(va1["has_more"], json!(true));
    assert!(va1["posts"].as_array().unwrap().iter().any(|p| p["id"] == "a-3"));
    assert_eq!(feed_head_cache_stats(stat_path, "alpha").builds, 2);
    let (beh, meh) = assert_unrelated_preserved(0, 0, "new message").await;

    // 2. Edit message in alpha.
    put_msg(
        &primary,
        &alice,
        "a-3",
        &[MESSAGE_TAG, "channel:alpha"],
        json!({ "text": "alpha 3 edited" }),
    );
    let ra2 = get_json("/api/feed?channel=alpha&limit=2".into(), vec![]).await;
    let va2: Value = serde_json::from_str(ra2.body()).unwrap();
    let a3 = va2["posts"].as_array().unwrap().iter().find(|p| p["id"] == "a-3").unwrap();
    assert_eq!(a3["body"]["text"], json!("alpha 3 edited"));
    assert_eq!(feed_head_cache_stats(stat_path, "alpha").builds, 3);
    let (beh, meh) = assert_unrelated_preserved(beh, meh, "edit message").await;

    // 3. React (add + remove) on a-3 in alpha.
    apply_reaction_as_actor(
        &primary,
        &alice,
        "agent:alice",
        ReactReq {
            message_id: "a-3".into(),
            reaction: "👍".into(),
            action: Some(ReactionAction::Add),
            ..Default::default()
        },
    )
    .unwrap();
    let ra3 = get_json("/api/feed?channel=alpha&limit=2".into(), vec![]).await;
    let va3: Value = serde_json::from_str(ra3.body()).unwrap();
    assert_eq!(va3["reactions"]["a-3"].as_array().unwrap().len(), 1);
    assert_eq!(feed_head_cache_stats(stat_path, "alpha").builds, 4);
    let (beh, meh) = assert_unrelated_preserved(beh, meh, "reaction add").await;

    // 4. Viewer isolation: alice sees viewer_reacted=true, bob sees false, distinct ETags.
    let ra_alice = get_json(
        "/api/feed?channel=alpha&limit=2".into(),
        vec![("x-impromptu-principal", "agent:alice".into())],
    )
    .await;
    let ra_bob = get_json(
        "/api/feed?channel=alpha&limit=2".into(),
        vec![("x-impromptu-principal", "agent:bob".into())],
    )
    .await;
    let va_alice: Value = serde_json::from_str(ra_alice.body()).unwrap();
    let va_bob: Value = serde_json::from_str(ra_bob.body()).unwrap();
    assert_eq!(va_alice["reactions"]["a-3"][0]["viewer_reacted"], json!(true));
    assert_eq!(va_bob["reactions"]["a-3"][0]["viewer_reacted"], json!(false));
    assert_ne!(
        feed_header_val(&ra_alice.headers, "etag"),
        feed_header_val(&ra_bob.headers, "etag")
    );
    let builds_after_viewers = feed_head_cache_stats(stat_path, "alpha").builds;

    // Remove reaction -> invalidates alpha only.
    apply_reaction_as_actor(
        &primary,
        &alice,
        "agent:alice",
        ReactReq {
            message_id: "a-3".into(),
            reaction: "👍".into(),
            action: Some(ReactionAction::Remove),
            ..Default::default()
        },
    )
    .unwrap();
    let ra4 = get_json("/api/feed?channel=alpha&limit=2".into(), vec![]).await;
    let va4: Value = serde_json::from_str(ra4.body()).unwrap();
    assert!(va4["reactions"].get("a-3").is_none_or(|v| v.as_array().is_some_and(Vec::is_empty)));
    assert_eq!(feed_head_cache_stats(stat_path, "alpha").builds, builds_after_viewers + 1);
    let (beh, meh) = assert_unrelated_preserved(beh, meh, "reaction remove").await;

    // 5. Delete (limit+1) sentinel a-1 -> invalidates alpha has_more (true -> false), not beta/main.
    primary.node_delete(&alice, "a-1", None).unwrap();
    let ra5 = get_json("/api/feed?channel=alpha&limit=2".into(), vec![]).await;
    let va5: Value = serde_json::from_str(ra5.body()).unwrap();
    assert_eq!(va5["has_more"], json!(false));
    assert_eq!(feed_head_cache_stats(stat_path, "alpha").builds, builds_after_viewers + 2);
    let (beh, meh) = assert_unrelated_preserved(beh, meh, "delete sentinel").await;

    // Delete visible a-3 -> invalidates alpha only.
    primary.node_delete(&alice, "a-3", None).unwrap();
    let ra6 = get_json("/api/feed?channel=alpha&limit=2".into(), vec![]).await;
    let va6: Value = serde_json::from_str(ra6.body()).unwrap();
    assert!(!va6["posts"].as_array().unwrap().iter().any(|p| p["id"] == "a-3"));
    assert_eq!(feed_head_cache_stats(stat_path, "alpha").builds, builds_after_viewers + 3);
    let _ = assert_unrelated_preserved(beh, meh, "delete visible").await;

    // 6. Store isolation on /api/feed.
    let rs = get_json("/api/feed?channel=main&limit=2&store_id=secondary".into(), vec![]).await;
    assert_eq!(rs.status, 200, "{}", rs.body());
    let vs: Value = serde_json::from_str(rs.body()).unwrap();
    let vm: Value = serde_json::from_str(rm0.body()).unwrap();
    assert_eq!(vm["posts"][0]["body"]["text"], json!("primary main"));
    assert_eq!(vs["posts"][0]["body"]["text"], json!("secondary main"));

    // 7. 16 KiB inline body truncation + lossless GET /api/nodes/{id}/body + auth/store/ETag.
    let big_text = "alpha-漢🦀-\"quote\"-\n".repeat(2_200);
    let big_body = json!({ "author": "agent:alice", "text": big_text });
    let big_len = serde_json::to_vec(&big_body).unwrap().len();
    assert!(big_len > 40_000);
    put_msg(&primary, &alice, "big-1", &[MESSAGE_TAG, "channel:alpha"], big_body.clone());
    put_msg(&primary, &alice, "task-only", &[TAG_TASK], json!({ "title": "not a feed post" }));
    put_msg(
        &primary,
        &human,
        "owner-msg",
        &[MESSAGE_TAG, "visibility:owner_only"],
        json!({ "text": "owner secret" }),
    );
    put_msg(
        &primary,
        &alice,
        "priv-msg",
        &[MESSAGE_TAG, "visibility:private"],
        json!({ "text": "alice private" }),
    );

    let ra_big = get_json("/api/feed?channel=alpha&limit=5".into(), vec![]).await;
    let va_big: Value = serde_json::from_str(ra_big.body()).unwrap();
    let big_post = va_big["posts"].as_array().unwrap().iter().find(|p| p["id"] == "big-1").unwrap();
    assert_eq!(big_post["body_truncated"], json!(true));
    assert_eq!(big_post["body_bytes"], json!(big_len));
    assert!(serde_json::to_vec(&big_post["body"]).unwrap().len() <= MAX_INLINE_FEED_BODY_BYTES);
    assert!(big_text.starts_with(big_post["body"]["text"].as_str().unwrap()));

    // Unauthenticated -> 401; reserved principal -> 403; cross-store/unknown/non-feed/deleted -> 404.
    assert_eq!(raw_http(addr, "GET", "/api/nodes/big-1/body", &[], None).await.status, 401);
    assert_eq!(
        get_json(
            "/api/nodes/big-1/body".into(),
            vec![("x-impromptu-principal", "store".into())],
        )
        .await
        .status,
        403
    );
    assert_eq!(
        raw_http(addr, "GET", "/api/nodes/big-1/body?store_id=secondary", auth, None).await.status,
        404
    );
    assert_eq!(
        raw_http(addr, "GET", "/api/nodes/big-1/body?store_id=missing", auth, None).await.status,
        404
    );
    assert_eq!(raw_http(addr, "GET", "/api/nodes/task-only/body", auth, None).await.status, 404);
    assert_eq!(raw_http(addr, "GET", "/api/nodes/a-3/body", auth, None).await.status, 404);

    // Same ID in secondary returns secondary's body, never primary's.
    let sec_body: Value = serde_json::from_str(
        raw_http(addr, "GET", "/api/nodes/shared-1/body?store_id=secondary", auth, None)
            .await
            .body(),
    )
    .unwrap();
    assert_eq!(sec_body["body"]["text"], json!("secondary main"));

    // Visibility markers: owner_only & private.
    assert_eq!(
        get_json(
            "/api/nodes/owner-msg/body".into(),
            vec![("x-impromptu-principal", "agent:alice".into())],
        )
        .await
        .status,
        403
    );
    assert_eq!(raw_http(addr, "GET", "/api/nodes/owner-msg/body", auth, None).await.status, 200);
    assert_eq!(
        get_json(
            "/api/nodes/priv-msg/body".into(),
            vec![("x-impromptu-principal", "agent:bob".into())],
        )
        .await
        .status,
        403
    );
    assert_eq!(
        get_json(
            "/api/nodes/priv-msg/body".into(),
            vec![("x-impromptu-principal", "agent:alice".into())],
        )
        .await
        .status,
        200
    );

    // Lossless expand + ETag 304.
    let exp = raw_http(addr, "GET", "/api/nodes/big-1/body", auth, None).await;
    assert_eq!(exp.status, 200, "{}", exp.body());
    let exp_etag = feed_header_val(&exp.headers, "etag").unwrap().to_string();
    let exp_v: Value = serde_json::from_str(exp.body()).unwrap();
    assert_eq!(exp_v["ok"], json!(true));
    assert_eq!(exp_v["id"], json!("big-1"));
    assert_eq!(exp_v["body_truncated"], json!(false));
    assert_eq!(exp_v["body_bytes"], json!(big_len));
    assert_eq!(exp_v["body"], big_body);
    let exp_304 =
        get_json("/api/nodes/big-1/body".into(), vec![("If-None-Match", exp_etag)]).await;
    assert_eq!(exp_304.status, 304);

    // 8. Caller-scoped `ui_read_markers` + `store_uid` on `/api/feed` (silent commit invalidates
    //    only the mutated viewer's cached slot & ETag; other viewer, store, and untrusted stay isolated).
    let primary_uid = primary.sync_meta().unwrap().store_uid;
    let secondary_uid = secondary.sync_meta().unwrap().store_uid;
    assert_eq!(vm["store_uid"], json!(primary_uid));
    assert_eq!(vs["store_uid"], json!(secondary_uid));
    assert!(vm.get("read_markers").is_none(), "empty read_markers omitted");
    impromptu_swarm::ensure_read_marker_table(&primary).unwrap();

    let ha0 = get_json(
        "/api/feed?channel=beta&limit=2".into(),
        vec![("x-impromptu-principal", "human:alice".into())],
    )
    .await;
    let ha0_etag = feed_header_val(&ha0.headers, "etag").unwrap().to_string();
    let hb0 = get_json(
        "/api/feed?channel=beta&limit=2".into(),
        vec![("x-impromptu-principal", "human:bob".into())],
    )
    .await;
    let hb0_etag = feed_header_val(&hb0.headers, "etag").unwrap().to_string();
    let beta_builds_before = feed_head_cache_stats(stat_path, "beta").builds;
    let seq_before_rm = primary.head_seq().unwrap();

    let alice_pk = impromptu_swarm::read_marker_row_pk("human:alice", "main");
    let rm_body = json!({
        "client_op_id": "t413-rm-alice-1",
        "ops": [{
            "TablePut": {
                "table": impromptu_swarm::TABLE_UI_READ_MARKERS,
                "pk": { "Text": alice_pk },
                "values": {
                    "principal": { "Text": "human:alice" },
                    "scope_key": { "Text": "main" },
                    "last_read_seq": { "Int": 1_798_000_005_000_i64 }
                },
                "silent": true
            }
        }]
    })
    .to_string();
    let rm_res = raw_http(
        addr,
        "POST",
        "/api/commit",
        &[
            ("Authorization", &bearer),
            ("Content-Type", "application/json"),
            ("x-impromptu-principal", "human:alice"),
        ],
        Some(rm_body.as_str()),
    )
    .await;
    assert_eq!(rm_res.status, 200, "{}", rm_res.body());
    assert_eq!(primary.head_seq().unwrap(), seq_before_rm, "read marker commit stays silent");

    let ha1 = get_json(
        "/api/feed?channel=beta&limit=2".into(),
        vec![
            ("x-impromptu-principal", "human:alice".into()),
            ("If-None-Match", ha0_etag.clone()),
        ],
    )
    .await;
    assert_eq!(ha1.status, 200, "alice silent read_marker commit must bust cached ETag");
    let ha1_etag = feed_header_val(&ha1.headers, "etag").unwrap().to_string();
    assert_ne!(ha1_etag, ha0_etag);
    let ha1_v: Value = serde_json::from_str(ha1.body()).unwrap();
    assert_eq!(ha1_v["read_markers"], json!({ "main": 1_798_000_005_000_i64 }));
    assert_eq!(feed_head_cache_stats(stat_path, "beta").builds, beta_builds_before + 1);

    let hb1 = get_json(
        "/api/feed?channel=beta&limit=2".into(),
        vec![
            ("x-impromptu-principal", "human:bob".into()),
            ("If-None-Match", hb0_etag),
        ],
    )
    .await;
    assert_eq!(hb1.status, 304, "bob must not rebuild or see alice's read markers");
    assert_eq!(feed_head_cache_stats(stat_path, "beta").builds, beta_builds_before + 1);

    let ha_sec: Value = serde_json::from_str(
        get_json(
            "/api/feed?channel=main&limit=2&store_id=secondary".into(),
            vec![("x-impromptu-principal", "human:alice".into())],
        )
        .await
        .body(),
    )
    .unwrap();
    assert!(ha_sec.get("read_markers").is_none(), "secondary store must not leak primary markers");

    let ha_untrusted: Value = serde_json::from_str(
        get_json(
            "/api/feed?channel=beta&limit=2".into(),
            vec![
                ("x-impromptu-principal", "human:alice".into()),
                ("x-impromptu-tainted", "1".into()),
            ],
        )
        .await
        .body(),
    )
    .unwrap();
    assert!(ha_untrusted.get("read_markers").is_none(), "untrusted request omits read_markers");

    // Non-cached channel head (source_view) includes read_markers + store_uid;
    // thread head and older cursor pages omit read_markers to keep prefetches/paging lean.
    let ha_sv: Value = serde_json::from_str(
        get_json(
            "/api/feed?channel=beta&limit=2&source_view=chat".into(),
            vec![("x-impromptu-principal", "human:alice".into())],
        )
        .await
        .body(),
    )
    .unwrap();
    assert_eq!(ha_sv["store_uid"], json!(primary_uid));
    assert_eq!(ha_sv["read_markers"], json!({ "main": 1_798_000_005_000_i64 }));
    let ha_th: Value = serde_json::from_str(
        get_json(
            "/api/feed?thread_root_id=big-1&limit=2".into(),
            vec![("x-impromptu-principal", "human:alice".into())],
        )
        .await
        .body(),
    )
    .unwrap();
    assert_eq!(ha_th["store_uid"], json!(primary_uid));
    assert!(ha_th.get("read_markers").is_none(), "thread pages omit read_markers");
    let ha_cur: Value = serde_json::from_str(
        get_json(
            "/api/feed?channel=beta&limit=2&before_ts=1&before_id=z".into(),
            vec![("x-impromptu-principal", "human:alice".into())],
        )
        .await
        .body(),
    )
    .unwrap();
    assert!(ha_cur.get("read_markers").is_none(), "older cursor pages omit read_markers");
}
