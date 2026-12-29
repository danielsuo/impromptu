//! Resilience, fail-closed error mapping, ambiguous-write `client_op_id` retry,
//! rolling-restart SSE resume (`INV-TOPO-16`), `resync` propagation, and
//! 2-replica parity tests (shared memory with isolated pubsub, temp SQLite WAL,
//! and disposable local PostgreSQL 17 via `connect_stdio` — zero forbidden
//! crate dependencies).

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{header as axum_header, StatusCode as AxumStatus};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use impromptu_store::conformance::conformance_kv_spec;
use impromptu_store::pubsub::PublishHub;
use impromptu_store::rpc::StoreOpenParams;
use impromptu_store::rpc_backend::RpcStoreBackend;
use impromptu_store::{
    Caller, CommitError, CommitMeta, CommitOp, CommitResult, Handle, MemoryBackend, Node,
    OpCompletion, OpReserveResult, OpStatusRecord, Precondition, ReadAuthContext, ReadAuthorizer,
    SqlVal, Store, StoreBackend, StoreEvent, StoreExportRequest, StoreRead, StoreReadFn,
    StoreReadResult, StoreSubscription, TableSchema, TableSpec, WatchFilter, OMITTED_ACTOR,
};
use impromptu_store_http::{
    parse_weak_etag, AuthBackend, AuthScope, BearerToken, DigestTokenAuthBackend, HttpEventStream,
    HttpStoreBackend, HttpStoreClientConfig, HttpStoreError, HttpWatchOptions, Principal,
    ReconnectBackoff, ResyncReason, SseMessage, StoreHttpHandle, StoreHttpServer, TableRevsRequest,
    TokenGrant,
};
use reqwest::header;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const ALICE: &str = "human:alice";
const BETA: &str = "agent:beta";
const VIEWER: &str = "agent:viewer";
const ALICE_TOKEN: &str = "tok-res-alice-owner";
const BETA_TOKEN: &str = "tok-res-beta-peer";
const VIEWER_TOKEN: &str = "tok-res-viewer-ro";

fn fast_backoff() -> ReconnectBackoff {
    ReconnectBackoff {
        initial_ms: 15,
        max_ms: 80,
        jitter_ratio: 0.2,
    }
}

fn fast_config(base_url: &str, token: &str) -> HttpStoreClientConfig {
    let mut cfg = HttpStoreClientConfig::new(base_url, BearerToken::new(token).unwrap());
    cfg.backoff = fast_backoff();
    cfg.connect_timeout = Duration::from_secs(2);
    cfg.request_timeout = Duration::from_secs(5);
    cfg.sse_idle_timeout = Duration::from_secs(5);
    cfg.max_retries = 4;
    cfg
}

fn build_auth() -> (Arc<DigestTokenAuthBackend>, String) {
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_resilience"));
    auth.insert(
        ALICE_TOKEN,
        TokenGrant::bearer(Principal::parse(ALICE).unwrap(), AuthScope::Owner),
    )
    .unwrap();
    let beta_sid = auth
        .insert(
            BETA_TOKEN,
            TokenGrant::bearer(Principal::parse(BETA).unwrap(), AuthScope::Peer),
        )
        .unwrap();
    auth.insert(
        VIEWER_TOKEN,
        TokenGrant::bearer(Principal::parse(VIEWER).unwrap(), AuthScope::ReadOnly),
    )
    .unwrap();
    (auth, beta_sid)
}

async fn bind_with_retry(addr: SocketAddr) -> TcpListener {
    for _ in 0..40 {
        if let Ok(l) = TcpListener::bind(addr).await {
            return l;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    TcpListener::bind(addr).await.expect("rebind same addr")
}

async fn next_msg(stream: &mut HttpEventStream) -> SseMessage {
    tokio::time::timeout(Duration::from_secs(10), stream.recv())
        .await
        .expect("SSE recv timeout")
        .expect("SSE stream ended unexpectedly")
}

async fn next_non_heartbeat(stream: &mut HttpEventStream) -> SseMessage {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let msg = next_msg(stream).await;
            if !matches!(msg, SseMessage::Heartbeat { .. }) {
                return msg;
            }
        }
    })
    .await
    .expect("SSE non-heartbeat recv timeout")
}

fn put_op(id: &str, tags: &[&str], owner: &str, body: Value) -> CommitOp {
    CommitOp::PutNode {
        id: Some(id.into()),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        owner: owner.into(),
        body,
    }
}

