//! Integration tests for 6-part weak ETags, `304 Not Modified` short-circuiting,
//! silent-table `table_revs` fencing, bounded reads & queries, and
//! `client_op_id` commit idempotency.

use flate2::read::GzDecoder;
use impromptu_store::{
    ColSpec, ColType, CommitOp, Handle, IncomingSummarySpec, IncomingTreeQuery, MemoryBackend,
    Node, NoopBackend, Precondition, ReadAuthContext, ReadAuthorizer, SqlVal, StoreBackend,
    StoreEvent, StoreRead, StoreReadFn, TableQuery, TableSpec, TagExclusion, TaggedPageQuery,
    OMITTED_ACTOR,
};
use impromptu_store_http::{
    parse_weak_etag, AuthScope, CommitRequest, DeviceAuthStore, DigestTokenAuthBackend, Principal,
    QueryRequest, ReadProjectionOpts, ReadRequest, StoreHttpHandle, StoreHttpServer,
    TableRevsRequest, TokenGrant,
};
use reqwest::{header, Client, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::net::TcpListener;

fn client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

async fn spawn(server: StoreHttpServer) -> StoreHttpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    server.spawn(listener).expect("spawn")
}

#[tokio::test]
async fn weak_etag_304_read_viewer_isolation_and_silent_table_revs() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_etag"));
    auth.insert(
        "owner",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "agent",
        TokenGrant::bearer(Principal::parse("agent:w1").unwrap(), AuthScope::Peer),
    )
    .unwrap();

    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(auth)
        .rev_epoch("epoch-1")
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Seed one public node and one owner_only node.
    let seed = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::PutNode {
                    id: Some("n:pub".into()),
                    tags: vec!["doc".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "title": "hello", "extra": "ignored" }),
                },
                CommitOp::PutNode {
                    id: Some("n:priv".into()),
                    tags: vec!["doc".into(), "visibility:owner_only".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "title": "hidden" }),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(seed.status(), StatusCode::OK);
    for hdr in [
        "x-imp-store-uid",
        "x-imp-store-schema-version",
        "x-imp-store-seq",
        "x-imp-store-floor-seq",
        "x-imp-protocol-version",
    ] {
        assert!(seed.headers().contains_key(hdr), "missing header {hdr}");
    }

    // Read sees strictly viewer-scoped nodes, emits 6-part weak ETag, and 304s cleanly.
    let read_req = ReadRequest::Read {
        read: StoreRead::Nodes {
            owner: None,
            tags: vec!["doc".into()],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: None,
        },
        opts: ReadProjectionOpts {
            fields: vec!["/title".into()],
            max_body_bytes: None,
        },
    };
    let r_owner = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_owner.status(), StatusCode::OK);
    let owner_etag = r_owner
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let parsed = parse_weak_etag(&owner_etag).expect("6-part weak etag");
    assert_eq!(parsed.domain, "read");
    assert!(owner_etag.starts_with("W/\""));
    assert!(!owner_etag.contains("human:owner"));
    let r_owner_body: Value = r_owner.json().await.unwrap();
    assert_eq!(r_owner_body["result"]["Nodes"].as_array().unwrap().len(), 2);

    // Wildcard '*' does not short-circuit 304.
    let r_star = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", "*")
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r_star.status(), StatusCode::OK);

    // Different viewer presenting owner's ETag gets 200 with filtered count = 1.
    let r1 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("agent")
        .header("if-none-match", &owner_etag)
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let r_etag = r1
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let r1_body: Value = r1.json().await.unwrap();
    assert_eq!(
        r1_body["result"]["Nodes"].as_array().unwrap().len(),
        1,
        "agent should only see non-owner_only node"
    );
    assert_eq!(
        r1_body["result"]["Nodes"][0]["body"],
        json!({ "/title": "hello" })
    );

    let r304 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("agent")
        .header("if-none-match", format!("W/\"other\", {r_etag}"))
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r304.status(), StatusCode::NOT_MODIFIED);
    assert!(r304.bytes().await.unwrap().is_empty());

    // Mutate store -> invalidates read ETags immediately -> 200.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:big".into()),
                tags: vec!["doc".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": "z".repeat(128) }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let r2 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("agent")
        .header("if-none-match", &r_etag)
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_ne!(r2.headers().get("etag").unwrap().to_str().unwrap(), r_etag);

    // max_body_bytes sets body_truncated: true.
    let trunc: Value = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("agent")
        .json(&ReadRequest::Read {
            read: StoreRead::Node { id: "n:big".into() },
            opts: ReadProjectionOpts {
                fields: vec![],
                max_body_bytes: Some(32),
            },
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trunc["body_truncated"], true);
    assert_eq!(trunc["result"]["Node"]["body"]["body_truncated"], true);

    // Unbounded Edges read is rejected with 400.
    assert_eq!(
        http.post(format!("{base}/api/v1/read"))
            .bearer_auth("agent")
            .json(&ReadRequest::Read {
                read: StoreRead::Edges {
                    src: None,
                    dst: None,
                    kind: None,
                },
                opts: ReadProjectionOpts::default(),
            })
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    // Silent table write (head_seq unchanged) invalidates table_revs and TableQuery ETags.
    let spec = TableSpec {
        name: "markers".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("seq", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    };
    http.post(format!("{base}/api/v1/tables/ensure"))
        .bearer_auth("owner")
        .json(&json!({ "tables": [&spec] }))
        .send()
        .await
        .unwrap();

    let tr_empty: Value = http
        .post(format!("{base}/api/v1/table_revs"))
        .bearer_auth("owner")
        .json(&json!({ "tables": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tr_empty["revs"], json!({}), "preserves Some({{}})");

    let tq_req = ReadRequest::Read {
        read: StoreRead::TableQuery {
            table: "markers".into(),
            query: TableQuery::new(),
        },
        opts: ReadProjectionOpts::default(),
    };
    let tq1 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&tq_req)
        .send()
        .await
        .unwrap();
    let tq_etag = tq1
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let seq_before = tq1
        .headers()
        .get("x-imp-store-seq")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let mut vals = BTreeMap::new();
    vals.insert("id".into(), SqlVal::Text("m1".into()));
    vals.insert("seq".into(), SqlVal::Int(42));
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::TablePut {
                table: "markers".into(),
                pk: SqlVal::Text("m1".into()),
                values: vals,
                actor: OMITTED_ACTOR.into(),
                silent: true,
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();

    let tq2 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", &tq_etag)
        .json(&tq_req)
        .send()
        .await
        .unwrap();
    assert_eq!(tq2.status(), StatusCode::OK, "silent write must bust ETag");
    assert_eq!(
        tq2.headers()
            .get("x-imp-store-seq")
            .unwrap()
            .to_str()
            .unwrap(),
        seq_before
    );

    // invalidate_acl busts ETag even without a commit.
    let tq2_etag = tq2
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    handle.invalidate_acl();
    assert_eq!(
        http.post(format!("{base}/api/v1/read"))
            .bearer_auth("owner")
            .header("if-none-match", &tq2_etag)
            .json(&tq_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // POST /api/v1/query supports tagged_page, incoming_tree, active_nodes_page + 304.
    let q_req = QueryRequest::TaggedPage {
        query: TaggedPageQuery {
            tag: "doc".into(),
            ..Default::default()
        },
        opts: ReadProjectionOpts::default(),
    };
    let q1 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("agent")
        .json(&q_req)
        .send()
        .await
        .unwrap();
    assert_eq!(q1.status(), StatusCode::OK);
    let q_etag = q1
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let q1_json: Value = q1.json().await.unwrap();
    assert_eq!(q1_json["result"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        http.post(format!("{base}/api/v1/query"))
            .bearer_auth("agent")
            .header("if-none-match", &q_etag)
            .json(&q_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_MODIFIED
    );

    assert_eq!(
        http.post(format!("{base}/api/v1/query"))
            .bearer_auth("agent")
            .json(&QueryRequest::IncomingTree {
                query: IncomingTreeQuery {
                    root_id: "n:pub".into(),
                    ..Default::default()
                },
                opts: ReadProjectionOpts::default(),
            })
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let active: Value = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("agent")
        .json(&QueryRequest::ActiveNodesPage {
            after_id: None,
            limit: Some(10),
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(active["result"].as_array().unwrap().len(), 2);

    // Option B: server-side /api/v1/projections/* is absent -> 404.
    assert_eq!(
        http.get(format!("{base}/api/v1/projections/sync.summary"))
            .bearer_auth("agent")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    handle.shutdown().await.unwrap();

    // Backend without table_revs (NoopBackend) preserves Ok(None) as JSON null.
    let auth2 = Arc::new(DigestTokenAuthBackend::new("inst_noop"));
    auth2
        .insert(
            "t",
            TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
        )
        .unwrap();
    let h2 = spawn(
        StoreHttpServer::builder(Arc::new(NoopBackend::new()))
            .auth_backend(auth2)
            .build()
            .unwrap(),
    )
    .await;
    let noop_tr: Value = http
        .post(format!("{}/api/v1/table_revs", h2.base_url()))
        .bearer_auth("t")
        .json(&json!({ "tables": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(noop_tr["revs"].is_null(), "preserves Ok(None): {noop_tr}");
    h2.shutdown().await.unwrap();
}

#[tokio::test]
async fn client_op_id_dedupe_and_mismatch_and_ignored_request_hash() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_dedupe"));
    auth.insert(
        "a1",
        TokenGrant::bearer(Principal::parse("agent:a1").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    let handle = spawn(
        StoreHttpServer::builder(backend)
            .auth_backend(auth)
            .build()
            .unwrap(),
    )
    .await;
    let base = handle.base_url();
    let http = client();

    let req = CommitRequest {
        preconditions: vec![Precondition::NodeVersion {
            id: "n:once".into(),
            expected: 0,
        }],
        ops: vec![CommitOp::PutNode {
            id: Some("n:once".into()),
            tags: vec!["note".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "v": 1 }),
        }],
        client_op_id: Some("op-dedupe-1".into()),
        request_hash: Some("f".repeat(64)),
        ..Default::default()
    };

    let first = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("a1")
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let f_json: Value = first.json().await.unwrap();
    let head_seq = f_json["head_seq"].as_u64().unwrap();
    assert_eq!(f_json.get("deduped").and_then(Value::as_bool), None);

    // Duplicate commit with identical client_op_id (even different bogus request_hash)
    // succeeds idempotently without double-applying or failing expected: 0.
    let mut retry = req.clone();
    retry.request_hash = Some("0".repeat(64));
    let second = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("a1")
        .json(&retry)
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    let s_json: Value = second.json().await.unwrap();
    assert_eq!(s_json["deduped"], true);
    assert_eq!(s_json["head_seq"].as_u64(), Some(head_seq));

    // Different payload reusing same client_op_id (even with matching spoofed request_hash)
    // returns 409 E_IDEMPOTENCY_MISMATCH.
    let mut changed = req.clone();
    changed.ops = vec![CommitOp::PutNode {
        id: Some("n:once".into()),
        tags: vec!["note".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "v": 2 }),
    }];
    let mismatch = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("a1")
        .json(&changed)
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status(), StatusCode::CONFLICT);
    let m_json: Value = mismatch.json().await.unwrap();
    assert_eq!(m_json["code"], "E_IDEMPOTENCY_MISMATCH");

    // Stale CAS with a new client_op_id returns 409 E_PRECONDITION_FAILED.
    changed.client_op_id = Some("op-dedupe-2".into());
    let cas = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("a1")
        .json(&changed)
        .send()
        .await
        .unwrap();
    assert_eq!(cas.status(), StatusCode::CONFLICT);
    let c_json: Value = cas.json().await.unwrap();
    assert_eq!(c_json["code"], "E_PRECONDITION_FAILED");

    handle.shutdown().await.unwrap();
}

fn make_kv_table(name: &str) -> TableSpec {
    TableSpec {
        name: name.into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("seq", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    }
}

fn kv_vals(id: &str, seq: i64) -> BTreeMap<String, SqlVal> {
    let mut vals = BTreeMap::new();
    vals.insert("id".into(), SqlVal::Text(id.into()));
    vals.insert("seq".into(), SqlVal::Int(seq));
    vals
}

fn owner_auth(inst: &str) -> Arc<DigestTokenAuthBackend> {
    let auth = Arc::new(DigestTokenAuthBackend::new(inst));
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

#[tokio::test]
async fn scoped_table_and_node_etags_ignore_unrelated_writes_and_invalidate_on_matches() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(owner_auth("inst_scoped_1"))
        .rev_epoch("epoch-scoped-1")
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    let markers_spec = make_kv_table("markers");
    let other_spec = make_kv_table("other");
    http.post(format!("{base}/api/v1/tables/ensure"))
        .bearer_auth("owner")
        .json(&json!({ "tables": [&markers_spec, &other_spec] }))
        .send()
        .await
        .unwrap();

    // Seed one doc node.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:doc1".into()),
                tags: vec!["doc".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 1 }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();

    // Prime ETags for table_revs(["markers"]), try_read_table("markers"), TableQuery("markers"),
    // and Nodes(tags=["doc"]).
    let tr_resp = http
        .post(format!("{base}/api/v1/table_revs"))
        .bearer_auth("owner")
        .json(&TableRevsRequest {
            tables: vec!["markers".into()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(tr_resp.status(), StatusCode::OK);
    assert_eq!(
        tr_resp.headers().get("x-imp-rev-epoch").unwrap(),
        "epoch-scoped-1"
    );
    let tr_etag = tr_resp.headers().get("etag").unwrap().to_str().unwrap().to_string();
    assert_eq!(parse_weak_etag(&tr_etag).unwrap().domain_rev, 0);

    let try_req = ReadRequest::TryReadTable {
        spec: markers_spec.clone(),
        read: StoreRead::TableQuery {
            table: "markers".into(),
            query: TableQuery::new(),
        },
    };
    let try_resp = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&try_req)
        .send()
        .await
        .unwrap();
    assert_eq!(try_resp.status(), StatusCode::OK);
    assert_eq!(
        try_resp.headers().get("x-imp-rev-epoch").unwrap(),
        "epoch-scoped-1"
    );
    let try_etag = try_resp.headers().get("etag").unwrap().to_str().unwrap().to_string();
    assert_eq!(parse_weak_etag(&try_etag).unwrap().domain_rev, 0);

    let tq_req = ReadRequest::Read {
        read: StoreRead::TableQuery {
            table: "markers".into(),
            query: TableQuery::new(),
        },
        opts: ReadProjectionOpts::default(),
    };
    let tq_resp = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&tq_req)
        .send()
        .await
        .unwrap();
    assert_eq!(tq_resp.status(), StatusCode::OK);
    let tq_etag = tq_resp.headers().get("etag").unwrap().to_str().unwrap().to_string();
    assert_eq!(parse_weak_etag(&tq_etag).unwrap().domain_rev, 0);

    let doc_req = ReadRequest::Read {
        read: StoreRead::Nodes {
            owner: None,
            tags: vec!["doc".into()],
            any_tags: vec![],
            exclude_tags: vec!["archived".into()],
            order_by: None,
            limit: None,
        },
        opts: ReadProjectionOpts::default(),
    };
    let doc_resp = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&doc_req)
        .send()
        .await
        .unwrap();
    assert_eq!(doc_resp.status(), StatusCode::OK);
    let doc_etag = doc_resp.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let doc_rev_initial = parse_weak_etag(&doc_etag).unwrap().domain_rev;
    assert_eq!(doc_rev_initial, 1);

    // Unrelated writes: other table, EmitEvent, and disjoint-tag node.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::TablePut {
                    table: "other".into(),
                    pk: SqlVal::Text("o1".into()),
                    values: kv_vals("o1", 7),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
                CommitOp::EmitEvent {
                    kind: "custom.telemetry".into(),
                    actor: "human:owner".into(),
                    target: "telemetry".into(),
                    payload: json!({ "n": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("n:other1".into()),
                    tags: vec!["other".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "v": 1 }),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();

    // All four scoped ETags must stay 304 despite head_seq advancing to 4!
    let tr_304 = http
        .post(format!("{base}/api/v1/table_revs"))
        .bearer_auth("owner")
        .header("if-none-match", &tr_etag)
        .json(&TableRevsRequest {
            tables: vec!["markers".into()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(tr_304.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        tr_304.headers().get("x-imp-rev-epoch").unwrap(),
        "epoch-scoped-1"
    );

    let try_304 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", &try_etag)
        .json(&try_req)
        .send()
        .await
        .unwrap();
    assert_eq!(try_304.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        try_304.headers().get("x-imp-rev-epoch").unwrap(),
        "epoch-scoped-1"
    );

    let tq_304 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", &tq_etag)
        .json(&tq_req)
        .send()
        .await
        .unwrap();
    assert_eq!(tq_304.status(), StatusCode::NOT_MODIFIED);

    let doc_304 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", &doc_etag)
        .json(&doc_req)
        .send()
        .await
        .unwrap();
    assert_eq!(doc_304.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        doc_304.headers().get("x-imp-rev-epoch").unwrap(),
        "epoch-scoped-1"
    );

    // Silent write to markers bumps markers table_rev (0 -> 1) with head_seq unchanged:
    // markers endpoints return 200 with domain_rev = 1 while doc_req remains 304.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::TablePut {
                table: "markers".into(),
                pk: SqlVal::Text("m1".into()),
                values: kv_vals("m1", 99),
                actor: OMITTED_ACTOR.into(),
                silent: true,
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();

    let tr_200 = http
        .post(format!("{base}/api/v1/table_revs"))
        .bearer_auth("owner")
        .header("if-none-match", &tr_etag)
        .json(&TableRevsRequest {
            tables: vec!["markers".into()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(tr_200.status(), StatusCode::OK);
    assert_eq!(
        parse_weak_etag(tr_200.headers().get("etag").unwrap().to_str().unwrap())
            .unwrap()
            .domain_rev,
        1
    );

    let try_200 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", &try_etag)
        .json(&try_req)
        .send()
        .await
        .unwrap();
    assert_eq!(try_200.status(), StatusCode::OK);
    assert_eq!(
        parse_weak_etag(try_200.headers().get("etag").unwrap().to_str().unwrap())
            .unwrap()
            .domain_rev,
        1
    );

    let tq_200 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", &tq_etag)
        .json(&tq_req)
        .send()
        .await
        .unwrap();
    assert_eq!(tq_200.status(), StatusCode::OK);
    assert_eq!(
        parse_weak_etag(tq_200.headers().get("etag").unwrap().to_str().unwrap())
            .unwrap()
            .domain_rev,
        1
    );

    assert_eq!(
        http.post(format!("{base}/api/v1/read"))
            .bearer_auth("owner")
            .header("if-none-match", &doc_etag)
            .json(&doc_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_MODIFIED
    );

    // Overwrite tracked n:doc1 dropping "doc" -> ["other"] must invalidate doc_req (200).
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:doc1".into()),
                tags: vec!["other".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 2 }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let doc_drop = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", &doc_etag)
        .json(&doc_req)
        .send()
        .await
        .unwrap();
    assert_eq!(doc_drop.status(), StatusCode::OK);
    let doc_etag2 = doc_drop.headers().get("etag").unwrap().to_str().unwrap().to_string();
    assert!(parse_weak_etag(&doc_etag2).unwrap().domain_rev > doc_rev_initial);

    // AddTags / RemoveTags on excluded tag invalidates doc_req and NodeTagEntries.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:doc2".into()),
                tags: vec!["doc".into(), "archived".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 1 }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let doc_r3 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&doc_req)
        .send()
        .await
        .unwrap();
    let doc_etag3 = doc_r3.headers().get("etag").unwrap().to_str().unwrap().to_string();

    let nte_req = ReadRequest::Read {
        read: StoreRead::NodeTagEntries {
            id: None,
            tag: Some("doc".into()),
            before_ts: None,
            before_id: None,
            limit: None,
        },
        opts: ReadProjectionOpts::default(),
    };
    let nte_r1 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&nte_req)
        .send()
        .await
        .unwrap();
    let nte_etag = nte_r1.headers().get("etag").unwrap().to_str().unwrap().to_string();

    // Remove excluded tag "archived" -> n:doc2 becomes visible -> 200.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::RemoveTags {
                id: "n:doc2".into(),
                tags: vec!["archived".into()],
                actor: OMITTED_ACTOR.into(),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        http.post(format!("{base}/api/v1/read"))
            .bearer_auth("owner")
            .header("if-none-match", &doc_etag3)
            .json(&doc_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // DeleteNode invalidates NodeTagEntries(tag="doc").
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::DeleteNode {
                id: "n:doc2".into(),
                actor: OMITTED_ACTOR.into(),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        http.post(format!("{base}/api/v1/read"))
            .bearer_auth("owner")
            .header("if-none-match", &nte_etag)
            .json(&nte_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // AfterCursor read must never emit an ETag.
    let ac = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&ReadRequest::Read {
            read: StoreRead::AfterCursor,
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(ac.status(), StatusCode::OK);
    assert!(ac.headers().get("etag").is_none());

    handle.shutdown().await.unwrap();

    // Backend returning table_revs = None emits no ETag on TableQuery/TryReadTable.
    let noop_handle = spawn(
        StoreHttpServer::builder(Arc::new(NoopBackend::new()))
            .auth_backend(owner_auth("inst_noop_2"))
            .build()
            .unwrap(),
    )
    .await;
    let noop_tq = http
        .post(format!("{}/api/v1/read", noop_handle.base_url()))
        .bearer_auth("owner")
        .json(&tq_req)
        .send()
        .await
        .unwrap();
    assert_eq!(noop_tq.status(), StatusCode::OK);
    assert!(noop_tq.headers().get("etag").is_none());
    let noop_try = http
        .post(format!("{}/api/v1/read", noop_handle.base_url()))
        .bearer_auth("owner")
        .json(&try_req)
        .send()
        .await
        .unwrap();
    assert_eq!(noop_try.status(), StatusCode::OK);
    assert!(noop_try.headers().get("etag").is_none());
    noop_handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn incoming_tree_and_tagged_page_summary_invalidate_on_descendant_edge_and_exclusion_changes() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(owner_auth("inst_tree"))
        .rev_epoch("epoch-tree")
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    let noise_spec = make_kv_table("noise");
    http.post(format!("{base}/api/v1/tables/ensure"))
        .bearer_auth("owner")
        .json(&json!({ "tables": [&noise_spec] }))
        .send()
        .await
        .unwrap();

    // Seed root, visible descendant d1, and excluded descendant d_hidden.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::PutNode {
                    id: Some("n:root".into()),
                    tags: vec!["root".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "v": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("n:d1".into()),
                    tags: vec!["leaf".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "text": "v1" }),
                },
                CommitOp::PutNode {
                    id: Some("n:d_hidden".into()),
                    tags: vec!["leaf".into(), "hidden".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "text": "secret" }),
                },
                CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "n:d1".into(),
                    dst: Handle::Node("n:root".into()),
                    kind: Some("child_of".into()),
                },
                CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "n:d_hidden".into(),
                    dst: Handle::Node("n:root".into()),
                    kind: Some("child_of".into()),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();

    let tree_req = QueryRequest::IncomingTree {
        query: IncomingTreeQuery {
            root_id: "n:root".into(),
            edge_kinds: vec!["child_of".into()],
            exclusion: TagExclusion {
                exclude_tags: vec!["hidden".into()],
                ..Default::default()
            },
            ..Default::default()
        },
        opts: ReadProjectionOpts::default(),
    };
    let page_req = QueryRequest::TaggedPage {
        query: TaggedPageQuery {
            tag: "root".into(),
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: vec!["child_of".into()],
                exclusion: TagExclusion {
                    exclude_tags: vec!["hidden".into()],
                    ..Default::default()
                },
                max_owners: 4,
                max_descendants: Some(64),
            }),
            ..Default::default()
        },
        opts: ReadProjectionOpts::default(),
    };

    let t1 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&tree_req)
        .send()
        .await
        .unwrap();
    assert_eq!(t1.status(), StatusCode::OK);
    assert_eq!(t1.headers().get("x-imp-rev-epoch").unwrap(), "epoch-tree");
    let mut tree_etag = t1.headers().get("etag").unwrap().to_str().unwrap().to_string();

    let p1 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&page_req)
        .send()
        .await
        .unwrap();
    assert_eq!(p1.status(), StatusCode::OK);
    let mut page_etag = p1.headers().get("etag").unwrap().to_str().unwrap().to_string();

    // Unrelated table.put and disjoint node write keep both queries at 304.
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::TablePut {
                    table: "noise".into(),
                    pk: SqlVal::Text("k1".into()),
                    values: kv_vals("k1", 1),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
                CommitOp::PutNode {
                    id: Some("n:disjoint".into()),
                    tags: vec!["unrelated".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "x": 1 }),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();

    let t_304 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &tree_etag)
        .json(&tree_req)
        .send()
        .await
        .unwrap();
    assert_eq!(t_304.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(t_304.headers().get("x-imp-rev-epoch").unwrap(), "epoch-tree");

    let p_304 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &page_etag)
        .json(&page_req)
        .send()
        .await
        .unwrap();
    assert_eq!(p_304.status(), StatusCode::NOT_MODIFIED);

    // 1. Editing existing descendant d1 invalidates both (200).
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:d1".into()),
                tags: vec!["leaf".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "v2" }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let t_edit = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &tree_etag)
        .json(&tree_req)
        .send()
        .await
        .unwrap();
    assert_eq!(t_edit.status(), StatusCode::OK);
    tree_etag = t_edit.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let p_edit = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &page_etag)
        .json(&page_req)
        .send()
        .await
        .unwrap();
    assert_eq!(p_edit.status(), StatusCode::OK);
    page_etag = p_edit.headers().get("etag").unwrap().to_str().unwrap().to_string();

    // 2. Removing excluded tag "hidden" from d_hidden invalidates both (200).
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::RemoveTags {
                id: "n:d_hidden".into(),
                tags: vec!["hidden".into()],
                actor: OMITTED_ACTOR.into(),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let t_unhide = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &tree_etag)
        .json(&tree_req)
        .send()
        .await
        .unwrap();
    assert_eq!(t_unhide.status(), StatusCode::OK);
    tree_etag = t_unhide.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let t_unhide_json: Value = t_unhide.json().await.unwrap();
    assert_eq!(t_unhide_json["result"]["items"].as_array().unwrap().len(), 2);

    let p_unhide = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &page_etag)
        .json(&page_req)
        .send()
        .await
        .unwrap();
    assert_eq!(p_unhide.status(), StatusCode::OK);
    page_etag = p_unhide.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let p_unhide_json: Value = p_unhide.json().await.unwrap();
    assert_eq!(
        p_unhide_json["result"]["items"][0]["incoming_summary"]["count"],
        2
    );

    // 3. Deleting descendant d_hidden invalidates both (200).
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::DeleteNode {
                id: "n:d_hidden".into(),
                actor: OMITTED_ACTOR.into(),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let t_del = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &tree_etag)
        .json(&tree_req)
        .send()
        .await
        .unwrap();
    assert_eq!(t_del.status(), StatusCode::OK);
    tree_etag = t_del.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let p_del = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &page_etag)
        .json(&page_req)
        .send()
        .await
        .unwrap();
    assert_eq!(p_del.status(), StatusCode::OK);
    page_etag = p_del.headers().get("etag").unwrap().to_str().unwrap().to_string();

    // 4. Adding and deleting an incoming edge invalidates both (200).
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::PutNode {
                    id: Some("n:d2".into()),
                    tags: vec!["leaf".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "text": "d2" }),
                },
                CommitOp::PutEdge {
                    actor: OMITTED_ACTOR.into(),
                    src: "n:d2".into(),
                    dst: Handle::Node("n:root".into()),
                    kind: Some("child_of".into()),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let t_edge_add = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &tree_etag)
        .json(&tree_req)
        .send()
        .await
        .unwrap();
    assert_eq!(t_edge_add.status(), StatusCode::OK);
    tree_etag = t_edge_add.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let p_edge_add = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &page_etag)
        .json(&page_req)
        .send()
        .await
        .unwrap();
    assert_eq!(p_edge_add.status(), StatusCode::OK);
    page_etag = p_edge_add.headers().get("etag").unwrap().to_str().unwrap().to_string();

    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::DeleteEdge {
                actor: OMITTED_ACTOR.into(),
                src: "n:d2".into(),
                dst: Handle::Node("n:root".into()),
                kind: Some("child_of".into()),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        http.post(format!("{base}/api/v1/query"))
            .bearer_auth("owner")
            .header("if-none-match", &tree_etag)
            .json(&tree_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/query"))
            .bearer_auth("owner")
            .header("if-none-match", &page_etag)
            .json(&page_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 5. Whitespace-padded root_id is normalized so descendant edits never return stale 304.
    let padded_tree_req = QueryRequest::IncomingTree {
        query: IncomingTreeQuery {
            root_id: "  n:root  ".into(),
            edge_kinds: vec!["child_of".into()],
            ..Default::default()
        },
        opts: ReadProjectionOpts::default(),
    };
    let pt1 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .json(&padded_tree_req)
        .send()
        .await
        .unwrap();
    assert_eq!(pt1.status(), StatusCode::OK);
    let padded_etag = pt1
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(
        http.post(format!("{base}/api/v1/query"))
            .bearer_auth("owner")
            .header("if-none-match", &padded_etag)
            .json(&padded_tree_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_MODIFIED
    );
    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:d1".into()),
                tags: vec!["leaf".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "text": "d1-v3-padded" }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    let pt2 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth("owner")
        .header("if-none-match", &padded_etag)
        .json(&padded_tree_req)
        .send()
        .await
        .unwrap();
    assert_eq!(pt2.status(), StatusCode::OK);
    let pt2_json: Value = pt2.json().await.unwrap();
    assert_eq!(pt2_json["result"]["items"][0]["node"]["body"]["text"], "d1-v3-padded");

    handle.shutdown().await.unwrap();
}

struct AclMarkerAuthorizer {
    deny_node: AtomicBool,
}

impl AclMarkerAuthorizer {
    fn new() -> Self {
        Self {
            deny_node: AtomicBool::new(false),
        }
    }
}

impl ReadAuthorizer for AclMarkerAuthorizer {
    fn name(&self) -> &str {
        "acl-marker"
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(ctx.is_human || node.id != "n:guarded" || !self.deny_node.load(Ordering::Acquire))
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        event.target.starts_with("acl:policy")
    }
}

#[tokio::test]
async fn durable_rev_epoch_checkpoint_survives_restart_replays_offline_and_rotates_fail_closed() {
    let state_dir = TempDir::new().unwrap();
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let acl = Arc::new(AclMarkerAuthorizer::new());
    let http = client();

    // Boot 1: with explicit rev_state_dir, seed n:doc and bump acl_epoch via invalidate_acl().
    let s1 = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(owner_auth("inst_cp"))
        .read_authorizer(Arc::clone(&acl) as Arc<dyn ReadAuthorizer>)
        .rev_state_dir(state_dir.path())
        .build()
        .unwrap();
    let epoch1 = s1.rev_epoch().to_string();
    let h1 = spawn(s1).await;
    let b1 = h1.base_url();

    http.post(format!("{b1}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("n:doc".into()),
                tags: vec!["doc".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 1 }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    h1.invalidate_acl();

    let doc_req = ReadRequest::Read {
        read: StoreRead::Nodes {
            owner: None,
            tags: vec!["doc".into()],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: None,
        },
        opts: ReadProjectionOpts::default(),
    };
    let r1 = http
        .post(format!("{b1}/api/v1/read"))
        .bearer_auth("owner")
        .json(&doc_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers().get("x-imp-rev-epoch").unwrap(), &epoch1);
    let etag1 = r1.headers().get("etag").unwrap().to_str().unwrap().to_string();
    let parsed1 = parse_weak_etag(&etag1).unwrap();
    assert_eq!(parsed1.viewer_rev, 2, "acl_epoch bumped before shutdown");
    h1.shutdown().await.unwrap();

    // Offline unrelated commit while server is stopped.
    backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("n:offline_other".into()),
                tags: vec!["other".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 1 }),
            }],
        )
        .unwrap();

    // Boot 2: preserves rev_epoch, monotonic acl_epoch (2, never 1), and 304 on untouched "doc".
    let s2 = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(owner_auth("inst_cp"))
        .read_authorizer(Arc::clone(&acl) as Arc<dyn ReadAuthorizer>)
        .rev_state_dir(state_dir.path())
        .build()
        .unwrap();
    assert_eq!(s2.rev_epoch(), epoch1);
    let h2 = spawn(s2).await;
    let b2 = h2.base_url();
    let r2 = http
        .post(format!("{b2}/api/v1/read"))
        .bearer_auth("owner")
        .header("if-none-match", &etag1)
        .json(&doc_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(r2.headers().get("x-imp-rev-epoch").unwrap(), &epoch1);
    h2.shutdown().await.unwrap();

    // Offline ACL commit while stopped must bump acl_epoch on Boot 3 -> 200.
    backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("acl:policy-1".into()),
                tags: vec!["acl".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "v": 1 }),
            }],
        )
        .unwrap();

    let s3 = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(owner_auth("inst_cp"))
        .read_authorizer(Arc::clone(&acl) as Arc<dyn ReadAuthorizer>)
        .rev_state_dir(state_dir.path())
        .build()
        .unwrap();
    assert_eq!(s3.rev_epoch(), epoch1);
    let h3 = spawn(s3).await;
    let r3 = http
        .post(format!("{}/api/v1/read", h3.base_url()))
        .bearer_auth("owner")
        .header("if-none-match", &etag1)
        .json(&doc_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    let etag3 = r3.headers().get("etag").unwrap().to_str().unwrap().to_string();
    assert_eq!(parse_weak_etag(&etag3).unwrap().viewer_rev, 3);
    h3.shutdown().await.unwrap();

    // Corrupt checkpoint file -> Boot 4 rotates fail-closed to a fresh rev_epoch.
    for entry in std::fs::read_dir(state_dir.path()).unwrap().flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
            std::fs::write(entry.path(), b"corrupt-json").unwrap();
        }
    }
    let s4 = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(owner_auth("inst_cp"))
        .rev_state_dir(state_dir.path())
        .build()
        .unwrap();
    assert_ne!(s4.rev_epoch(), epoch1);

    // Defaulting to device_auth.auth_dir() persists rev_epoch without rev_state_dir().
    let dev_dir = TempDir::new().unwrap();
    let dev1 = DeviceAuthStore::open(dev_dir.path()).unwrap();
    let sd1 = StoreHttpServer::builder(Arc::clone(&backend))
        .device_auth(dev1)
        .build()
        .unwrap();
    let dev_epoch = sd1.rev_epoch().to_string();
    let hd1 = spawn(sd1).await;
    hd1.shutdown().await.unwrap();

    let dev2 = DeviceAuthStore::open(dev_dir.path()).unwrap();
    let sd2 = StoreHttpServer::builder(Arc::clone(&backend))
        .device_auth(dev2)
        .build()
        .unwrap();
    assert_eq!(sd2.rev_epoch(), dev_epoch);

    // Revoked single-node visibility still fails verify_nodes_visible (403) before 304.
    backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("n:guarded".into()),
                tags: vec!["guarded".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "ok": true }),
            }],
        )
        .unwrap();
    let sg = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(owner_auth("inst_guard"))
        .read_authorizer(Arc::clone(&acl) as Arc<dyn ReadAuthorizer>)
        .build()
        .unwrap();
    let hg = spawn(sg).await;
    let node_req = ReadRequest::Read {
        read: StoreRead::Node {
            id: "n:guarded".into(),
        },
        opts: ReadProjectionOpts::default(),
    };
    let rg1 = http
        .post(format!("{}/api/v1/read", hg.base_url()))
        .bearer_auth("peer")
        .json(&node_req)
        .send()
        .await
        .unwrap();
    assert_eq!(rg1.status(), StatusCode::OK);
    let g_etag = rg1.headers().get("etag").unwrap().to_str().unwrap().to_string();
    acl.deny_node.store(true, Ordering::Release);
    let rg2 = http
        .post(format!("{}/api/v1/read", hg.base_url()))
        .bearer_auth("peer")
        .header("if-none-match", &g_etag)
        .json(&node_req)
        .send()
        .await
        .unwrap();
    assert_eq!(rg2.status(), StatusCode::FORBIDDEN);
    hg.shutdown().await.unwrap();
}

#[tokio::test]
async fn gzip_negotiation_on_read_and_query_respects_q0_threshold_and_304() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(owner_auth("inst_gz_read"))
        .rev_epoch("gz-read-1")
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    http.post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::PutNode {
                    id: Some("n:large".into()),
                    tags: vec!["gz".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "blob": "a".repeat(2_048) }),
                },
                CommitOp::PutNode {
                    id: Some("n:tiny".into()),
                    tags: vec!["tiny".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "ok": true }),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();

    let large_read = ReadRequest::Read {
        read: StoreRead::Node {
            id: "n:large".into(),
        },
        opts: ReadProjectionOpts::default(),
    };
    let plain = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .json(&large_read)
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), StatusCode::OK);
    assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
    let etag = plain
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let plain_val: Value = plain.json().await.unwrap();

    // Accept-Encoding: gzip, deflate compresses large /api/v1/read body and keeps Vary + weak ETag.
    let gz_resp = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header(header::ACCEPT_ENCODING, "gzip, deflate")
        .json(&large_read)
        .send()
        .await
        .unwrap();
    assert_eq!(gz_resp.status(), StatusCode::OK);
    assert_eq!(
        gz_resp
            .headers()
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    assert_eq!(
        gz_resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok()),
        Some(etag.as_str())
    );
    let vary = gz_resp
        .headers()
        .get(header::VARY)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        vary.split(',')
            .any(|tok| tok.trim().eq_ignore_ascii_case("Accept-Encoding")),
        "Vary missing Accept-Encoding: {vary}"
    );
    let gz_bytes = gz_resp.bytes().await.unwrap();
    let mut dec = GzDecoder::new(&gz_bytes[..]);
    let mut decoded = Vec::new();
    dec.read_to_end(&mut decoded).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&decoded).unwrap(), plain_val);

    // gzip;q=0 and *;q=0 disable compression.
    for ae in ["gzip;q=0", "*;q=0"] {
        let r = http
            .post(format!("{base}/api/v1/read"))
            .bearer_auth("owner")
            .header(header::ACCEPT_ENCODING, ae)
            .json(&large_read)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert!(r.headers().get(header::CONTENT_ENCODING).is_none());
    }

    // Small response below 1 KiB skips gzip.
    let small = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header(header::ACCEPT_ENCODING, "gzip")
        .json(&ReadRequest::Read {
            read: StoreRead::Node {
                id: "n:tiny".into(),
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(small.status(), StatusCode::OK);
    assert!(small.headers().get(header::CONTENT_ENCODING).is_none());

    // 304 Not Modified omits Content-Encoding and returns empty body.
    let r304 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("owner")
        .header(header::ACCEPT_ENCODING, "gzip, deflate")
        .header(header::IF_NONE_MATCH, &etag)
        .json(&large_read)
        .send()
        .await
        .unwrap();
    assert_eq!(r304.status(), StatusCode::NOT_MODIFIED);
    assert!(r304.headers().get(header::CONTENT_ENCODING).is_none());
    assert!(r304.bytes().await.unwrap().is_empty());

    handle.shutdown().await.unwrap();
}
