//! Integration tests for domain-agnostic `QueryRequest::EventsPage`, batched
//! `QueryRequest::IncomingTrees`, and opt-in `Accept-Encoding: gzip` on
//! `POST /api/v1/query`.

use flate2::read::GzDecoder;
use impromptu_store::{
    CommitOp, Handle, IncomingTreeQuery, MemoryBackend, Node, ReadAuthContext, ReadAuthorizer,
    StoreBackend, StoreEvent, StoreReadFn, TagExclusion, OMITTED_ACTOR,
};
use impromptu_store_http::{
    parse_weak_etag, AuthScope, CommitRequest, DigestTokenAuthBackend, EventsPageQuery,
    EventsPageResult, HelloResponse, IncomingTreesQuery, IncomingTreesResult, Principal,
    QueryRequest, ReadProjectionOpts, StoreHttpHandle, StoreHttpServer, TokenGrant,
    MAX_INCOMING_TREES_LIMIT, MAX_INCOMING_TREES_ROOTS,
};
use reqwest::header;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;

fn client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

async fn spawn(server: StoreHttpServer) -> StoreHttpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    server.spawn(listener).expect("spawn")
}

fn make_auth(instance_id: &str) -> Arc<DigestTokenAuthBackend> {
    let auth = Arc::new(DigestTokenAuthBackend::new(instance_id));
    auth.insert(
        "owner",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "peer",
        TokenGrant::bearer(Principal::parse("agent:peer").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    auth
}

struct TestAclAuthorizer {
    deny_guarded: AtomicBool,
}

impl TestAclAuthorizer {
    fn new() -> Self {
        Self {
            deny_guarded: AtomicBool::new(false),
        }
    }
}

impl ReadAuthorizer for TestAclAuthorizer {
    fn name(&self) -> &str {
        "query-sync-acl"
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(ctx.is_human
            || node.id != "n:guarded"
            || !self.deny_guarded.load(Ordering::Acquire))
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        event.target == "acl:policy" || event.target == "node:acl:policy"
    }
}

fn decode_gzip_json(bytes: &[u8]) -> Value {
    let mut dec = GzDecoder::new(bytes);
    let mut raw = Vec::new();
    dec.read_to_end(&mut raw).expect("valid gzip stream");
    serde_json::from_slice(&raw).expect("valid JSON inside gzip")
}

#[tokio::test]
async fn events_page_cursor_resync_fences_and_etag_304() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let acl = Arc::new(TestAclAuthorizer::new());
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(make_auth("inst_ep_fence"))
        .read_authorizer(Arc::clone(&acl) as Arc<dyn ReadAuthorizer>)
        .rev_epoch("ep-fence-1")
        .sse_ring_capacity(16)
        .sse_max_gap(5)
        .build()
        .unwrap();
    let handle = spawn(server.clone()).await;
    let base = handle.base_url();
    let http = client();

    // Discovery advertises events_page and incoming_trees capabilities.
    let hello: HelloResponse = http
        .get(format!("{base}/api/hello"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hello.capabilities.contains(&"store.events_page_v1".to_string()));
    assert!(hello
        .capabilities
        .contains(&"store.incoming_trees_v1".to_string()));

    // Seed 4 events (seq 1..=4).
    for i in 1..=4 {
        let resp = http
            .post(format!("{base}/api/v1/commit"))
            .bearer_auth("owner")
            .json(&CommitRequest {
                ops: vec![CommitOp::PutNode {
                    id: Some(format!("n:e{i}")),
                    tags: vec!["item".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "idx": i }),
                }],
                ..Default::default()
            })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Normal events_page succeeds, stamps 6-part weak ETag + x-imp-rev-epoch, and 304s.
    let req = QueryRequest::EventsPage {
        query: EventsPageQuery {
            since_seq: 0,
            rev_epoch: Some("ep-fence-1".into()),
            acl_epoch: Some(1),
            kinds: vec!["node.put".into()],
            limit: Some(10),
            max_bytes: None,
        },
    };
    let r1 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers().get("x-imp-rev-epoch").unwrap(), "ep-fence-1");
    let etag1 = r1.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let parsed = parse_weak_etag(&etag1).expect("6-part weak etag");
    assert_eq!(parsed.domain, "query");
    assert_eq!(parsed.domain_rev, 4);
    assert_eq!(parsed.viewer_rev, 1);
    let body1: Value = r1.json().await.unwrap();
    let page1: EventsPageResult = serde_json::from_value(body1["result"].clone()).unwrap();
    assert!(!page1.resync_required);
    assert!(page1.resync_reason.is_none());
    assert_eq!(page1.events.len(), 4);
    assert_eq!(page1.next_since, 4);
    assert!(!page1.has_more);
    assert!(!page1.truncated);

    // If-None-Match -> 304 with empty body and x-imp-rev-epoch.
    let r304 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &etag1)
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(r304.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(r304.headers().get("x-imp-rev-epoch").unwrap(), "ep-fence-1");
    assert!(r304.bytes().await.unwrap().is_empty());

    // 1. since_seq > head_seq -> cursor_ahead.
    let ahead: Value = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 99,
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ahead["result"]["resync_required"], true);
    assert_eq!(ahead["result"]["resync_reason"], "cursor_ahead");
    assert_eq!(ahead["result"]["events"].as_array().unwrap().len(), 0);

    // 2. rev_epoch mismatch -> rev_epoch_changed.
    let bad_rev: Value = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 0,
                rev_epoch: Some("stale-epoch".into()),
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bad_rev["result"]["resync_required"], true);
    assert_eq!(bad_rev["result"]["resync_reason"], "rev_epoch_changed");
    assert_eq!(bad_rev["result"]["events"].as_array().unwrap().len(), 0);

    // 3. acl_epoch mismatch -> acl_changed.
    let bad_acl: Value = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 0,
                acl_epoch: Some(99),
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bad_acl["result"]["resync_required"], true);
    assert_eq!(bad_acl["result"]["resync_reason"], "acl_changed");
    assert_eq!(bad_acl["result"]["events"].as_array().unwrap().len(), 0);

    // 4. Prune events through seq 2 -> since_seq < events_floor_seq -> compacted.
    let prune = http
        .post(format!("{base}/api/v1/admin/prune-events"))
        .bearer_auth("owner")
        .json(&json!({ "through_seq": 2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(prune.status(), StatusCode::OK);
    let compacted: Value = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 1,
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(compacted["result"]["resync_required"], true);
    assert_eq!(compacted["result"]["resync_reason"], "compacted");
    assert_eq!(compacted["result"]["events"].as_array().unwrap().len(), 0);

    // 5. Commit an ACL-changing event (seq 5) -> scanning across it returns acl_changed
    // even when caller omits acl_epoch and filters for an unrelated kind.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("acl:policy".into()),
                tags: vec!["acl".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "rule": "strict" }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let in_window_acl: Value = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 2,
                kinds: vec!["edge.put".into()],
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(in_window_acl["result"]["resync_required"], true);
    assert_eq!(in_window_acl["result"]["resync_reason"], "acl_changed");
    assert_eq!(in_window_acl["result"]["events"].as_array().unwrap().len(), 0);
    assert!(in_window_acl["result"]["acl_epoch"].as_u64().unwrap() >= 2);

    // 6. Push head_seq - since_seq > sse_max_gap (5) -> gap_exceeded.
    for i in 6..=10 {
        http.post(format!("{base}/api/v1/commit"))
            .bearer_auth("owner")
            .json(&CommitRequest {
                ops: vec![CommitOp::PutNode {
                    id: Some(format!("n:e{i}")),
                    tags: vec!["item".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "idx": i }),
                }],
                ..Default::default()
            })
            .send()
            .await
            .unwrap();
    }
    let gap: Value = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 2,
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gap["result"]["resync_required"], true);
    assert_eq!(gap["result"]["resync_reason"], "gap_exceeded");
    assert_eq!(gap["result"]["events"].as_array().unwrap().len(), 0);

    // Validation bounds: limit == 0 and max_bytes == 0 -> 400.
    for bad in [
        EventsPageQuery {
            limit: Some(0),
            ..Default::default()
        },
        EventsPageQuery {
            max_bytes: Some(0),
            ..Default::default()
        },
        EventsPageQuery {
            kinds: vec!["   ".into()],
            ..Default::default()
        },
    ] {
        let resp = http
            .post(format!("{base}/api/v1/query"))
            .bearer_auth("owner")
            .json(&QueryRequest::EventsPage { query: bad })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn events_page_acl_filtered_pagination_and_max_bytes_progress() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(make_auth("inst_ep_page"))
        .rev_epoch("ep-page-1")
        .sse_max_gap(20_000)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Seed mixed visible and owner_only events.
    for i in 1..=6 {
        let mut tags = vec!["doc".to_string()];
        if i % 2 == 0 {
            tags.push("visibility:owner_only".to_string());
        }
        http.post(format!("{base}/api/v1/commit"))
            .bearer_auth("owner")
            .json(&CommitRequest {
                ops: vec![CommitOp::PutNode {
                    id: Some(format!("n:mix{i}")),
                    tags,
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "secret_marker": format!("payload-{i}"), "pad": "x".repeat(300) }),
                }],
                ..Default::default()
            })
            .send()
            .await
            .unwrap();
    }

    // Peer scans full range: sees only odd events, zero leakage of even events, next_since = 6.
    let mixed_resp = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 0,
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap();
    assert_eq!(mixed_resp.status(), StatusCode::OK);
    let raw_text = mixed_resp.text().await.unwrap();
    assert!(!raw_text.contains("n:mix2"));
    assert!(!raw_text.contains("payload-2"));
    assert!(!raw_text.contains("n:mix4"));
    assert!(!raw_text.contains("n:mix6"));
    let mixed_val: Value = serde_json::from_str(&raw_text).unwrap();
    let mixed: EventsPageResult = serde_json::from_value(mixed_val["result"].clone()).unwrap();
    let seqs: Vec<u64> = mixed.events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![1, 3, 5]);
    assert_eq!(mixed.next_since, 6);
    assert!(!mixed.has_more);

    // Seed an all-invisible window (seq 7..=12): next_since must strictly advance past it.
    for i in 7..=12 {
        http.post(format!("{base}/api/v1/commit"))
            .bearer_auth("owner")
            .json(&CommitRequest {
                ops: vec![CommitOp::PutNode {
                    id: Some(format!("n:hidden{i}")),
                    tags: vec!["doc".into(), "visibility:owner_only".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "hidden": i }),
                }],
                ..Default::default()
            })
            .send()
            .await
            .unwrap();
    }
    let invis_resp = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 6,
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap();
    let invis_raw = invis_resp.text().await.unwrap();
    assert!(!invis_raw.contains("n:hidden"));
    let invis_val: Value = serde_json::from_str(&invis_raw).unwrap();
    let invis: EventsPageResult = serde_json::from_value(invis_val["result"].clone()).unwrap();
    assert!(invis.events.is_empty());
    assert_eq!(invis.next_since, 12);
    assert!(!invis.has_more);

    // max_bytes mid-batch splitting: paginate through seq 1, 3, 5 with a tight byte budget.
    let mut cursor = 0u64;
    let mut collected = Vec::new();
    let mut saw_mid_batch_split = false;
    for _ in 0..10 {
        let resp = http
            .post(format!("{base}/api/v1/query"))
            .bearer_auth("peer")
            .json(&QueryRequest::EventsPage {
                query: EventsPageQuery {
                    since_seq: cursor,
                    max_bytes: Some(900),
                    ..Default::default()
                },
            })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v: Value = resp.json().await.unwrap();
        let page: EventsPageResult = serde_json::from_value(v["result"].clone()).unwrap();
        assert!(page.next_since > cursor, "cursor must strictly advance");
        if page.has_more {
            saw_mid_batch_split = true;
            assert_eq!(page.next_since, page.events.last().unwrap().seq);
        }
        collected.extend(page.events.into_iter().map(|e| e.seq));
        cursor = page.next_since;
        if !page.has_more {
            break;
        }
    }
    assert!(saw_mid_batch_split, "expected max_bytes split");
    assert_eq!(collected, vec![1, 3, 5]);
    assert_eq!(cursor, 12);

    // Single visible event exceeding max_bytes still makes forward progress and sets truncated.
    let tiny_resp = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 0,
                max_bytes: Some(64),
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap();
    assert_eq!(tiny_resp.status(), StatusCode::OK);
    let tiny_val: Value = tiny_resp.json().await.unwrap();
    let tiny: EventsPageResult = serde_json::from_value(tiny_val["result"].clone()).unwrap();
    assert_eq!(tiny.events.len(), 1);
    assert_eq!(tiny.events[0].seq, 1);
    assert!(tiny.truncated);
    assert!(tiny.has_more);
    assert_eq!(tiny.next_since, 1);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn incoming_trees_bounds_dedup_missing_parity_splitting_and_etag_parity() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let acl = Arc::new(TestAclAuthorizer::new());
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(make_auth("inst_it_batch"))
        .read_authorizer(Arc::clone(&acl) as Arc<dyn ReadAuthorizer>)
        .rev_epoch("it-epoch-1")
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Seed three roots: r1 (public), r2 (public), r_priv (owner_only), n:guarded (ACL-toggled).
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::PutNode {
                    id: Some("n:r1".into()),
                    tags: vec!["root".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "name": "r1" }),
                },
                CommitOp::PutNode {
                    id: Some("n:r2".into()),
                    tags: vec!["root".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "name": "r2" }),
                },
                CommitOp::PutNode {
                    id: Some("n:r_priv".into()),
                    tags: vec!["root".into(), "visibility:owner_only".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "name": "secret-root" }),
                },
                CommitOp::PutNode {
                    id: Some("n:guarded".into()),
                    tags: vec!["root".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "name": "guarded-root" }),
                },
                CommitOp::PutNode {
                    id: Some("n:c1".into()),
                    tags: vec!["leaf".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "text": "a".repeat(600) }),
                },
                CommitOp::PutNode {
                    id: Some("n:c2".into()),
                    tags: vec!["leaf".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "text": "b".repeat(600) }),
                },
                CommitOp::PutNode {
                    id: Some("n:c_priv".into()),
                    tags: vec!["leaf".into(), "visibility:owner_only".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "text": "secret-leaf" }),
                },
                CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "n:c1".into(),
                    dst: Handle::Node("n:r1".into()),
                    kind: Some("child_of".into()),
                },
                CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "n:c_priv".into(),
                    dst: Handle::Node("n:r1".into()),
                    kind: Some("child_of".into()),
                },
                CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "n:c2".into(),
                    dst: Handle::Node("n:r2".into()),
                    kind: Some("child_of".into()),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();

    // 1. Validation bounds: empty root_ids, > 50 root_ids, blank root_id, limit 0 or > 100 -> 400.
    let too_many: Vec<String> = (0..=MAX_INCOMING_TREES_ROOTS)
        .map(|i| format!("n:x{i}"))
        .collect();
    for bad in [
        IncomingTreesQuery {
            root_ids: vec![],
            ..Default::default()
        },
        IncomingTreesQuery {
            root_ids: too_many,
            ..Default::default()
        },
        IncomingTreesQuery {
            root_ids: vec!["   ".into()],
            ..Default::default()
        },
        IncomingTreesQuery {
            root_ids: vec!["n:r1".into()],
            limit: Some(0),
            ..Default::default()
        },
        IncomingTreesQuery {
            root_ids: vec!["n:r1".into()],
            limit: Some(MAX_INCOMING_TREES_LIMIT + 1),
            ..Default::default()
        },
    ] {
        let resp = http
            .post(format!("{base}/api/v1/query"))
            .bearer_auth("peer")
            .json(&QueryRequest::IncomingTrees {
                query: bad,
                opts: ReadProjectionOpts::default(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // 2. Dedup preserving first-seen order + identical missing placement for owner_only & absent.
    let batch_req = QueryRequest::IncomingTrees {
        query: IncomingTreesQuery {
            root_ids: vec![
                " n:r2 ".into(),
                "n:r_priv".into(),
                "n:r1".into(),
                "n:r2".into(),
                "n:does_not_exist".into(),
                "n:r1".into(),
            ],
            edge_kinds: vec!["child_of".into()],
            exclusion: TagExclusion::default(),
            limit: Some(50),
            ..Default::default()
        },
        opts: ReadProjectionOpts::default(),
    };
    let r_batch = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .json(&batch_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_batch.status(), StatusCode::OK);
    assert_eq!(r_batch.headers().get("x-imp-rev-epoch").unwrap(), "it-epoch-1");
    let batch_etag = r_batch
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let batch_raw = r_batch.text().await.unwrap();
    assert!(!batch_raw.contains("secret-root"));
    assert!(!batch_raw.contains("secret-leaf"));
    let batch_val: Value = serde_json::from_str(&batch_raw).unwrap();
    let batch: IncomingTreesResult =
        serde_json::from_value(batch_val["result"].clone()).unwrap();
    let returned_roots: Vec<&str> = batch.trees.iter().map(|t| t.root_id.as_str()).collect();
    assert_eq!(returned_roots, vec!["n:r2", "n:r1"]);
    assert_eq!(batch.missing, vec!["n:r_priv", "n:does_not_exist"]);
    assert!(!batch.has_more);
    assert!(batch.remaining_root_ids.is_empty());
    // Peer only sees visible child n:c1 under n:r1 (not n:c_priv).
    assert_eq!(batch.trees[1].result.items.len(), 1);
    assert_eq!(batch.trees[1].result.items[0].node.id, "n:c1");

    // Batch ETag -> 304 (even after an unrelated disjoint node commit).
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:unrelated_noise".into()),
                tags: vec!["noise".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "n": 1 }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let r_batch_304 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .header("if-none-match", &batch_etag)
        .json(&batch_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_batch_304.status(), StatusCode::NOT_MODIFIED);
    assert!(r_batch_304.bytes().await.unwrap().is_empty());

    // 3. Per-root ETag parity with standalone QueryRequest::IncomingTree -> 304.
    for entry in &batch.trees {
        let single_304 = http
            .post(format!("{base}/api/v1/query"))
            .bearer_auth("peer")
            .header("if-none-match", &entry.etag)
            .json(&QueryRequest::IncomingTree {
                query: IncomingTreeQuery {
                    root_id: entry.root_id.clone(),
                    edge_kinds: vec!["child_of".into()],
                    exclusion: TagExclusion::default(),
                    limit: Some(50),
                    ..Default::default()
                },
                opts: ReadProjectionOpts::default(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(
            single_304.status(),
            StatusCode::NOT_MODIFIED,
            "per-root etag for {} must 304 on standalone IncomingTree",
            entry.root_id
        );
    }

    // Editing a descendant of n:r1 invalidates batch_etag -> 200.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:c1".into()),
                tags: vec!["leaf".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "a".repeat(600), "v": 2 }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let r_batch_inv = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .header("if-none-match", &batch_etag)
        .json(&batch_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_batch_inv.status(), StatusCode::OK);

    // 4. Never returns 304 after a root becomes invisible (even without a store commit).
    let guarded_req = QueryRequest::IncomingTrees {
        query: IncomingTreesQuery {
            root_ids: vec!["n:r1".into(), "n:guarded".into()],
            edge_kinds: vec!["child_of".into()],
            ..Default::default()
        },
        opts: ReadProjectionOpts::default(),
    };
    let g1 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .json(&guarded_req)
        .send()
        .await
        .unwrap();
    assert_eq!(g1.status(), StatusCode::OK);
    let g_etag = g1.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let g1_val: Value = g1.json().await.unwrap();
    let g1_res: IncomingTreesResult = serde_json::from_value(g1_val["result"].clone()).unwrap();
    assert_eq!(g1_res.trees.len(), 2);

    acl.deny_guarded.store(true, Ordering::Release);
    let g2 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .header("if-none-match", &g_etag)
        .json(&guarded_req)
        .send()
        .await
        .unwrap();
    assert_eq!(
        g2.status(),
        StatusCode::OK,
        "revoked root visibility must not return 304 or 403"
    );
    let g2_val: Value = g2.json().await.unwrap();
    let g2_res: IncomingTreesResult = serde_json::from_value(g2_val["result"].clone()).unwrap();
    assert_eq!(
        g2_res.trees.iter().map(|t| t.root_id.as_str()).collect::<Vec<_>>(),
        vec!["n:r1"]
    );
    assert_eq!(g2_res.missing, vec!["n:guarded"]);

    // 5. max_bytes splitting returns exact remaining_root_ids, and oversized first tree still returns >= 1 tree.
    let split_resp = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .json(&QueryRequest::IncomingTrees {
            query: IncomingTreesQuery {
                root_ids: vec!["n:r1".into(), "n:r2".into()],
                edge_kinds: vec!["child_of".into()],
                max_bytes: Some(1_300),
                ..Default::default()
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(split_resp.status(), StatusCode::OK);
    let split_val: Value = split_resp.json().await.unwrap();
    let split: IncomingTreesResult = serde_json::from_value(split_val["result"].clone()).unwrap();
    assert_eq!(split.trees.len(), 1);
    assert_eq!(split.trees[0].root_id, "n:r1");
    assert!(split.has_more);
    assert!(split.truncated);
    assert_eq!(split.remaining_root_ids, vec!["n:r2"]);

    // Oversized single first tree (max_bytes = 64) still returns >= 1 tree with truncated = true.
    let tiny_split: Value = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("peer")
        .json(&QueryRequest::IncomingTrees {
            query: IncomingTreesQuery {
                root_ids: vec!["n:r1".into(), "n:r2".into()],
                edge_kinds: vec!["child_of".into()],
                max_bytes: Some(64),
                ..Default::default()
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tiny_res: IncomingTreesResult =
        serde_json::from_value(tiny_split["result"].clone()).unwrap();
    assert_eq!(tiny_res.trees.len(), 1);
    assert_eq!(tiny_res.trees[0].root_id, "n:r1");
    assert!(tiny_res.truncated);
    assert!(tiny_res.has_more);
    assert_eq!(tiny_res.remaining_root_ids, vec!["n:r2"]);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn gzip_negotiation_vary_and_304_on_query_sync() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(make_auth("inst_gzip_qs"))
        .rev_epoch("gz-epoch-1")
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Seed enough data to exceed GZIP_MIN_BYTES (1 KiB).
    for i in 1..=6 {
        http.post(format!("{base}/api/v1/commit"))
            .bearer_auth("owner")
            .json(&CommitRequest {
                ops: vec![CommitOp::PutNode {
                    id: Some(format!("n:gz{i}")),
                    tags: vec!["bulk".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "text": format!("compressible-payload-{}", "z".repeat(400)) }),
                }],
                ..Default::default()
            })
            .send()
            .await
            .unwrap();
    }

    let req = QueryRequest::EventsPage {
        query: EventsPageQuery {
            since_seq: 0,
            ..Default::default()
        },
    };

    // Uncompressed baseline (no Accept-Encoding).
    let r_plain = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_plain.status(), StatusCode::OK);
    assert!(r_plain.headers().get(header::CONTENT_ENCODING).is_none());
    let vary_plain = r_plain
        .headers()
        .get(header::VARY)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        vary_plain
            .split(',')
            .any(|t| t.trim().eq_ignore_ascii_case("Accept-Encoding")),
        "Vary missing Accept-Encoding: {vary_plain}"
    );
    let plain_etag = r_plain
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let plain_json: Value = r_plain.json().await.unwrap();

    // Accept-Encoding: gzip, deflate -> Content-Encoding: gzip, matching decompressed JSON & weak ETag.
    let r_gz = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header(header::ACCEPT_ENCODING, "gzip, deflate")
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_gz.status(), StatusCode::OK);
    assert_eq!(
        r_gz.headers()
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    let gz_etag = r_gz
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(gz_etag, plain_etag);
    assert!(gz_etag.starts_with("W/\""));
    let vary_gz = r_gz
        .headers()
        .get(header::VARY)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(vary_gz
        .split(',')
        .any(|t| t.trim().eq_ignore_ascii_case("Accept-Encoding")));
    let gz_bytes = r_gz.bytes().await.unwrap();
    let decoded = decode_gzip_json(&gz_bytes);
    assert_eq!(decoded, plain_json);

    // Accept-Encoding: gzip;q=0 -> no Content-Encoding.
    let r_q0 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header(header::ACCEPT_ENCODING, "gzip;q=0")
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_q0.status(), StatusCode::OK);
    assert!(r_q0.headers().get(header::CONTENT_ENCODING).is_none());
    assert_eq!(r_q0.json::<Value>().await.unwrap(), plain_json);

    // Sub-threshold response (since_seq == head_seq, ~200 B) -> no Content-Encoding even with gzip.
    let r_small = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header(header::ACCEPT_ENCODING, "gzip, deflate")
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 6,
                ..Default::default()
            },
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r_small.status(), StatusCode::OK);
    assert!(r_small.headers().get(header::CONTENT_ENCODING).is_none());

    // 304 Not Modified with Accept-Encoding: gzip -> omits Content-Encoding, empty body, keeps Vary.
    let r_304 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header(header::ACCEPT_ENCODING, "gzip, deflate")
        .header(header::IF_NONE_MATCH, &gz_etag)
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_304.status(), StatusCode::NOT_MODIFIED);
    assert!(r_304.headers().get(header::CONTENT_ENCODING).is_none());
    let vary_304 = r_304
        .headers()
        .get(header::VARY)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(vary_304
        .split(',')
        .any(|t| t.trim().eq_ignore_ascii_case("Accept-Encoding")));
    assert!(r_304.bytes().await.unwrap().is_empty());

    handle.shutdown().await.unwrap();
}