fn read_head_seq(backend: &dyn StoreBackend) -> u64 {
    match backend.read(StoreRead::SyncMeta).expect("sync_meta") {
        StoreReadResult::SyncMeta(m) => m.head_seq,
        other => panic!("expected SyncMeta, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_protocol_redirect_and_error_mapping_fail_closed() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let (auth, _) = build_auth();
    let server = StoreHttpServer::builder(backend)
        .auth_backend(auth as Arc<dyn AuthBackend>)
        .min_protocol_version(2)
        .build()
        .unwrap();

    let hello_saw_auth = Arc::new(AtomicBool::new(false));
    let force_426 = Arc::new(AtomicBool::new(false));
    let hsa = Arc::clone(&hello_saw_auth);
    let f426 = Arc::clone(&force_426);
    let router = server
        .router()
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let hsa = Arc::clone(&hsa);
            let f426 = Arc::clone(&f426);
            async move {
                if req.uri().path() == "/api/hello"
                    && req.headers().contains_key(axum_header::AUTHORIZATION)
                {
                    hsa.store(true, Ordering::Release);
                }
                if f426.load(Ordering::Acquire) && req.uri().path() == "/api/v1/commit" {
                    return (
                        AxumStatus::UPGRADE_REQUIRED,
                        axum::Json(json!({
                            "ok": false,
                            "code": "E_UPGRADE_REQUIRED",
                            "error": "server upgraded to v3"
                        })),
                    )
                        .into_response();
                }
                next.run(req).await
            }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let s = stop.clone();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move { s.cancelled().await })
            .await;
    });

    // Redirect server verifying `redirect::Policy::none()` never follows 302.
    let redir_hit_target = Arc::new(AtomicBool::new(false));
    let rht = Arc::clone(&redir_hit_target);
    let redir_app = Router::new()
        .route(
            "/api/hello",
            get(|| async { (AxumStatus::FOUND, [(axum_header::LOCATION, "/stolen")], "") }),
        )
        .route(
            "/stolen",
            get(move || {
                let rht = Arc::clone(&rht);
                async move {
                    rht.store(true, Ordering::Release);
                    AxumStatus::OK
                }
            }),
        );
    let r_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redir_base = format!("http://{}", r_listener.local_addr().unwrap());
    let rs = stop.clone();
    let r_srv = tokio::spawn(async move {
        let _ = axum::serve(r_listener, redir_app)
            .with_graceful_shutdown(async move { rs.cancelled().await })
            .await;
    });

    let f426_test = Arc::clone(&force_426);
    tokio::task::spawn_blocking(move || {
        // 401 on invalid token, zero token leakage in Debug or error.
        let bad_tok = "tok-invalid-never-leak-778899";
        let bad_cfg = fast_config(&base, bad_tok);
        assert!(!format!("{bad_cfg:?}").contains(bad_tok));
        let err = HttpStoreBackend::connect(bad_cfg.clone()).expect_err("must 401");
        assert!(matches!(err, HttpStoreError::Unauthorized(_)), "{err:?}");
        assert!(!err.to_string().contains(bad_tok));

        let lazy_bad = HttpStoreBackend::new(bad_cfg).unwrap();
        let lazy_err = lazy_bad
            .commit(&[], &[put_op("n1", &[], OMITTED_ACTOR, json!({}))])
            .expect_err("lazy commit must 401");
        assert!(matches!(lazy_err, CommitError::PermissionDenied(_)));
        assert!(!lazy_err.to_string().contains(bad_tok));

        // 426 on protocol version below min_protocol_version and above protocol_version.
        for ver in [1u32, 99u32] {
            let mut cfg = fast_config(&base, ALICE_TOKEN);
            cfg.protocol_version = ver;
            let err = HttpStoreBackend::connect(cfg).expect_err("must 426");
            assert!(
                matches!(err, HttpStoreError::UpgradeRequired(_)),
                "ver={ver}: {err:?}"
            );
        }

        // 403 on read-only commit and agent admin export.
        let viewer = HttpStoreBackend::connect(fast_config(&base, VIEWER_TOKEN)).unwrap();
        assert!(!viewer.backend_capabilities().unwrap().dynamic_table_ddl);
        let ro_err = viewer
            .commit(&[], &[put_op("n1", &[], OMITTED_ACTOR, json!({}))])
            .expect_err("read-only must 403");
        assert!(matches!(ro_err, CommitError::PermissionDenied(_)));

        let beta = HttpStoreBackend::connect(fast_config(&base, BETA_TOKEN)).unwrap();
        let exp_err = beta
            .export(StoreExportRequest::Manifest {
                include_blobs: false,
            })
            .expect_err("peer export must 403");
        assert!(exp_err.contains("E_PERMISSION_DENIED"), "{exp_err}");

        // 409 CAS conflict and 409 idempotency mismatch.
        let alice = HttpStoreBackend::connect(fast_config(&base, ALICE_TOKEN)).unwrap();
        let meta = CommitMeta::with_client_op_id("op-cas-1");
        alice
            .commit_with_meta(
                ALICE,
                &[],
                &[put_op("n1", &[], ALICE, json!({"v": 1}))],
                &meta,
            )
            .unwrap();
        let cas_err = alice
            .commit(
                &[Precondition::NodeVersion {
                    id: "n1".into(),
                    expected: 0,
                }],
                &[put_op("n1", &[], ALICE, json!({"v": 2}))],
            )
            .expect_err("stale CAS must 409");
        assert!(matches!(cas_err, CommitError::PreconditionFailed(_)));
        let idem_err = alice
            .commit_with_meta(
                ALICE,
                &[],
                &[put_op("n1", &[], ALICE, json!({"v": 2}))],
                &meta,
            )
            .expect_err("reused op_id with diff body must 409");
        assert!(matches!(idem_err, CommitError::IdempotencyConflict(_)));

        // Mid-flight 426 on /api/v1/commit after server upgrade.
        f426_test.store(true, Ordering::Release);
        let up_err = alice
            .commit(&[], &[put_op("n2", &[], ALICE, json!({}))])
            .expect_err("mid-flight 426");
        assert!(
            matches!(up_err, CommitError::Backend(ref m) if m.contains("E_UPGRADE_REQUIRED")),
            "{up_err:?}"
        );

        // 302 redirect is never followed.
        let r_err = HttpStoreBackend::connect(fast_config(&redir_base, ALICE_TOKEN))
            .expect_err("redirect must fail closed");
        assert!(matches!(r_err, HttpStoreError::Protocol(_)), "{r_err:?}");
    })
    .await
    .unwrap();

    assert!(
        !hello_saw_auth.load(Ordering::Acquire),
        "/api/hello must never receive Authorization header"
    );
    assert!(
        !redir_hit_target.load(Ordering::Acquire),
        "client must never follow HTTP redirects"
    );

    stop.cancel();
    let _ = srv.await;
    let _ = r_srv.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ambiguous_commit_drop_retries_with_client_op_id_and_never_retries_4xx() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let (auth, _) = build_auth();
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(auth as Arc<dyn AuthBackend>)
        .build()
        .unwrap();

    let commit_hits = Arc::new(AtomicUsize::new(0));
    let drop_next_body = Arc::new(AtomicBool::new(false));
    let stall_next_header = Arc::new(AtomicBool::new(false));
    let hits = Arc::clone(&commit_hits);
    let drop_b = Arc::clone(&drop_next_body);
    let stall_h = Arc::clone(&stall_next_header);

    let router = server
        .router()
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let hits = Arc::clone(&hits);
            let drop_b = Arc::clone(&drop_b);
            let stall_h = Arc::clone(&stall_h);
            async move {
                let is_commit = req.uri().path() == "/api/v1/commit";
                if is_commit {
                    hits.fetch_add(1, Ordering::AcqRel);
                }
                let resp = next.run(req).await;
                if is_commit && resp.status() == AxumStatus::OK {
                    if drop_b.swap(false, Ordering::AcqRel) {
                        // Commit already succeeded on the server; abort the
                        // response stream before any body byte reaches client.
                        let broken = tokio_stream::once(Err::<Bytes, io::Error>(io::Error::new(
                            io::ErrorKind::ConnectionReset,
                            "simulated dropped TCP response",
                        )));
                        return Response::builder()
                            .status(AxumStatus::OK)
                            .header(axum_header::CONTENT_TYPE, "application/json")
                            .body(Body::from_stream(broken))
                            .unwrap();
                    }
                    if stall_h.swap(false, Ordering::AcqRel) {
                        // Commit already succeeded; withhold headers past client timeout.
                        tokio::time::sleep(Duration::from_millis(600)).await;
                    }
                }
                resp
            }
        }));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let s = stop.clone();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move { s.cancelled().await })
            .await;
    });

    tokio::task::spawn_blocking(move || {
        let mut cfg = fast_config(&base, ALICE_TOKEN);
        cfg.request_timeout = Duration::from_millis(250);
        let alice = HttpStoreBackend::connect(cfg).unwrap();

        // 1. Explicit client_op_id + dropped response body -> retries once, deduped, 1 mutation.
        commit_hits.store(0, Ordering::Release);
        drop_next_body.store(true, Ordering::Release);
        let res = alice
            .commit_with_meta(
                ALICE,
                &[],
                &[put_op("drop-1", &["t"], ALICE, json!({"v": 1}))],
                &CommitMeta::with_client_op_id("op-drop-1"),
            )
            .expect("idempotent retry succeeds");
        assert_eq!(commit_hits.load(Ordering::Acquire), 2);
        assert!(res.deduped);
        assert_eq!(res.head_seq, 1);
        assert_eq!(read_head_seq(backend.as_ref()), 1);

        // 2. Explicit client_op_id + pre-header timeout -> retries once, deduped, 1 mutation.
        commit_hits.store(0, Ordering::Release);
        stall_next_header.store(true, Ordering::Release);
        let res2 = alice
            .commit_with_meta(
                ALICE,
                &[],
                &[put_op("drop-2", &["t"], ALICE, json!({"v": 1}))],
                &CommitMeta::with_client_op_id("op-drop-2"),
            )
            .expect("timeout retry succeeds");
        assert_eq!(commit_hits.load(Ordering::Acquire), 2);
        assert!(res2.deduped);
        assert_eq!(res2.head_seq, 2);
        assert_eq!(read_head_seq(backend.as_ref()), 2);

        // 3. auto_client_op_id = true on bare commit() -> synthesizes op_id, retries safely.
        let mut auto_cfg = fast_config(&base, ALICE_TOKEN);
        auto_cfg.auto_client_op_id = true;
        let alice_auto = HttpStoreBackend::connect(auto_cfg).unwrap();
        commit_hits.store(0, Ordering::Release);
        drop_next_body.store(true, Ordering::Release);
        let res3 = alice_auto
            .commit(&[], &[put_op("drop-3", &["t"], ALICE, json!({"v": 1}))])
            .expect("auto client_op_id retry succeeds");
        assert_eq!(commit_hits.load(Ordering::Acquire), 2);
        assert!(res3.deduped);
        assert!(res3
            .client_op_id
            .as_deref()
            .is_some_and(|id| id.starts_with("http_")));
        assert_eq!(read_head_seq(backend.as_ref()), 3);

        // 4. Bare commit without client_op_id (auto_client_op_id = false) does NOT retry drop.
        commit_hits.store(0, Ordering::Release);
        drop_next_body.store(true, Ordering::Release);
        let bare_err = alice
            .commit(&[], &[put_op("drop-4", &["t"], ALICE, json!({"v": 1}))])
            .expect_err("ambiguous non-idempotent drop must not retry");
        assert!(matches!(bare_err, CommitError::Backend(_)));
        assert_eq!(commit_hits.load(Ordering::Acquire), 1);
        assert_eq!(read_head_seq(backend.as_ref()), 4);

        // 5. 409, 403, and 400 are NEVER retried even with client_op_id set.
        commit_hits.store(0, Ordering::Release);
        let e409 = alice.commit_with_meta(
            ALICE,
            &[Precondition::NodeVersion {
                id: "drop-1".into(),
                expected: 99,
            }],
            &[put_op("drop-1", &["t"], ALICE, json!({"v": 2}))],
            &CommitMeta::with_client_op_id("op-409"),
        );
        assert!(matches!(e409, Err(CommitError::PreconditionFailed(_))));
        assert_eq!(commit_hits.load(Ordering::Acquire), 1);

        commit_hits.store(0, Ordering::Release);
        let e403 = alice.commit_with_meta(
            BETA,
            &[],
            &[put_op("drop-403", &["t"], BETA, json!({}))],
            &CommitMeta::with_client_op_id("op-403"),
        );
        assert!(matches!(e403, Err(CommitError::PermissionDenied(_))));
        assert_eq!(commit_hits.load(Ordering::Acquire), 1);

        commit_hits.store(0, Ordering::Release);
        let e400 = alice.commit_with_meta(
            ALICE,
            &[],
            &[put_op("", &["t"], ALICE, json!({}))],
            &CommitMeta::with_client_op_id("op-400"),
        );
        assert!(matches!(e400, Err(CommitError::Validation(_))));
        assert_eq!(commit_hits.load(Ordering::Acquire), 1);
    })
    .await
    .unwrap();

    stop.cancel();
    let _ = srv.await;
}

