//! Integration tests for 6-part weak ETags, `304 Not Modified` short-circuiting,
//! silent-table `table_revs` fencing, bounded reads & queries, and
//! `client_op_id` commit idempotency.

use flate2::read::GzDecoder;
use impromptu_core::state::{sha256_hex_json, StoreSyncMeta};
use impromptu_store::{
    ColSpec, ColType, CommitOp, Handle, IncomingSummarySpec, IncomingTreeQuery, MemoryBackend,
    Node, NoopBackend, Precondition, ReadAuthContext, ReadAuthorizer, SqlVal, StoreBackend,
    StoreBackendExt, StoreEvent, StoreRead, StoreReadFn, StoreServerAuth, TableQuery, TableSpec,
    TagExclusion, TaggedPageQuery, OMITTED_ACTOR,
};
use impromptu_store_http::{
    format_weak_etag, parse_weak_etag, AuthScope, CommitRequest, DeviceAuthStore,
    DigestTokenAuthBackend, Principal, QueryRequest, ReadProjectionOpts, ReadRequest,
    StoreHttpHandle, StoreHttpServer, TableRevsRequest, TokenGrant,
};
use reqwest::{header, Client, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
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
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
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
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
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
        .bearer_auth("peer")
        .json(&tq_req)
        .send()
        .await
        .unwrap();
    assert_eq!(noop_tq.status(), StatusCode::OK);
    assert!(noop_tq.headers().get("etag").is_none());
    let noop_try = http
        .post(format!("{}/api/v1/read", noop_handle.base_url()))
        .bearer_auth("peer")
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
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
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
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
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
                owner: "human:alice".into(),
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
                owner: "human:alice".into(),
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
                owner: "human:alice".into(),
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
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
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

struct ForgeEtagCtx {
    rev_epoch: String,
    meta: StoreSyncMeta,
    viewer: String,
    acl_epoch: u64,
}

impl ForgeEtagCtx {
    fn viewer_tag(principal: &str, scope: &str, acl_tag: &str, authz_name: &str) -> String {
        let mut h = Sha256::new();
        h.update(b"imp-store-http-viewer-v1\0");
        for s in [principal, scope, acl_tag, authz_name] {
            h.update((s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        }
        hex::encode(&h.finalize()[..8])
    }

    fn qhash(&self, uses_events_floor: bool, parts: &[(&str, &str)]) -> String {
        let mut h = Sha256::new();
        if uses_events_floor {
            h.update(b"imp-store-http-qhash-v1\0");
        } else {
            h.update(b"imp-store-http-qhash-scoped-v1\0");
        }
        for s in [self.rev_epoch.as_str(), self.meta.store_uid.as_str()] {
            h.update((s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        }
        h.update(self.meta.schema_version.to_le_bytes());
        if uses_events_floor {
            h.update(self.meta.events_floor_seq.to_le_bytes());
        }
        h.update((parts.len() as u64).to_le_bytes());
        for (k, v) in parts {
            h.update((k.len() as u64).to_le_bytes());
            h.update(k.as_bytes());
            h.update((v.len() as u64).to_le_bytes());
            h.update(v.as_bytes());
        }
        hex::encode(&h.finalize()[..8])
    }

    fn read_etag(
        &self,
        op: &str,
        src: &str,
        req_val: &Value,
        revs: &str,
        domain_rev: u64,
    ) -> String {
        let req_hash = sha256_hex_json(req_val);
        let qhash = self.qhash(
            src == "head",
            &[
                ("op", op),
                ("src", src),
                ("req", &req_hash),
                ("revs", revs),
            ],
        );
        format_weak_etag(
            "read",
            &self.meta.store_uid,
            &self.viewer,
            domain_rev,
            self.acl_epoch,
            &qhash,
        )
    }

    fn sweep_etag(&self, op: &str, src: &str, req_val: &Value, revs: &str, max_rev: u64) -> String {
        (0..=max_rev)
            .map(|r| self.read_etag(op, src, req_val, revs, r))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

struct TargetGateAuthorizer {
    target_calls: Mutex<Vec<String>>,
}

impl TargetGateAuthorizer {
    fn new() -> Self {
        Self {
            target_calls: Mutex::new(Vec::new()),
        }
    }

    fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.target_calls.lock().unwrap())
    }
}

impl ReadAuthorizer for TargetGateAuthorizer {
    fn name(&self) -> &str {
        "target-gate"
    }

    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(ctx.is_human || table != "authz_denied_tbl")
    }

    fn can_read_target(
        &self,
        ctx: &ReadAuthContext,
        req: &StoreRead,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let label = match req {
            StoreRead::Node { id } => format!("node:{id}"),
            StoreRead::Snapshot { reads } => format!("snapshot:{}", reads.len()),
            StoreRead::Edges { .. } => "edges".into(),
            StoreRead::Nodes { .. } => "nodes".into(),
            StoreRead::NodeTagEntries { .. } => "node_tag_entries".into(),
            StoreRead::TableGet { .. } => "table_get".into(),
            StoreRead::TableQuery { .. } => "table_query".into(),
            _ => "other".into(),
        };
        if !ctx.is_human {
            self.target_calls.lock().unwrap().push(label);
        } else {
            return Ok(true);
        }
        match req {
            StoreRead::Node { id } if id == "n:node-err" => Err("node target boom".into()),
            StoreRead::Edges { src, .. } if src.as_deref() == Some("n:deny-edge") => Ok(false),
            StoreRead::Edges { src, .. } if src.as_deref() == Some("n:err-edge") => {
                Err("edge target boom".into())
            }
            StoreRead::Nodes { tags, .. } if tags.iter().any(|t| t == "deny-tag") => Ok(false),
            StoreRead::Nodes { tags, .. } if tags.iter().any(|t| t == "err-tag") => {
                Err("nodes target boom".into())
            }
            StoreRead::TableGet {
                pk: SqlVal::Text(pk),
                ..
            } if pk == "deny" => Ok(false),
            StoreRead::TableGet {
                pk: SqlVal::Text(pk),
                ..
            } if pk == "err" => Err("table get boom".into()),
            StoreRead::TableQuery { query, .. } if query.limit == Some(7) => Ok(false),
            StoreRead::TableQuery { query, .. } if query.limit == Some(8) => {
                Err("table query boom".into())
            }
            StoreRead::Snapshot { reads }
                if reads.iter().any(|r| {
                    matches!(r, StoreRead::Edges { src: Some(s), .. } if s == "n:snap-deny")
                }) =>
            {
                Ok(false)
            }
            StoreRead::Snapshot { reads }
                if reads.iter().any(|r| {
                    matches!(r, StoreRead::Edges { src: Some(s), .. } if s == "n:snap-err")
                }) =>
            {
                Err("snapshot target boom".into())
            }
            _ => Ok(true),
        }
    }
}

async fn post_read_with_inm(
    http: &Client,
    url: &str,
    bearer: &str,
    req: &ReadRequest,
    inm: Option<&str>,
) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut builder = http.post(url).bearer_auth(bearer).json(req);
    if let Some(tag) = inm {
        builder = builder.header(header::IF_NONE_MATCH, tag);
    }
    let resp = builder.send().await.unwrap();
    let status = resp.status();
    let etag = resp
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = resp.bytes().await.unwrap().to_vec();
    (status, etag, body)
}

#[tokio::test]
async fn forged_etag_304_enforces_target_auth_try_read_validation_and_snapshot_order() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let items_spec = make_kv_table("items");
    let other_spec = make_kv_table("other");
    let secret_spec = make_kv_table("secret_tbl");
    let authz_denied_spec = make_kv_table("authz_denied_tbl");
    for spec in [&items_spec, &other_spec, &secret_spec, &authz_denied_spec] {
        backend.ensure_table_spec(spec).unwrap();
    }

    let auth = Arc::new(DigestTokenAuthBackend::new("inst_forged_etag"));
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

    let gate = Arc::new(TargetGateAuthorizer::new());
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .server_auth(StoreServerAuth::default().with_restricted_tables(["secret_tbl"]))
        .read_authorizer(Arc::clone(&gate) as Arc<dyn ReadAuthorizer>)
        .auth_backend(auth)
        .rev_epoch("epoch-forge-1")
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let read_url = format!("{base}/api/v1/read");
    let http = client();

    // Seed public, owner-only, and foreign-inbox nodes plus table rows so
    // domain_rev and table_revs are non-zero and distinct.
    let seed = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::PutNode {
                    id: Some("n:pub".into()),
                    tags: vec!["doc".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "ok": true }),
                },
                CommitOp::PutNode {
                    id: Some("n:priv".into()),
                    tags: vec!["doc".into(), "visibility:owner_only".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "secret": true }),
                },
                CommitOp::PutNode {
                    id: Some("n:node-err".into()),
                    tags: vec!["doc".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "ok": true }),
                },
                CommitOp::PutNode {
                    id: Some("inbox:ns1:lead".into()),
                    tags: vec!["msg".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "secret": "lead" }),
                },
                CommitOp::TablePut {
                    table: "items".into(),
                    pk: SqlVal::Text("allow".into()),
                    values: kv_vals("allow", 1),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
                CommitOp::TablePut {
                    table: "items".into(),
                    pk: SqlVal::Text("deny".into()),
                    values: kv_vals("deny", 2),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
                CommitOp::TablePut {
                    table: "items".into(),
                    pk: SqlVal::Text("err".into()),
                    values: kv_vals("err", 3),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
                CommitOp::TablePut {
                    table: "other".into(),
                    pk: SqlVal::Text("allow".into()),
                    values: kv_vals("allow", 9),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(seed.status(), StatusCode::OK);

    let meta = backend.sync_meta().unwrap();
    let table_revs = backend
        .table_revs(&[
            "items".into(),
            "other".into(),
            "secret_tbl".into(),
            "authz_denied_tbl".into(),
        ])
        .unwrap()
        .unwrap();
    let items_rev = table_revs["items"];
    let other_rev = table_revs["other"];
    let items_revs_tag = format!("items={items_rev};");
    let items_other_revs_tag = format!("items={items_rev};other={other_rev};");
    let opts = ReadProjectionOpts::default();

    // Prime an allowed owner read to catch up rev_index and observe acl_epoch.
    let (st, prime_etag, _) = post_read_with_inm(
        &http,
        &read_url,
        "owner",
        &ReadRequest::Read {
            read: StoreRead::Node {
                id: "n:pub".into(),
            },
            opts: opts.clone(),
        },
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let prime_parsed = parse_weak_etag(&prime_etag.unwrap()).unwrap();
    let forge = ForgeEtagCtx {
        rev_epoch: "epoch-forge-1".into(),
        meta: meta.clone(),
        viewer: ForgeEtagCtx::viewer_tag("agent:w1", "peer", "mu:team-agent:Peer", ""),
        acl_epoch: prime_parsed.viewer_rev,
    };

    // Helper: inspect the exact server domain_rev via an allowed owner 200 read.
    let owner_domain_rev = |req: ReadRequest| {
        let http = http.clone();
        let read_url = read_url.clone();
        async move {
            let (st, etag, body) = post_read_with_inm(&http, &read_url, "owner", &req, None).await;
            assert_eq!(
                st,
                StatusCode::OK,
                "owner probe failed: {}",
                String::from_utf8_lossy(&body)
            );
            parse_weak_etag(&etag.expect("owner etag"))
                .expect("parse owner etag")
                .domain_rev
        }
    };

    // Anti-vacuous oracle: forged ETags (never fetched by agent) hit 304 on
    // allowed NodeTagEntries, Edges, and TryReadTable reads.
    let allowed_nte = StoreRead::NodeTagEntries {
        id: Some("n:pub".into()),
        tag: None,
        before_ts: None,
        before_id: None,
        limit: Some(10),
    };
    let allowed_nte_req = ReadRequest::Read {
        read: allowed_nte.clone(),
        opts: opts.clone(),
    };
    let allowed_nte_rev = owner_domain_rev(allowed_nte_req.clone()).await;
    let forged_nte = forge.read_etag(
        "read",
        "scoped",
        &serde_json::to_value((&allowed_nte, &opts)).unwrap(),
        "",
        allowed_nte_rev,
    );
    let (st, _, _) =
        post_read_with_inm(&http, &read_url, "agent", &allowed_nte_req, Some(&forged_nte)).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED, "anti-vacuous NodeTagEntries");

    let allowed_edges = StoreRead::Edges {
        src: Some("n:pub".into()),
        dst: None,
        kind: None,
    };
    let allowed_edges_req = ReadRequest::Read {
        read: allowed_edges.clone(),
        opts: opts.clone(),
    };
    let allowed_edges_rev = owner_domain_rev(allowed_edges_req.clone()).await;
    let forged_edges = forge.read_etag(
        "read",
        "scoped",
        &serde_json::to_value((&allowed_edges, &opts)).unwrap(),
        "",
        allowed_edges_rev,
    );
    let (st, _, _) = post_read_with_inm(
        &http,
        &read_url,
        "agent",
        &allowed_edges_req,
        Some(&forged_edges),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_MODIFIED, "anti-vacuous Edges");

    let allowed_try_read = StoreRead::TableGet {
        table: "items".into(),
        pk: SqlVal::Text("allow".into()),
    };
    let allowed_try_req = ReadRequest::TryReadTable {
        spec: items_spec.clone(),
        read: allowed_try_read.clone(),
    };
    let forged_try = forge.read_etag(
        "try_read_table",
        "table",
        &serde_json::to_value((&items_spec, &allowed_try_read)).unwrap(),
        &items_revs_tag,
        items_rev,
    );
    let (st, _, _) =
        post_read_with_inm(&http, &read_url, "agent", &allowed_try_req, Some(&forged_try)).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED, "anti-vacuous TryReadTable");
    // Also verify allowed TryReadTable returns 200 (matching forged ETag) then 304.
    let (st, got_etag, _) =
        post_read_with_inm(&http, &read_url, "agent", &allowed_try_req, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got_etag.as_deref(), Some(forged_try.as_str()));
    let (st, _, _) =
        post_read_with_inm(&http, &read_url, "agent", &allowed_try_req, got_etag.as_deref()).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED);

    // EC1: Forged exact ETag, comma-separated sweep, wrong domain_rev, and no
    // If-None-Match must all yield identical 403/500 responses with no ETag.
    let denied_reads = vec![
        (
            "nte foreign inbox",
            StoreRead::NodeTagEntries {
                id: Some("inbox:ns1:lead".into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(10),
            },
            "scoped",
            "",
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "nte malformed inbox",
            StoreRead::NodeTagEntries {
                id: Some("inbox:".into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(10),
            },
            "scoped",
            "",
            Some(0),
            StatusCode::FORBIDDEN,
        ),
        (
            "edges src foreign inbox",
            StoreRead::Edges {
                src: Some("inbox:ns1:lead".into()),
                dst: None,
                kind: None,
            },
            "scoped",
            "",
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "edges dst node:inbox foreign",
            StoreRead::Edges {
                src: None,
                dst: Some("node:inbox:ns1:lead".into()),
                kind: None,
            },
            "scoped",
            "",
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "edges src malformed inbox",
            StoreRead::Edges {
                src: Some("inbox:".into()),
                dst: None,
                kind: None,
            },
            "scoped",
            "",
            Some(0),
            StatusCode::FORBIDDEN,
        ),
        (
            "edges dst malformed node:inbox",
            StoreRead::Edges {
                src: None,
                dst: Some("node:inbox:".into()),
                kind: None,
            },
            "scoped",
            "",
            Some(0),
            StatusCode::FORBIDDEN,
        ),
        (
            "edges denied by can_read_target",
            StoreRead::Edges {
                src: Some("n:deny-edge".into()),
                dst: None,
                kind: None,
            },
            "scoped",
            "",
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "edges errored by can_read_target",
            StoreRead::Edges {
                src: Some("n:err-edge".into()),
                dst: None,
                kind: None,
            },
            "scoped",
            "",
            None,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            "nodes denied by can_read_target",
            StoreRead::Nodes {
                owner: None,
                tags: vec!["deny-tag".into()],
                any_tags: vec![],
                exclude_tags: vec![],
                limit: Some(10),
                order_by: None,
            },
            "scoped",
            "",
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "nodes errored by can_read_target",
            StoreRead::Nodes {
                owner: None,
                tags: vec!["err-tag".into()],
                any_tags: vec![],
                exclude_tags: vec![],
                limit: Some(10),
                order_by: None,
            },
            "scoped",
            "",
            None,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            "table_get denied by can_read_target",
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("deny".into()),
            },
            "table",
            items_revs_tag.as_str(),
            Some(items_rev),
            StatusCode::FORBIDDEN,
        ),
        (
            "table_get errored by can_read_target",
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("err".into()),
            },
            "table",
            items_revs_tag.as_str(),
            Some(items_rev),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ];

    let max_sweep = meta.head_seq.max(items_rev).max(other_rev);
    for (label, read, src, revs, fixed_rev, want) in denied_reads {
        let req = ReadRequest::Read {
            read: read.clone(),
            opts: opts.clone(),
        };
        let exact_rev = match fixed_rev {
            Some(r) => r,
            None => owner_domain_rev(req.clone()).await,
        };
        let req_val = serde_json::to_value((&read, &opts)).unwrap();
        let exact = forge.read_etag("read", src, &req_val, revs, exact_rev);
        let wrong = forge.read_etag("read", src, &req_val, revs, exact_rev + 9_999);
        let sweep = forge.sweep_etag("read", src, &req_val, revs, max_sweep);

        let no_inm = post_read_with_inm(&http, &read_url, "agent", &req, None).await;
        let with_exact = post_read_with_inm(&http, &read_url, "agent", &req, Some(&exact)).await;
        let with_wrong = post_read_with_inm(&http, &read_url, "agent", &req, Some(&wrong)).await;
        let with_sweep = post_read_with_inm(&http, &read_url, "agent", &req, Some(&sweep)).await;
        assert_eq!(no_inm.0, want, "{label}: no If-None-Match");
        assert!(no_inm.1.is_none(), "{label}: unexpected ETag");
        assert_eq!(with_exact, no_inm, "{label}: exact forged ETag");
        assert_eq!(with_wrong, no_inm, "{label}: wrong domain_rev ETag");
        assert_eq!(with_sweep, no_inm, "{label}: sweep forged ETag");
    }

    // EC3: Unscoped TryReadTable enforces can_read_target and validates
    // matches_spec + spec.validate() after 403 table/target checks on 304.
    let invalid_items_spec = TableSpec::new("items", "id", vec![]);
    let invalid_secret_spec = TableSpec::new("secret_tbl", "id", vec![]);
    let secret_rev = table_revs["secret_tbl"];
    let authz_denied_rev = table_revs["authz_denied_tbl"];
    let secret_revs_tag = format!("secret_tbl={secret_rev};");
    let authz_denied_revs_tag = format!("authz_denied_tbl={authz_denied_rev};");
    let items_secret_revs_tag = format!("items={items_rev};secret_tbl={secret_rev};");
    let try_cases: Vec<(&str, TableSpec, StoreRead, &str, u64, StatusCode)> = vec![
        (
            "try_read_table get deny",
            items_spec.clone(),
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("deny".into()),
            },
            items_revs_tag.as_str(),
            items_rev,
            StatusCode::FORBIDDEN,
        ),
        (
            "try_read_table get err",
            items_spec.clone(),
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("err".into()),
            },
            items_revs_tag.as_str(),
            items_rev,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            "try_read_table query deny",
            items_spec.clone(),
            StoreRead::TableQuery {
                table: "items".into(),
                query: TableQuery {
                    limit: Some(7),
                    ..Default::default()
                },
            },
            items_revs_tag.as_str(),
            items_rev,
            StatusCode::FORBIDDEN,
        ),
        (
            "try_read_table query err",
            items_spec.clone(),
            StoreRead::TableQuery {
                table: "items".into(),
                query: TableQuery {
                    limit: Some(8),
                    ..Default::default()
                },
            },
            items_revs_tag.as_str(),
            items_rev,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            "try_read_table mismatched other table",
            items_spec.clone(),
            StoreRead::TableGet {
                table: "other".into(),
                pk: SqlVal::Text("allow".into()),
            },
            items_other_revs_tag.as_str(),
            items_rev.max(other_rev),
            StatusCode::BAD_REQUEST,
        ),
        (
            "try_read_table mismatched HeadSeq",
            items_spec.clone(),
            StoreRead::HeadSeq,
            items_revs_tag.as_str(),
            items_rev,
            StatusCode::BAD_REQUEST,
        ),
        (
            "try_read_table invalid TableSpec",
            invalid_items_spec.clone(),
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("allow".into()),
            },
            items_revs_tag.as_str(),
            items_rev,
            StatusCode::BAD_REQUEST,
        ),
        (
            "try_read_table restricted spec before invalid spec",
            invalid_secret_spec,
            StoreRead::TableGet {
                table: "secret_tbl".into(),
                pk: SqlVal::Text("allow".into()),
            },
            secret_revs_tag.as_str(),
            secret_rev,
            StatusCode::FORBIDDEN,
        ),
        (
            "try_read_table authz-denied table before invalid spec",
            TableSpec::new("authz_denied_tbl", "id", vec![]),
            StoreRead::TableGet {
                table: "authz_denied_tbl".into(),
                pk: SqlVal::Text("allow".into()),
            },
            authz_denied_revs_tag.as_str(),
            authz_denied_rev,
            StatusCode::FORBIDDEN,
        ),
        (
            "try_read_table restricted mismatched table before 400",
            items_spec.clone(),
            StoreRead::TableGet {
                table: "secret_tbl".into(),
                pk: SqlVal::Text("allow".into()),
            },
            items_secret_revs_tag.as_str(),
            items_rev.max(secret_rev),
            StatusCode::FORBIDDEN,
        ),
        (
            "try_read_table denied target before invalid spec",
            invalid_items_spec,
            StoreRead::TableGet {
                table: "items".into(),
                pk: SqlVal::Text("deny".into()),
            },
            items_revs_tag.as_str(),
            items_rev,
            StatusCode::FORBIDDEN,
        ),
        (
            "try_read_table denied mismatched target before 400",
            items_spec.clone(),
            StoreRead::TableGet {
                table: "other".into(),
                pk: SqlVal::Text("deny".into()),
            },
            items_other_revs_tag.as_str(),
            items_rev.max(other_rev),
            StatusCode::FORBIDDEN,
        ),
        (
            "try_read_table inbox target before mismatch 400",
            items_spec.clone(),
            StoreRead::Edges {
                src: Some("inbox:ns1:lead".into()),
                dst: None,
                kind: None,
            },
            items_revs_tag.as_str(),
            items_rev,
            StatusCode::FORBIDDEN,
        ),
    ];
    for (label, spec, read, revs, rev, want) in try_cases {
        let req_val = serde_json::to_value((&spec, &read)).unwrap();
        let req = ReadRequest::TryReadTable { spec, read };
        let exact = forge.read_etag("try_read_table", "table", &req_val, revs, rev);
        let wrong = forge.read_etag("try_read_table", "table", &req_val, revs, rev + 9_999);
        let no_inm = post_read_with_inm(&http, &read_url, "agent", &req, None).await;
        let with_exact = post_read_with_inm(&http, &read_url, "agent", &req, Some(&exact)).await;
        let with_wrong = post_read_with_inm(&http, &read_url, "agent", &req, Some(&wrong)).await;
        assert_eq!(no_inm.0, want, "{label}: no If-None-Match");
        assert!(no_inm.1.is_none(), "{label}: unexpected ETag");
        assert_eq!(with_exact.0, want, "{label}: exact forged ETag");
        assert!(with_exact.1.is_none(), "{label}: exact unexpected ETag");
        assert_eq!(with_wrong, no_inm, "{label}: wrong domain_rev");
        if want != StatusCode::BAD_REQUEST {
            assert_eq!(with_exact, no_inm, "{label}: exact body matches no-INM");
        }
    }

    // EC4: Bare StoreRead::Node 304 calls can_read_target exactly once.
    let node_req = ReadRequest::Read {
        read: StoreRead::Node {
            id: "n:pub".into(),
        },
        opts: opts.clone(),
    };
    let (st, node_etag, _) = post_read_with_inm(&http, &read_url, "agent", &node_req, None).await;
    assert_eq!(st, StatusCode::OK);
    let _ = gate.take_calls();
    let (st, _, _) =
        post_read_with_inm(&http, &read_url, "agent", &node_req, node_etag.as_deref()).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED);
    assert_eq!(gate.take_calls(), vec!["node:n:pub"]);

    // EC4: Snapshot 304 runs authorize_read_target_for_backend before
    // verify_nodes_visible, matching execute_read 403/500 ordering.
    let snap_cases: Vec<(&str, StoreRead, StatusCode, Vec<&str>)> = vec![
        (
            "snapshot visible node + foreign inbox edge",
            StoreRead::Snapshot {
                reads: vec![
                    StoreRead::Node {
                        id: "n:pub".into(),
                    },
                    StoreRead::Edges {
                        src: Some("inbox:ns1:lead".into()),
                        dst: None,
                        kind: None,
                    },
                ],
            },
            StatusCode::FORBIDDEN,
            vec![],
        ),
        (
            "snapshot denied only at snapshot level",
            StoreRead::Snapshot {
                reads: vec![
                    StoreRead::Node {
                        id: "n:pub".into(),
                    },
                    StoreRead::Edges {
                        src: Some("n:snap-deny".into()),
                        dst: None,
                        kind: None,
                    },
                ],
            },
            StatusCode::FORBIDDEN,
            vec!["snapshot:2"],
        ),
        (
            "snapshot errored only at snapshot level before hidden node 403",
            StoreRead::Snapshot {
                reads: vec![
                    StoreRead::Node {
                        id: "n:priv".into(),
                    },
                    StoreRead::Edges {
                        src: Some("n:snap-err".into()),
                        dst: None,
                        kind: None,
                    },
                ],
            },
            StatusCode::INTERNAL_SERVER_ERROR,
            vec!["snapshot:2"],
        ),
        (
            "snapshot denied at snapshot level before node-level error 500",
            StoreRead::Snapshot {
                reads: vec![
                    StoreRead::Node {
                        id: "n:node-err".into(),
                    },
                    StoreRead::Edges {
                        src: Some("n:snap-deny".into()),
                        dst: None,
                        kind: None,
                    },
                ],
            },
            StatusCode::FORBIDDEN,
            vec!["snapshot:2"],
        ),
    ];
    for (label, read, want, want_calls) in snap_cases {
        let req = ReadRequest::Read {
            read: read.clone(),
            opts: opts.clone(),
        };
        let rev = owner_domain_rev(req.clone()).await;
        let req_val = serde_json::to_value((&read, &opts)).unwrap();
        let exact = forge.read_etag("read", "scoped", &req_val, "", rev);
        let no_inm = post_read_with_inm(&http, &read_url, "agent", &req, None).await;
        let _ = gate.take_calls();
        let with_exact = post_read_with_inm(&http, &read_url, "agent", &req, Some(&exact)).await;
        let calls = gate.take_calls();
        assert_eq!(no_inm.0, want, "{label}: no If-None-Match");
        assert_eq!(with_exact, no_inm, "{label}: exact forged ETag");
        assert!(with_exact.1.is_none(), "{label}: unexpected ETag");
        assert_eq!(calls, want_calls, "{label}: can_read_target call order");
    }

    // Valid allowed Snapshot and SingleUser owner inbox read still 200 -> 304.
    let ok_snap = ReadRequest::Read {
        read: StoreRead::Snapshot {
            reads: vec![
                StoreRead::Node {
                    id: "n:pub".into(),
                },
                StoreRead::Edges {
                    src: Some("n:pub".into()),
                    dst: None,
                    kind: None,
                },
            ],
        },
        opts: opts.clone(),
    };
    let (st, snap_etag, _) = post_read_with_inm(&http, &read_url, "agent", &ok_snap, None).await;
    assert_eq!(st, StatusCode::OK);
    let _ = gate.take_calls();
    let (st, _, _) =
        post_read_with_inm(&http, &read_url, "agent", &ok_snap, snap_etag.as_deref()).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED);
    assert_eq!(gate.take_calls(), vec!["snapshot:2", "node:n:pub"]);

    let owner_inbox = ReadRequest::Read {
        read: StoreRead::NodeTagEntries {
            id: Some("inbox:ns1:lead".into()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(10),
        },
        opts,
    };
    let (st, owner_etag, _) =
        post_read_with_inm(&http, &read_url, "owner", &owner_inbox, None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) =
        post_read_with_inm(&http, &read_url, "owner", &owner_inbox, owner_etag.as_deref()).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn declarative_policy_node_tag_entries_blocks_node_rev_etag_oracle() {
    use impromptu_store::policy::{
        register_declarative_policy_pipeline, POLICY_RBAC, STORE_META_NODE_ID,
    };
    use impromptu_store::{Caller, CommitMeta, CommitProvenance, Store};

    let nte = |id: Option<&str>, tag: Option<&str>| StoreRead::NodeTagEntries {
        id: id.map(str::to_string),
        tag: tag.map(str::to_string),
        before_ts: None,
        before_id: None,
        limit: Some(50),
    };
    let row_put = |table: &str, pk: &str, cols: &[(&str, SqlVal)]| CommitOp::TablePut {
        table: table.to_string(),
        pk: SqlVal::Text(pk.to_string()),
        actor: OMITTED_ACTOR.into(),
        values: cols
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect(),
        silent: false,
    };
    let member_row = |p: &str, role: &str, status: &str| {
        row_put(
            "store_members",
            p,
            &[
                ("principal", SqlVal::Text(p.into())),
                ("role", SqlVal::Text(role.into())),
                ("status", SqlVal::Text(status.into())),
            ],
        )
    };
    let scope_row = |scope: &str, isolated: bool, read_roles: Value| {
        row_put(
            "scope_acls",
            scope,
            &[
                ("scope", SqlVal::Text(scope.into())),
                ("parent_scope_id", SqlVal::Null),
                ("isolated", SqlVal::Bool(isolated)),
                ("read_roles", SqlVal::Json(read_roles)),
                ("write_roles", SqlVal::Json(json!(["admin"]))),
                ("member_roles", SqlVal::Json(json!({}))),
                ("deny_principals", SqlVal::Json(json!([]))),
                ("allow_principals", SqlVal::Json(json!([]))),
            ],
        )
    };

    let mem = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(Arc::clone(&mem) as Arc<dyn StoreBackend>);
    register_declarative_policy_pipeline(&store).expect("register pipeline");
    store
        .ensure_table_spec(
            &TableSpec::new(
                "store_members",
                "principal",
                vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
            )
            .with_versioned(true),
        )
        .unwrap();
    store
        .ensure_table_spec(
            &TableSpec::new(
                "scope_acls",
                "scope",
                vec![
                    ColSpec::new("scope", ColType::Text),
                    ColSpec::nullable("parent_scope_id", ColType::Text),
                    ColSpec::new("isolated", ColType::Bool),
                    ColSpec::new("read_roles", ColType::Json),
                    ColSpec::new("write_roles", ColType::Json),
                    ColSpec::nullable("member_roles", ColType::Json),
                    ColSpec::new("deny_principals", ColType::Json),
                    ColSpec::new("allow_principals", ColType::Json),
                    ColSpec::nullable("read_party", ColType::Json),
                    ColSpec::nullable("write_party", ColType::Json),
                ],
            )
            .with_versioned(true),
        )
        .unwrap();

    let directive = || CommitMeta {
        provenance: Some(CommitProvenance::Directive),
        ..Default::default()
    };
    store
        .commit_with_meta(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["meta".into()],
                    owner: "store".into(),
                    body: json!({ "multi_user": true }),
                },
                CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into(), "shared".into()],
                    owner: "store".into(),
                    body: json!({
                        "enabled": true,
                        "members_table": "store_members",
                        "scope_acl_table": "scope_acls",
                        "scope_tag_prefix": "scope:",
                        "scope_node_id_prefix": "secret:",
                        "enforce_scope_acls": true,
                        "guest_allow_read_own_node": true,
                        "guest_read_allow_tags": ["public"],
                        "node_id_prefix_rules": {
                            "admin:": {
                                "min_read_role": "admin",
                                "min_write_role": "admin"
                            },
                            "state:human:": {
                                "min_read_role": "member",
                                "min_write_role": "member",
                                "self_owned_human_allowed": true
                            }
                        },
                        "tenancy": { "mode": "single_user", "owner": "human:carol" }
                    }),
                },
                member_row("human:carol", "owner", "active"),
                member_row("human:alice", "member", "active"),
                member_row("human:bob", "member", "active"),
                member_row("human:gary", "guest", "active"),
                member_row("human:revoked", "member", "revoked"),
                scope_row("ops", false, json!(["member", "admin"])),
                scope_row("vault", true, json!(["owner"])),
                CommitOp::PutNode {
                    id: Some("doc:pub".into()),
                    tags: vec!["public".into(), "shared".into()],
                    owner: "human:carol".into(),
                    body: json!({ "v": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("doc:owner-only".into()),
                    tags: vec!["shared".into(), "visibility:owner_only".into()],
                    owner: "human:carol".into(),
                    body: json!({ "v": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("doc:alice-priv".into()),
                    tags: vec!["shared".into(), "visibility:private".into()],
                    owner: "human:alice".into(),
                    body: json!({ "v": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("doc:ops".into()),
                    tags: vec!["shared".into(), "scope:ops".into()],
                    owner: "human:carol".into(),
                    body: json!({ "v": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("doc:vault".into()),
                    tags: vec!["shared".into(), "scope:vault".into()],
                    owner: "human:carol".into(),
                    body: json!({ "v": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("secret:vault".into()),
                    tags: vec!["shared".into(), "scope:vault".into()],
                    owner: "human:carol".into(),
                    body: json!({ "v": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("admin:cfg".into()),
                    tags: vec!["shared".into()],
                    owner: "human:carol".into(),
                    body: json!({ "v": 1 }),
                },
                CommitOp::PutNode {
                    id: Some("state:human:gary:prefs".into()),
                    tags: vec!["shared".into()],
                    owner: "human:gary".into(),
                    body: json!({ "v": 1 }),
                },
            ],
            directive(),
        )
        .expect("seed");

    let authz = store
        .declarative_policy_read_authorizer()
        .expect("declarative authorizer");
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_decl_nte_etag"));
    for (tok, principal, scope) in [
        ("carol", "human:carol", AuthScope::Owner),
        ("alice", "human:alice", AuthScope::Peer),
        ("bob", "human:bob", AuthScope::Peer),
        ("gary", "human:gary", AuthScope::Peer),
        ("revoked", "human:revoked", AuthScope::Peer),
    ] {
        auth.insert(
            tok,
            TokenGrant::bearer(Principal::parse(principal).unwrap(), scope),
        )
        .unwrap();
    }

    let rev_epoch = "epoch-decl-nte-1";
    let server = StoreHttpServer::from_store(store.clone())
        .server_auth(StoreServerAuth::with_secret([0x63u8; 32], None).with_read_authorizer(authz))
        .auth_backend(auth)
        .rev_epoch(rev_epoch)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let read_url = format!("{}/api/v1/read", handle.base_url());
    let http = client();
    let opts = ReadProjectionOpts::default();

    let probe_rev = |bearer: &str, req: ReadRequest| {
        let http = http.clone();
        let read_url = read_url.clone();
        let bearer = bearer.to_string();
        async move {
            let (st, etag, body) = post_read_with_inm(&http, &read_url, &bearer, &req, None).await;
            assert_eq!(
                st,
                StatusCode::OK,
                "{bearer} probe failed: {}",
                String::from_utf8_lossy(&body)
            );
            parse_weak_etag(&etag.expect("probe etag"))
                .expect("parse probe etag")
                .domain_rev
        }
    };

    // Derive each viewer's exact ForgeEtagCtx from an allowed public read, then verify
    // anti-vacuously that a forged ETag hits 304 on an allowed NodeTagEntries read.
    let meta = mem.sync_meta().unwrap();
    let pub_nte = nte(Some("doc:pub"), None);
    let pub_nte_req = ReadRequest::Read {
        read: pub_nte.clone(),
        opts: opts.clone(),
    };
    let pub_nte_rev = probe_rev("carol", pub_nte_req.clone()).await;
    let mut forges = BTreeMap::new();
    for bearer in ["carol", "alice", "bob", "gary"] {
        let (st, etag, body) = post_read_with_inm(
            &http,
            &read_url,
            bearer,
            &ReadRequest::Read {
                read: StoreRead::Node {
                    id: "doc:pub".into(),
                },
                opts: opts.clone(),
            },
            None,
        )
        .await;
        assert_eq!(
            st,
            StatusCode::OK,
            "{bearer} prime: {}",
            String::from_utf8_lossy(&body)
        );
        let parsed = parse_weak_etag(&etag.expect("prime etag")).unwrap();
        let forge = ForgeEtagCtx {
            rev_epoch: rev_epoch.into(),
            meta: meta.clone(),
            viewer: parsed.viewer,
            acl_epoch: parsed.viewer_rev,
        };
        let forged_pub = forge.read_etag(
            "read",
            "scoped",
            &serde_json::to_value((&pub_nte, &opts)).unwrap(),
            "",
            pub_nte_rev,
        );
        let (st304, _, _) =
            post_read_with_inm(&http, &read_url, bearer, &pub_nte_req, Some(&forged_pub)).await;
        assert_eq!(st304, StatusCode::NOT_MODIFIED, "{bearer} anti-vacuous 304");
        forges.insert(bearer, forge);
    }

    // Authorized callers (Owner, node owner, visible public node) get 200 + ETag -> 304.
    for (bearer, id) in [
        ("carol", "doc:owner-only"),
        ("carol", "doc:vault"),
        ("carol", "secret:vault"),
        ("carol", "admin:cfg"),
        ("alice", "doc:alice-priv"),
        ("alice", "doc:ops"),
        ("gary", "doc:pub"),
    ] {
        let req = ReadRequest::Read {
            read: nte(Some(id), None),
            opts: opts.clone(),
        };
        let (st, etag, _) = post_read_with_inm(&http, &read_url, bearer, &req, None).await;
        assert_eq!(st, StatusCode::OK, "{bearer} allowed {id}");
        let etag = etag.expect("allowed etag");
        let (st304, _, _) = post_read_with_inm(&http, &read_url, bearer, &req, Some(&etag)).await;
        assert_eq!(st304, StatusCode::NOT_MODIFIED, "{bearer} allowed 304 {id}");
    }

    // Unauthorized NodeTagEntries (standalone & Snapshot, raw/padded/node:-prefixed)
    // return identical 403 E_PERMISSION_DENIED with no ETag across no/exact/wrong/sweep INM.
    let denied_cases: &[(&str, &str, &str)] = &[
        ("alice", "carol", "doc:owner-only"),
        ("alice", "carol", "doc:vault"),
        ("alice", "carol", "secret:vault"),
        ("alice", "carol", "secret:absent"),
        ("alice", "carol", "admin:cfg"),
        ("alice", "carol", "admin:absent"),
        ("bob", "alice", "doc:alice-priv"),
        ("carol", "alice", "doc:alice-priv"),
        ("gary", "carol", "doc:owner-only"),
        ("gary", "alice", "doc:alice-priv"),
        ("gary", "carol", "doc:ops"),
        ("gary", "carol", "secret:vault"),
        ("gary", "carol", "secret:absent"),
        ("gary", "carol", "state:human:gary:prefs"),
        ("gary", "carol", POLICY_RBAC),
        ("gary", "carol", "policy:absent"),
        ("gary", "carol", "doc:absent"),
    ];
    let mut canonical_403: Option<(StatusCode, Option<String>, Vec<u8>)> = None;
    for &(caller, oracle, raw_id) in denied_cases {
        let forge = &forges[caller];
        for form in [
            raw_id.to_string(),
            format!(" {raw_id} "),
            format!("node:{raw_id}"),
        ] {
            let reads = [
                ("standalone", nte(Some(&form), None)),
                (
                    "snapshot",
                    StoreRead::Snapshot {
                        reads: vec![nte(Some("doc:pub"), None), nte(Some(&form), None)],
                    },
                ),
            ];
            for (kind, read) in reads {
                let req = ReadRequest::Read {
                    read: read.clone(),
                    opts: opts.clone(),
                };
                let exact_rev = probe_rev(oracle, req.clone()).await;
                let req_val = serde_json::to_value((&read, &opts)).unwrap();
                let exact = forge.read_etag("read", "scoped", &req_val, "", exact_rev);
                let wrong = forge.read_etag("read", "scoped", &req_val, "", exact_rev + 9_999);
                let sweep = forge.sweep_etag("read", "scoped", &req_val, "", meta.head_seq);

                let no_inm = post_read_with_inm(&http, &read_url, caller, &req, None).await;
                let with_exact =
                    post_read_with_inm(&http, &read_url, caller, &req, Some(&exact)).await;
                let with_wrong =
                    post_read_with_inm(&http, &read_url, caller, &req, Some(&wrong)).await;
                let with_sweep =
                    post_read_with_inm(&http, &read_url, caller, &req, Some(&sweep)).await;

                assert_eq!(
                    no_inm.0,
                    StatusCode::FORBIDDEN,
                    "{caller} {kind} {form:?}: no INM (etag={:?})",
                    no_inm.1
                );
                assert!(no_inm.1.is_none(), "{caller} {kind} {form:?}: leaked ETag");
                let err_json: Value = serde_json::from_slice(&no_inm.2).unwrap();
                assert_eq!(err_json["code"], "E_PERMISSION_DENIED");
                assert_eq!(with_exact, no_inm, "{caller} {kind} {form:?}: exact INM");
                assert_eq!(with_wrong, no_inm, "{caller} {kind} {form:?}: wrong INM");
                assert_eq!(with_sweep, no_inm, "{caller} {kind} {form:?}: sweep INM");
                match &canonical_403 {
                    Some(prev) => assert_eq!(
                        &no_inm, prev,
                        "{caller} {kind} {form:?}: 403 must be indistinguishable"
                    ),
                    None => canonical_403 = Some(no_inm),
                }
            }
        }
    }

    // Mutate a hidden node so its node_rev strictly advances; unauthorized 403 stays
    // byte-identical with no ETag and no 304 on the new exact/wrong/sweep forged ETags.
    let hidden_read = nte(Some("doc:owner-only"), None);
    let hidden_req = ReadRequest::Read {
        read: hidden_read.clone(),
        opts: opts.clone(),
    };
    let rev_before = probe_rev("carol", hidden_req.clone()).await;
    let mutate = http
        .post(format!("{}/api/v1/commit", handle.base_url()))
        .bearer_auth("carol")
        .json(&CommitRequest {
            ops: vec![CommitOp::PatchNode {
                id: "doc:owner-only".into(),
                patch: json!({ "v": 2 }),
                actor: OMITTED_ACTOR.into(),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(mutate.status(), StatusCode::OK, "mutate hidden node");
    let rev_after = probe_rev("carol", hidden_req.clone()).await;
    assert!(rev_after > rev_before, "hidden node_rev must advance");
    let absent_rev = probe_rev(
        "carol",
        ReadRequest::Read {
            read: nte(Some("doc:absent"), None),
            opts: opts.clone(),
        },
    )
    .await;
    assert_ne!(rev_after, absent_rev, "hidden node_rev differs from absent");
    let meta_after = mem.sync_meta().unwrap();
    let hidden_val = serde_json::to_value((&hidden_read, &opts)).unwrap();
    let alice_forge = ForgeEtagCtx {
        rev_epoch: rev_epoch.into(),
        meta: meta_after.clone(),
        viewer: forges["alice"].viewer.clone(),
        acl_epoch: forges["alice"].acl_epoch,
    };
    let exact_after = alice_forge.read_etag("read", "scoped", &hidden_val, "", rev_after);
    let wrong_after = alice_forge.read_etag("read", "scoped", &hidden_val, "", rev_after + 9_999);
    let sweep_after =
        alice_forge.sweep_etag("read", "scoped", &hidden_val, "", meta_after.head_seq);
    let want_403 = canonical_403.expect("canonical 403");
    for inm in [
        None,
        Some(exact_after.as_str()),
        Some(wrong_after.as_str()),
        Some(sweep_after.as_str()),
    ] {
        let got = post_read_with_inm(&http, &read_url, "alice", &hidden_req, inm).await;
        assert_eq!(got, want_403, "post-mutation hidden read inm={inm:?}");
    }

    // Unfiltered NodeTagEntries (None / "" / "   ") return 200 with filtered results
    // for non-revoked callers; revoked callers remain denied (403, no ETag).
    for (bearer, want_ids) in [
        (
            "alice",
            vec!["doc:alice-priv", "doc:ops", "doc:pub", POLICY_RBAC, "state:human:gary:prefs"],
        ),
        // `eval_can_read_node` permits `state:human:gary:prefs` via `self_owned_human_allowed`
        // (`node.owner == principal`), whereas `is_target_id_read_authorized_sync` checks
        // `clean == principal` on targeted reads (pre-existing, matching `StoreRead::Node`).
        ("gary", vec!["doc:pub", "state:human:gary:prefs"]),
    ] {
        for blank in [None, Some(""), Some("   ")] {
            let req = ReadRequest::Read {
                read: nte(blank, Some("shared")),
                opts: opts.clone(),
            };
            let (st, etag, body) = post_read_with_inm(&http, &read_url, bearer, &req, None).await;
            assert_eq!(st, StatusCode::OK, "{bearer} blank={blank:?}");
            assert!(etag.is_some(), "{bearer} blank={blank:?} etag");
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            let res: impromptu_store::StoreReadResult =
                serde_json::from_value(parsed["result"].clone()).unwrap();
            let impromptu_store::StoreReadResult::NodeTagEntries(entries) = res else {
                panic!("expected NodeTagEntries, got {res:?}");
            };
            let mut got: Vec<&str> = entries.iter().map(|e| e.node_id.as_str()).collect();
            got.sort_unstable();
            let mut expected = want_ids.clone();
            expected.sort_unstable();
            assert_eq!(got, expected, "{bearer} blank={blank:?}");
        }
    }
    for blank in [None, Some(""), Some("   "), Some("doc:pub")] {
        let req = ReadRequest::Read {
            read: nte(blank, Some("shared")),
            opts: opts.clone(),
        };
        let (st, etag, _) = post_read_with_inm(&http, &read_url, "revoked", &req, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "revoked id={blank:?}");
        assert!(etag.is_none(), "revoked id={blank:?} etag");
    }

    handle.shutdown().await.unwrap();

    // SingleUser parity with absent and disabled policy:rbac stays unchanged (200 + ETag,
    // with per-node filtering still hiding owner_only entries from an agent).
    for seed_disabled in [false, true] {
        let su_mem = Arc::new(MemoryBackend::new());
        impromptu_store::seed_store_owner(su_mem.as_ref(), "human:owner").unwrap();
        let su_store = Store::from_backend(Arc::clone(&su_mem) as Arc<dyn StoreBackend>);
        register_declarative_policy_pipeline(&su_store).expect("register su pipeline");
        let mut ops = vec![
            CommitOp::PutNode {
                id: Some("doc:pub".into()),
                tags: vec!["shared".into()],
                owner: "human:owner".into(),
                body: json!({ "v": 1 }),
            },
            CommitOp::PutNode {
                id: Some("doc:owner-only".into()),
                tags: vec!["shared".into(), "visibility:owner_only".into()],
                owner: "human:owner".into(),
                body: json!({ "v": 1 }),
            },
        ];
        if seed_disabled {
            ops.push(CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({ "enabled": false }),
            });
        }
        su_store
            .commit_with_meta(&Caller::store(), &[], &ops, directive())
            .expect("seed su");
        let su_authz = su_store.declarative_policy_read_authorizer().unwrap();
        let su_auth = Arc::new(DigestTokenAuthBackend::new("inst_decl_nte_su"));
        su_auth
            .insert(
                "owner",
                TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
            )
            .unwrap();
        su_auth
            .insert(
                "agent",
                TokenGrant::bearer(Principal::parse("agent:w1").unwrap(), AuthScope::Peer),
            )
            .unwrap();
        let su_handle = spawn(
            StoreHttpServer::from_store(su_store)
                .server_auth(
                    StoreServerAuth::with_secret([0x64u8; 32], None)
                        .with_read_authorizer(su_authz),
                )
                .auth_backend(su_auth)
                .build()
                .unwrap(),
        )
        .await;
        let su_url = format!("{}/api/v1/read", su_handle.base_url());
        for (bearer, id, want_ids) in [
            ("owner", None, vec!["doc:owner-only", "doc:pub"]),
            ("owner", Some("   "), vec!["doc:owner-only", "doc:pub"]),
            ("owner", Some("doc:owner-only"), vec!["doc:owner-only"]),
            ("agent", None, vec!["doc:pub"]),
            ("agent", Some("   "), vec!["doc:pub"]),
            ("agent", Some("doc:owner-only"), vec![]),
        ] {
            let req = ReadRequest::Read {
                read: nte(id, Some("shared")),
                opts: opts.clone(),
            };
            let (st, etag, body) = post_read_with_inm(&http, &su_url, bearer, &req, None).await;
            assert_eq!(st, StatusCode::OK, "disabled={seed_disabled} {bearer} {id:?}");
            let etag = etag.expect("su etag");
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            let res: impromptu_store::StoreReadResult =
                serde_json::from_value(parsed["result"].clone()).unwrap();
            let impromptu_store::StoreReadResult::NodeTagEntries(entries) = res else {
                panic!("expected NodeTagEntries, got {res:?}");
            };
            let mut got: Vec<&str> = entries.iter().map(|e| e.node_id.as_str()).collect();
            got.sort_unstable();
            assert_eq!(got, want_ids, "disabled={seed_disabled} {bearer} {id:?}");
            let (st304, _, _) = post_read_with_inm(&http, &su_url, bearer, &req, Some(&etag)).await;
            assert_eq!(st304, StatusCode::NOT_MODIFIED);
        }
        su_handle.shutdown().await.unwrap();
    }
}