async fn spawn_basic(
    backend: Arc<dyn StoreBackend>,
    auth: Arc<DigestTokenAuthBackend>,
    addr: SocketAddr,
    max_gap: u64,
) -> StoreHttpHandle {
    let server = StoreHttpServer::builder(backend)
        .auth_backend(auth as Arc<dyn AuthBackend>)
        .sse_ring_capacity(max_gap as usize)
        .sse_max_gap(max_gap)
        .sse_catchup_poll_interval(Duration::from_millis(50))
        .sse_heartbeat_interval(Duration::from_millis(500))
        .build()
        .unwrap();
    let listener = bind_with_retry(addr).await;
    server.spawn(listener).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rolling_restart_same_addr_resumes_sse_without_loss_or_duplicates() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let (auth, _) = build_auth();
    let h1 = spawn_basic(
        Arc::clone(&backend),
        Arc::clone(&auth),
        "127.0.0.1:0".parse().unwrap(),
        256,
    )
    .await;
    let addr = h1.local_addr();
    let base = h1.base_url();

    let client = HttpStoreBackend::connect(fast_config(&base, ALICE_TOKEN)).unwrap();
    let mut stream = client.watch_events(HttpWatchOptions::default()).unwrap();
    let mut sub = client.subscribe_all();
    assert!(matches!(
        next_non_heartbeat(&mut stream).await,
        SseMessage::Hello(_)
    ));

    // Commit event 1 on server #1 and observe it.
    let c1 = client
        .commit(&[], &[put_op("ev-1", &["r"], ALICE, json!({"n": 1}))])
        .unwrap();
    assert_eq!(c1.head_seq, 1);
    let mut seen_seqs = Vec::new();
    match next_non_heartbeat(&mut stream).await {
        SseMessage::Event(ev) => seen_seqs.push(ev.seq),
        other => panic!("expected ev-1, got {other:?}"),
    }
    let n1 = tokio::time::timeout(Duration::from_secs(5), sub.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n1.head_seq, 1);

    // Also open a second stream right before shutdown that sees ONLY `hello` (0 events yet).
    let mut idle_stream = client.watch_events(HttpWatchOptions::default()).unwrap();
    assert!(matches!(
        next_non_heartbeat(&mut idle_stream).await,
        SseMessage::Hello(ref h) if h.head_seq == 1
    ));

    // Shut down server #1 and commit events 2 & 3 directly while server is offline.
    h1.shutdown().await.unwrap();
    let direct = Store::from_backend(Arc::clone(&backend));
    direct
        .commit_as(
            &Caller::new(ALICE),
            &[],
            &[put_op("ev-2", &["r"], ALICE, json!({"n": 2}))],
        )
        .unwrap();
    direct
        .commit_as(
            &Caller::new(ALICE),
            &[],
            &[put_op("ev-3", &["r"], ALICE, json!({"n": 3}))],
        )
        .unwrap();

    // Start server #2 on the exact same address.
    let h2 = spawn_basic(Arc::clone(&backend), Arc::clone(&auth), addr, 256).await;

    // Commit event 4 through the existing HttpStoreBackend.
    let c4 = client
        .commit_with_meta(
            ALICE,
            &[],
            &[put_op("ev-4", &["r"], ALICE, json!({"n": 4}))],
            &CommitMeta::with_client_op_id("op-after-restart"),
        )
        .unwrap();
    assert_eq!(c4.head_seq, 4);

    while seen_seqs.len() < 4 {
        match next_non_heartbeat(&mut stream).await {
            SseMessage::Hello(_) => {}
            SseMessage::Event(ev) => seen_seqs.push(ev.seq),
            other => panic!("unexpected SSE message during rolling restart: {other:?}"),
        }
    }
    assert_eq!(seen_seqs, vec![1, 2, 3, 4]);

    let mut idle_seqs = Vec::new();
    while idle_seqs.len() < 3 {
        match next_non_heartbeat(&mut idle_stream).await {
            SseMessage::Hello(_) => {}
            SseMessage::Event(ev) => idle_seqs.push(ev.seq),
            other => panic!("unexpected SSE message on idle stream: {other:?}"),
        }
    }
    assert_eq!(idle_seqs, vec![2, 3, 4]);

    // Shared `StoreSubscription` hub also reconnects and wakes through seq 4.
    let mut hub_max = 1u64;
    while hub_max < 4 {
        let n = tokio::time::timeout(Duration::from_secs(5), sub.recv())
            .await
            .unwrap()
            .unwrap();
        hub_max = hub_max.max(n.head_seq);
    }
    assert!(client.sse_stats().reconnects >= 1);

    drop(stream);
    drop(idle_stream);
    drop(sub);
    drop(client);
    h2.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sse_propagates_resync_on_gap_acl_store_change_and_closes_on_revocation() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let (auth, beta_sid) = build_auth();
    let h1 = spawn_basic(
        Arc::clone(&backend),
        Arc::clone(&auth),
        "127.0.0.1:0".parse().unwrap(),
        2,
    )
    .await;
    let addr = h1.local_addr();
    let base = h1.base_url();

    let alice = HttpStoreBackend::connect(fast_config(&base, ALICE_TOKEN)).unwrap();
    let mut live = alice.watch_events(HttpWatchOptions::default()).unwrap();
    let _hub_sub = alice.subscribe_all();
    assert!(matches!(
        next_non_heartbeat(&mut live).await,
        SseMessage::Hello(_)
    ));

    // 1. AclChanged resync.
    h1.invalidate_acl();
    match next_non_heartbeat(&mut live).await {
        SseMessage::Resync(r) => assert_eq!(r.reason, ResyncReason::AclChanged),
        other => panic!("expected AclChanged resync, got {other:?}"),
    }

    // 2. GapExceeded resync (max_gap = 2, commit 5 events, resume from since_seq = 0).
    for i in 1..=5 {
        alice
            .commit(
                &[],
                &[put_op(&format!("g-{i}"), &["g"], ALICE, json!({"i": i}))],
            )
            .unwrap();
    }
    let mut gap_stream = alice
        .watch_events(HttpWatchOptions {
            since_seq: Some(0),
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        next_non_heartbeat(&mut gap_stream).await,
        SseMessage::Hello(_)
    ));
    match next_non_heartbeat(&mut gap_stream).await {
        SseMessage::Resync(r) => {
            assert_eq!(r.reason, ResyncReason::GapExceeded);
            assert_eq!(r.head_seq, 5);
        }
        other => panic!("expected GapExceeded resync, got {other:?}"),
    }
    drop(gap_stream);

    // Drain live stream up to seq 5.
    loop {
        match next_non_heartbeat(&mut live).await {
            SseMessage::Event(ev) if ev.seq >= 5 => break,
            SseMessage::Resync(r) if r.head_seq >= 5 => break,
            _ => {}
        }
    }

    // 3. StoreChanged resync when a fresh store replaces server #1 on the same addr.
    h1.shutdown().await.unwrap();
    let fresh_backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let h2 = spawn_basic(fresh_backend, Arc::clone(&auth), addr, 16).await;

    loop {
        match next_non_heartbeat(&mut live).await {
            SseMessage::Hello(_) => {}
            SseMessage::Resync(r) => {
                assert_eq!(r.reason, ResyncReason::StoreChanged);
                assert_eq!(r.head_seq, 0);
                break;
            }
            other => panic!("expected StoreChanged resync, got {other:?}"),
        }
    }
    // Event seq=1 on the new store must NOT be dropped as a duplicate of old seq<=5.
    alice
        .commit(&[], &[put_op("fresh-1", &["f"], ALICE, json!({}))])
        .unwrap();
    match next_non_heartbeat(&mut live).await {
        SseMessage::Event(ev) => {
            assert_eq!(ev.seq, 1);
            assert_eq!(ev.target, "fresh-1");
        }
        other => panic!("expected fresh-1 event, got {other:?}"),
    }

    // 4. Revoked token closes SSE stream fail-closed with 401 Unauthorized.
    let beta = HttpStoreBackend::connect(fast_config(&base, BETA_TOKEN)).unwrap();
    let mut beta_stream = beta.watch_events(HttpWatchOptions::default()).unwrap();
    assert!(matches!(
        next_non_heartbeat(&mut beta_stream).await,
        SseMessage::Hello(_)
    ));
    assert!(auth.revoke_session(&beta_sid));
    match next_non_heartbeat(&mut beta_stream).await {
        SseMessage::Closed(HttpStoreError::Unauthorized(_)) => {}
        other => panic!("expected Closed(Unauthorized), got {other:?}"),
    }

    drop(live);
    drop(beta_stream);
    drop(alice);
    drop(beta);
    h2.shutdown().await.unwrap();
}

struct ReplicaAuthorizer;

impl ReadAuthorizer for ReplicaAuthorizer {
    fn name(&self) -> &str {
        "replica-acl"
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(!node.has_tag("restricted") || ctx.is_human)
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        event.target.starts_with("acl:bump")
    }
}

/// Wraps a shared `MemoryBackend` with a private per-replica `PublishHub` so
/// replica B receives zero in-process push notifications from replica A and
/// must discover cross-replica writes via `StoreHttpServer`'s catch-up poll.
struct IsolatedPubsubReplica {
    shared: Arc<MemoryBackend>,
    local_hub: PublishHub,
}

impl IsolatedPubsubReplica {
    fn wrap(shared: Arc<MemoryBackend>) -> Arc<dyn StoreBackend> {
        Arc::new(Self {
            shared,
            local_hub: PublishHub::default(),
        })
    }
}

impl StoreBackend for IsolatedPubsubReplica {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.shared.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.shared.ensure_table_spec(spec)
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        let res = self.shared.commit(preconditions, ops)?;
        self.local_hub.notify_events(res.head_seq, &res.events);
        Ok(res)
    }
    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let res = self
            .shared
            .commit_with_meta(caller, preconditions, ops, meta)?;
        self.local_hub.notify_events(res.head_seq, &res.events);
        Ok(res)
    }
    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        self.shared
            .lookup_commit_dedupe(caller, client_op_id, request_hash)
    }
    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        self.shared
            .reserve_op(caller, client_op_id, boot_id, request_hash)
    }
    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        self.shared
            .complete_op(caller, client_op_id, boot_id, completion)
    }
    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        self.shared.fail_op_unknown(caller, client_op_id, boot_id)
    }
    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        self.shared.op_status(caller, client_op_id, current_boot_id)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.shared.read(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.shared.try_read_table_spec(spec, req)
    }
    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        self.shared.table_revs(tables)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.local_hub.subscribe(handles, false)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.local_hub.subscribe(&[], true)
    }
    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &WatchFilter,
    ) -> StoreSubscription {
        self.local_hub.subscribe_filtered(
            handles.unwrap_or(&[]),
            handles.is_none(),
            Some(filter.clone()),
        )
    }
}

async fn spawn_replica(backend: Arc<dyn StoreBackend>) -> StoreHttpHandle {
    let (auth, _) = build_auth();
    let server = StoreHttpServer::builder(backend)
        .auth_backend(auth as Arc<dyn AuthBackend>)
        .read_authorizer(Arc::new(ReplicaAuthorizer))
        .rev_epoch("shared-epoch-1")
        .sse_catchup_poll_interval(Duration::from_millis(50))
        .sse_heartbeat_interval(Duration::from_millis(500))
        .build()
        .expect("build replica");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind replica");
    server.spawn(listener).expect("spawn replica")
}

async fn run_two_replica_parity(
    label: &str,
    backend_a: Arc<dyn StoreBackend>,
    backend_b: Arc<dyn StoreBackend>,
) {
    let rep_a = spawn_replica(backend_a).await;
    let rep_b = spawn_replica(backend_b).await;
    let url_a = rep_a.base_url();
    let url_b = rep_b.base_url();

    let alice_a = HttpStoreBackend::connect(fast_config(&url_a, ALICE_TOKEN)).unwrap();
    let alice_b = HttpStoreBackend::connect(fast_config(&url_b, ALICE_TOKEN)).unwrap();
    let beta_b = HttpStoreBackend::connect(fast_config(&url_b, BETA_TOKEN)).unwrap();

    // 1. Cross-replica commit on A -> read on B.
    alice_a
        .commit(
            &[],
            &[put_op("cross-1", &["pub"], ALICE, json!({"from": "a"}))],
        )
        .unwrap();
    match alice_b
        .read(StoreRead::Node {
            id: "cross-1".into(),
        })
        .unwrap()
    {
        StoreReadResult::Node(Some(n)) => assert_eq!(n.body, json!({"from": "a"})),
        other => panic!("{label}: expected cross-1 on replica B, got {other:?}"),
    }

    // 2. Cross-replica table_revs & weak ETag invalidation on silent TablePut.
    let kv = conformance_kv_spec();
    alice_a.ensure_table_spec(&kv).unwrap();
    let raw_http = Client::builder().no_proxy().build().unwrap();
    let r1 = raw_http
        .post(format!("{url_b}/api/v1/table_revs"))
        .bearer_auth(ALICE_TOKEN)
        .json(&TableRevsRequest {
            tables: vec!["conf_kv".into()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let etag1 = r1
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let r304 = raw_http
        .post(format!("{url_b}/api/v1/table_revs"))
        .bearer_auth(ALICE_TOKEN)
        .header(header::IF_NONE_MATCH, &etag1)
        .json(&TableRevsRequest {
            tables: vec!["conf_kv".into()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r304.status(), StatusCode::NOT_MODIFIED, "{label}: 304");

    let head_before_silent = read_head_seq(&alice_b);
    let mut vals = BTreeMap::new();
    vals.insert("seq_id".into(), SqlVal::Int(1));
    vals.insert("label".into(), SqlVal::Text("silent".into()));
    vals.insert("extra".into(), SqlVal::Null);
    alice_a
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "conf_kv".into(),
                pk: SqlVal::Int(1),
                values: vals,
                actor: ALICE.into(),
                silent: true,
            }],
        )
        .unwrap();
    assert_eq!(read_head_seq(&alice_b), head_before_silent);
    assert_eq!(
        alice_b.table_revs(&["conf_kv".into()]).unwrap(),
        Some(BTreeMap::from([("conf_kv".into(), 1)])),
        "{label}: replica B sees bumped table_rev"
    );
    let r2 = raw_http
        .post(format!("{url_b}/api/v1/table_revs"))
        .bearer_auth(ALICE_TOKEN)
        .header(header::IF_NONE_MATCH, &etag1)
        .json(&TableRevsRequest {
            tables: vec!["conf_kv".into()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK, "{label}: ETag invalidated");
    let etag2 = r2
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_ne!(etag1, etag2);
    let acl_epoch_before = parse_weak_etag(&etag2).unwrap().viewer_rev;

    // 3. Cross-replica ACL-filtered SSE: commit restricted + public on A, beta watches B.
    let mut beta_sse = beta_b.watch_events(HttpWatchOptions::default()).unwrap();
    assert!(matches!(
        next_non_heartbeat(&mut beta_sse).await,
        SseMessage::Hello(_)
    ));
    alice_a
        .commit(&[], &[put_op("sec-1", &["restricted"], ALICE, json!({}))])
        .unwrap();
    alice_a
        .commit(&[], &[put_op("pub-1", &["pub"], ALICE, json!({}))])
        .unwrap();
    match next_non_heartbeat(&mut beta_sse).await {
        SseMessage::Event(ev) => assert_eq!(ev.target, "pub-1", "{label}: beta filtered"),
        other => panic!("{label}: expected pub-1 on beta SSE, got {other:?}"),
    }
    drop(beta_sse);

    // 4. Concurrent ACL commits across A and B trigger AclChanged resync + ETag epoch bump.
    let mut alice_b_sse = alice_b.watch_events(HttpWatchOptions::default()).unwrap();
    assert!(matches!(
        next_non_heartbeat(&mut alice_b_sse).await,
        SseMessage::Hello(_)
    ));
    let aa = alice_a.clone();
    let ab = alice_b.clone();
    let (ra, rb) = tokio::join!(
        tokio::task::spawn_blocking(move || {
            aa.commit(&[], &[put_op("acl:bump-a", &["acl"], ALICE, json!({}))])
        }),
        tokio::task::spawn_blocking(move || {
            ab.commit(&[], &[put_op("acl:bump-b", &["acl"], ALICE, json!({}))])
        }),
    );
    let max_acl_seq = ra
        .unwrap()
        .unwrap()
        .head_seq
        .max(rb.unwrap().unwrap().head_seq);
    let mut saw_acl_resync = false;
    loop {
        match next_non_heartbeat(&mut alice_b_sse).await {
            SseMessage::Resync(r) if r.reason == ResyncReason::AclChanged => {
                saw_acl_resync = true;
                if r.head_seq >= max_acl_seq {
                    break;
                }
            }
            SseMessage::Event(ev) if ev.seq >= max_acl_seq && saw_acl_resync => break,
            SseMessage::Event(_) | SseMessage::Hello(_) => {}
            other => panic!("{label}: unexpected msg during ACL bump: {other:?}"),
        }
    }
    assert!(saw_acl_resync);
    drop(alice_b_sse);

    let r3 = raw_http
        .post(format!("{url_b}/api/v1/table_revs"))
        .bearer_auth(ALICE_TOKEN)
        .json(&TableRevsRequest {
            tables: vec!["conf_kv".into()],
        })
        .send()
        .await
        .unwrap();
    let etag3 = r3.headers().get(header::ETAG).unwrap().to_str().unwrap();
    assert!(
        parse_weak_etag(etag3).unwrap().viewer_rev > acl_epoch_before,
        "{label}: acl_epoch must advance in ETag"
    );

    // 5. Rolling replica restart failover A -> B with Last-Event-ID + client_op_id dedupe.
    let mut fo_cfg = fast_config(&url_a, ALICE_TOKEN);
    fo_cfg.failover_urls = vec![url_b.clone()];
    let fo = HttpStoreBackend::connect(fo_cfg).unwrap();
    assert_eq!(fo.active_base_url(), url_a);
    let mut fo_sse = fo.watch_events(HttpWatchOptions::default()).unwrap();
    assert!(matches!(
        next_non_heartbeat(&mut fo_sse).await,
        SseMessage::Hello(_)
    ));

    let m1_ops = vec![put_op("fo-1", &["fo"], ALICE, json!({"n": 1}))];
    let m1_meta = CommitMeta::with_client_op_id("rep-op-1");
    let m1 = fo.commit_with_meta(ALICE, &[], &m1_ops, &m1_meta).unwrap();
    let mut seen_targets = Vec::new();
    match next_non_heartbeat(&mut fo_sse).await {
        SseMessage::Event(ev) => seen_targets.push(ev.target),
        other => panic!("{label}: expected fo-1, got {other:?}"),
    }

    // Kill replica A while fo_sse is live; commit fo-2 on B.
    drop(alice_a);
    rep_a.shutdown().await.unwrap();
    let m2 = alice_b
        .commit(&[], &[put_op("fo-2", &["fo"], ALICE, json!({"n": 2}))])
        .unwrap();

    // Replay rep-op-1 through failover client -> lands on B, deduped, zero duplicate write.
    let replay = fo.commit_with_meta(ALICE, &[], &m1_ops, &m1_meta).unwrap();
    assert!(replay.deduped, "{label}: cross-replica dedupe");
    assert_eq!(replay.head_seq, m1.head_seq);
    assert_eq!(read_head_seq(&alice_b), m2.head_seq);
    assert_eq!(fo.active_base_url(), url_b);

    // Commit fo-3 through failover client.
    fo.commit_with_meta(
        ALICE,
        &[],
        &[put_op("fo-3", &["fo"], ALICE, json!({"n": 3}))],
        &CommitMeta::with_client_op_id("rep-op-3"),
    )
    .unwrap();

    while seen_targets.len() < 3 {
        match next_non_heartbeat(&mut fo_sse).await {
            SseMessage::Hello(_) => {}
            SseMessage::Event(ev) => seen_targets.push(ev.target),
            other => panic!("{label}: unexpected failover SSE msg: {other:?}"),
        }
    }
    assert_eq!(seen_targets, vec!["fo-1", "fo-2", "fo-3"], "{label}");

    drop(fo_sse);
    drop(fo);
    drop(alice_b);
    drop(beta_b);
    rep_b.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_replica_parity_shared_memory_isolated_pubsub() {
    let shared = Arc::new(MemoryBackend::new());
    let a = IsolatedPubsubReplica::wrap(Arc::clone(&shared));
    let b = IsolatedPubsubReplica::wrap(shared);
    run_two_replica_parity("memory-2rep", a, b).await;
}

fn find_file_under(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let cand = dir.join(name);
    if cand.is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_file_under(&p, name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_optional_bin(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    exe.as_ref()
        .and_then(|e| {
            e.ancestors()
                .skip(1)
                .take(6)
                .map(|d| d.join(name))
                .find(|p| p.is_file())
        })
        .or_else(|| {
            std::env::var_os("TEST_SRCDIR")
                .and_then(|d| find_file_under(&PathBuf::from(d), name, 8))
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".cargo/bin").join(name))
                .filter(|p| p.is_file())
        })
}

fn open_stdio_backend(bin: &Path, target: &str) -> Arc<dyn StoreBackend> {
    Arc::new(
        RpcStoreBackend::connect_stdio(
            bin,
            &[],
            &[
                ("IMP_STORE_TARGET", ""),
                ("IMP_POSTGRES_URL", ""),
                ("IMP_POSTGRES_DIRECT_URL", ""),
            ],
            StoreOpenParams {
                target: target.to_string(),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("connect_stdio {} failed: {e}", bin.display())),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_replica_parity_sqlite_wal_if_available() {
    let Some(store_bin) = find_optional_bin("impromptu-store") else {
        eprintln!("skipping SQLite WAL 2-replica parity: impromptu-store binary not found");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("shared.db");
    let target = db_path.to_string_lossy().into_owned();
    let a = open_stdio_backend(&store_bin, &target);
    let b = open_stdio_backend(&store_bin, &target);
    run_two_replica_parity("sqlite-wal-2rep", a, b).await;
}

fn find_pg_bin_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("IMP_TEST_PG_BIN_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/opt/postgresql-17.12/bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path));
    }
    candidates
        .into_iter()
        .find(|d| d.join("initdb").is_file() && d.join("pg_ctl").is_file())
}

struct DisposablePgCluster {
    pg_ctl: PathBuf,
    data_dir: PathBuf,
    dsn: String,
    _tmp: tempfile::TempDir,
}

impl DisposablePgCluster {
    fn start(pg_bin: &Path) -> Result<Self, String> {
        let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let data_dir = tmp.path().join("data");
        let sock_dir = tmp.path().join("sock");
        let log_file = tmp.path().join("pg.log");
        fs::create_dir_all(&sock_dir).map_err(|e| format!("mkdir sock: {e}"))?;

        let init = Command::new(pg_bin.join("initdb"))
            .args([
                "-D",
                &data_dir.to_string_lossy(),
                "-U",
                "imp",
                "--auth=trust",
                "--no-sync",
                "--encoding=UTF8",
                "--locale=C",
            ])
            .output()
            .map_err(|e| format!("run initdb: {e}"))?;
        if !init.status.success() {
            return Err(format!(
                "initdb failed: {}",
                String::from_utf8_lossy(&init.stderr)
            ));
        }

        let port = loop {
            let probe =
                std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
            let p = probe.local_addr().map_err(|e| format!("addr: {e}"))?.port();
            if p != 55430 && p != 7700 && p != 7701 {
                break p;
            }
        };

        let pg_ctl = pg_bin.join("pg_ctl");
        let opts = format!(
            "-k {} -h 127.0.0.1 -p {port} -c fsync=off -c synchronous_commit=off -c max_connections=32",
            sock_dir.to_string_lossy()
        );
        let start = Command::new(&pg_ctl)
            .args([
                "-D",
                &data_dir.to_string_lossy(),
                "-l",
                &log_file.to_string_lossy(),
                "-w",
                "-t",
                "15",
                "-o",
                &opts,
                "start",
            ])
            .output()
            .map_err(|e| format!("run pg_ctl start: {e}"))?;
        if !start.status.success() {
            let log = fs::read_to_string(&log_file).unwrap_or_default();
            return Err(format!(
                "pg_ctl start failed: {} | log: {log}",
                String::from_utf8_lossy(&start.stderr)
            ));
        }

        Ok(Self {
            pg_ctl,
            data_dir,
            dsn: format!("postgres://imp@127.0.0.1:{port}/postgres?scope=store_http_2rep"),
            _tmp: tmp,
        })
    }
}

impl Drop for DisposablePgCluster {
    fn drop(&mut self) {
        let _ = Command::new(&self.pg_ctl)
            .args([
                "-D",
                &self.data_dir.to_string_lossy(),
                "-m",
                "immediate",
                "-w",
                "-t",
                "5",
                "stop",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_replica_parity_postgres_17_if_available() {
    let Some(pg_bin) = find_pg_bin_dir() else {
        eprintln!("skipping PostgreSQL 2-replica parity: initdb/pg_ctl not found");
        return;
    };
    let Some(pg_store_bin) = find_optional_bin("impromptu-postgres-store") else {
        eprintln!("skipping PostgreSQL 2-replica parity: impromptu-postgres-store not found");
        return;
    };
    let cluster = tokio::task::spawn_blocking(move || DisposablePgCluster::start(&pg_bin))
        .await
        .expect("join pg start")
        .expect("start disposable PostgreSQL cluster");

    let a = open_stdio_backend(&pg_store_bin, &cluster.dsn);
    let b = open_stdio_backend(&pg_store_bin, &cluster.dsn);
    run_two_replica_parity("postgres-17-2rep", a, b).await;
    drop(cluster);
}

#[tokio::test]
async fn concurrent_direct_acl_commit_invalidates_cached_etag_on_post_catchup_read() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let (auth, _) = build_auth();
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(auth as Arc<dyn AuthBackend>)
        .read_authorizer(Arc::new(ReplicaAuthorizer))
        .rev_epoch("acl-race-epoch")
        .sse_catchup_poll_interval(Duration::from_secs(30))
        .build()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let handle = server.spawn(listener).unwrap();
    let base = handle.base_url();
    let http = Client::builder().no_proxy().build().unwrap();

    backend
        .commit(&[], &[put_op("n:pub-1", &["doc"], ALICE, json!({"v": 1}))])
        .unwrap();

    let read_req = json!({
        "op": "read",
        "read": {
            "Nodes": {
                "owner": null,
                "tags": ["doc"],
                "any_tags": [],
                "exclude_tags": [],
                "limit": null
            }
        }
    });
    let r1 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth(ALICE_TOKEN)
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let etag1 = r1
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let acl_before = parse_weak_etag(&etag1).unwrap().viewer_rev;

    let query_req = json!({
        "op": "tagged_page",
        "query": {
            "tag": "doc",
            "limit": 10
        }
    });
    let q1 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth(ALICE_TOKEN)
        .json(&query_req)
        .send()
        .await
        .unwrap();
    assert_eq!(q1.status(), StatusCode::OK);
    let q_etag1 = q1
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(parse_weak_etag(&q_etag1).unwrap().viewer_rev, acl_before);

    // Commit an ACL-changing event directly to the underlying backend (bypassing
    // HTTP commit handler and long before the 30s background poll fires).
    backend
        .commit(&[], &[put_op("acl:bump-direct", &["acl"], ALICE, json!({}))])
        .unwrap();

    // Immediate read and query with stale If-None-Match must catch up, advance
    // acl_epoch, and return 200 (never a stale 304).
    let r2 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth(ALICE_TOKEN)
        .header(header::IF_NONE_MATCH, &etag1)
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let etag2 = r2
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let parsed2 = parse_weak_etag(&etag2).unwrap();
    assert!(
        parsed2.viewer_rev > acl_before,
        "post-catchup acl_epoch must advance before ETag comparison"
    );
    assert_eq!(
        r2.headers().get("x-imp-rev-epoch").unwrap(),
        "acl-race-epoch"
    );

    let q2 = http
        .post(format!("{base}/api/v1/query"))
        .bearer_auth(ALICE_TOKEN)
        .header(header::IF_NONE_MATCH, &q_etag1)
        .json(&query_req)
        .send()
        .await
        .unwrap();
    assert_eq!(q2.status(), StatusCode::OK);
    let q_etag2 = q2
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        parse_weak_etag(&q_etag2).unwrap().viewer_rev > acl_before,
        "post-catchup query acl_epoch must advance before ETag comparison"
    );

    handle.shutdown().await.unwrap();
}
