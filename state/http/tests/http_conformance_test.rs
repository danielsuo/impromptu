//! Shared `impromptu_store::conformance` suite and typed lease/blob/op-renew
//! round-trip tests over `HttpStoreBackend -> StoreHttpServer`.

use impromptu_store::conformance::{
    assert_snapshot_parity, run_conformance, run_conformance_with_clock, BackendCapabilities,
    ConformanceReport, CONFORMANCE_INITIAL_CLOCK_MS,
};
use impromptu_store::rpc::StoreOpenParams;
use impromptu_store::rpc_backend::RpcStoreBackend;
use impromptu_store::rpc_server::{StoreServerAuth, StoreSessionAuth};
use impromptu_store::scratch::{ScratchCommitRequest, ScratchCommitResponse};
use impromptu_store::{
    sha256_hex_json, CommitError, CommitMeta, CommitOp, CommitResult, Handle, IncomingTreeQuery,
    IncomingTreeResult, MemoryBackend, Node, OpCompletion, OpReserveResult, OpStatusRecord,
    Precondition, StoreBackend, StoreEvent, StoreExportRequest, StoreExportResult, StoreRead,
    StoreReadResult, StoreSubscription, TableSchema, TableSpec, TaggedPageQuery, TaggedPageResult,
    WatchFilter,
};
use impromptu_store_http::{
    AuthBackend, AuthScope, BearerToken, DigestTokenAuthBackend, HttpStoreBackend,
    HttpStoreClientConfig, HttpStoreError, LeaseAcquireRequest, LeaseReleaseRequest,
    LeaseRenewRequest, Principal, StoreHttpHandle, StoreHttpServer, TokenGrant,
    TABLE_REVS_CAPABILITY,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

const ALICE: &str = "human:alice";
const ALPHA: &str = "agent:alpha";
const ALICE_TOKEN: &str = "tok-conf-alice-owner";
const ALPHA_TOKEN: &str = "tok-conf-alpha-peer";

fn memory_caps() -> BackendCapabilities {
    BackendCapabilities {
        persistent: true,
        has_path: false,
        is_distributed: false,
        is_remote_rpc: false,
        dynamic_table_ddl: true,
        commit_dedupe: true,
        op_reservation: true,
        prune_events: true,
        deleted_node_tags: true,
        advance_after_cursor: true,
        simulate_scratch: true,
        file_action: true,
        open_sibling: true,
        drop_table: true,
        table_revs: true,
        export: true,
        isolate_edge_kind: true,
        push_watch_filter: true,
    }
}

fn run_memory_reference() -> (Arc<dyn StoreBackend>, ConformanceReport) {
    let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c = Arc::clone(&clock);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    let rep = run_conformance_with_clock(Arc::clone(&backend), memory_caps(), Some(&clock))
        .expect("MemoryBackend conformance");
    (backend, rep)
}

/// Test-only router pairing two strictly principal-bound `HttpStoreBackend`
/// clients (`human:alice` owner + `agent:alpha` peer) so the shared
/// multi-caller conformance suite runs end-to-end over HTTP without weakening
/// `StoreHttpServer`'s per-token principal binding.
struct DualPrincipalHttp {
    alice: Arc<HttpStoreBackend>,
    alpha: Arc<HttpStoreBackend>,
}

impl DualPrincipalHttp {
    fn for_caller(&self, caller: &str) -> &HttpStoreBackend {
        if caller == ALPHA {
            &self.alpha
        } else {
            &self.alice
        }
    }
}

impl StoreBackend for DualPrincipalHttp {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.alice.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.alice.ensure_table_spec(spec)
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.alice.commit(preconditions, ops)
    }
    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.for_caller(caller)
            .commit_with_meta(caller, preconditions, ops, meta)
    }
    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.for_caller(caller)
            .commit_as_caller(caller, preconditions, ops, delegated_tags)
    }
    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        self.for_caller(caller)
            .lookup_commit_dedupe(caller, client_op_id, request_hash)
    }
    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        self.for_caller(caller)
            .reserve_op(caller, client_op_id, boot_id, request_hash)
    }
    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        self.for_caller(caller)
            .renew_op(caller, client_op_id, boot_id)
    }
    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        self.for_caller(caller)
            .complete_op(caller, client_op_id, boot_id, completion)
    }
    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        self.for_caller(caller)
            .fail_op_unknown(caller, client_op_id, boot_id)
    }
    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        self.for_caller(caller)
            .op_status(caller, client_op_id, current_boot_id)
    }
    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        self.alice.prune_events_through(through_seq)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.alice.read(req)
    }
    fn active_nodes_page(&self, after_id: Option<&str>, limit: usize) -> Result<Vec<Node>, String> {
        self.alice.active_nodes_page(after_id, limit)
    }
    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        self.alice.query_tagged_page(req)
    }
    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        self.alice.query_incoming_tree(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.alice.try_read_table_spec(spec, req)
    }
    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        self.alice.table_revs(tables)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.alice.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.alice.subscribe_all()
    }
    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &WatchFilter,
    ) -> StoreSubscription {
        self.alice.subscribe_filtered(handles, filter)
    }
    fn isolate_edge_kind(&self, kind: &str) {
        self.alice.isolate_edge_kind(kind);
        self.alpha.isolate_edge_kind(kind);
    }
    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.alice.isolated_edge_kinds()
    }
    fn is_remote_rpc(&self) -> bool {
        self.alice.is_remote_rpc()
    }
    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        self.alice.simulate_scratch(known_tables, req)
    }
    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        self.alice.simulate_scratch_empty(known_tables, req)
    }
    fn export(&self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
        self.alice.export(req)
    }
    fn cancel_reconnect(&self) {
        self.alice.cancel_reconnect();
        self.alpha.cancel_reconnect();
    }
}

fn build_auth() -> Arc<DigestTokenAuthBackend> {
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_http_conf"));
    auth.insert(
        ALICE_TOKEN,
        TokenGrant::bearer(Principal::parse(ALICE).unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        ALPHA_TOKEN,
        TokenGrant::bearer(Principal::parse(ALPHA).unwrap(), AuthScope::Peer),
    )
    .unwrap();
    auth
}

async fn spawn_server(
    backend: Arc<dyn StoreBackend>,
    base_path: &str,
    max_blob_bytes: usize,
) -> StoreHttpHandle {
    let auth = build_auth();
    let server = StoreHttpServer::builder(backend)
        .auth_backend(auth as Arc<dyn AuthBackend>)
        .base_path(base_path)
        .max_blob_bytes(max_blob_bytes)
        .sse_catchup_poll_interval(Duration::from_millis(50))
        .sse_heartbeat_interval(Duration::from_secs(15))
        .build()
        .expect("build server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    server.spawn(listener).expect("spawn")
}

fn connect_client(base_url: &str, token: &str) -> Arc<HttpStoreBackend> {
    let cfg = HttpStoreClientConfig::new(base_url, BearerToken::new(token).unwrap());
    Arc::new(HttpStoreBackend::connect(cfg).expect("connect HttpStoreBackend"))
}

fn read_all_events(backend: &dyn StoreBackend) -> Vec<StoreEvent> {
    match backend
        .read(StoreRead::EventsSince {
            since_seq: 0,
            limit: Some(5_000),
        })
        .expect("read events")
    {
        StoreReadResult::Events(evs) => evs,
        other => panic!("expected Events, got {other:?}"),
    }
}

fn verify_http_conformance(label: &str, base_url: &str, clock: Option<&AtomicI64>) {
    let (mem_backend, mem) = run_memory_reference();
    let alice = connect_client(base_url, ALICE_TOKEN);
    let alpha = connect_client(base_url, ALPHA_TOKEN);

    let hello = alice.hello().expect("hello");
    assert!(hello
        .capabilities
        .contains(&TABLE_REVS_CAPABILITY.to_string()));

    let alice_caps = alice.backend_capabilities().expect("alice caps");
    assert!(alice_caps.is_remote_rpc);
    assert!(alice_caps.table_revs);
    assert!(alice_caps.commit_dedupe);
    assert!(alice_caps.op_reservation);
    assert!(alice_caps.export);
    assert!(alice_caps.prune_events);
    assert!(!alice_caps.file_action);
    assert!(!alice_caps.open_sibling);
    assert!(!alice_caps.drop_table);

    let alpha_caps = alpha.backend_capabilities().expect("alpha caps");
    assert!(!alpha_caps.export);
    assert!(!alpha_caps.prune_events);
    assert!(alpha_caps.table_revs);

    // Confirm strict per-token principal binding before running conformance.
    let spoof = alice.commit_as_caller(
        ALPHA,
        &[],
        &[CommitOp::PutNode {
            id: Some("spoof".into()),
            tags: vec!["x".into()],
            owner: ALPHA.into(),
            body: json!({}),
        }],
        &[],
    );
    assert!(
        matches!(spoof, Err(CommitError::PermissionDenied(_))),
        "alice must not impersonate alpha: {spoof:?}"
    );
    let spoof_op = alice.reserve_op(
        ALPHA,
        "spoof-op",
        "boot-1",
        &sha256_hex_json(&json!({"x": 1})),
    );
    assert!(matches!(spoof_op, Err(CommitError::PermissionDenied(_))));
    assert!(alpha
        .export(StoreExportRequest::Manifest {
            include_blobs: false,
        })
        .is_err());
    assert!(alpha.prune_events_through(0).is_err());

    let dual: Arc<dyn StoreBackend> = Arc::new(DualPrincipalHttp {
        alice: Arc::clone(&alice),
        alpha: Arc::clone(&alpha),
    });
    let http_rep = match clock {
        Some(c) => run_conformance_with_clock(dual, alice_caps, Some(c)),
        None => run_conformance(dual, alice_caps),
    }
    .unwrap_or_else(|e| panic!("{label} conformance failed: {e}"));

    // `StoreHttpServer` enforces `SessionReadPolicy::Principal` for `alice`, so
    // `EventsSince` hides `alpha`'s private `conf-del-priv` events and
    // `alpha`-owned deleted-node `node.put` events per `SessionReadPolicy`,
    // while `alice`'s owner-only `export` snapshot stays completely unfiltered.
    let alice_policy = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), ALICE)
        .expect("alice session")
        .read_policy();
    let mut vis_cache = HashMap::new();
    let mut visible_seqs = BTreeSet::new();
    let mut expected_mem = mem.snapshot.clone();
    // Events 1..=3 were pruned on `mem_backend`; reconstruct from the snapshot
    // (their targets are live `conf-a`/`conf-b`) and evaluate the exact
    // surviving events through `alice_policy.is_event_visible`.
    for ev in &expected_mem.events_before_prune {
        if ev.seq <= expected_mem.events_floor_seq {
            let raw = StoreEvent {
                seq: ev.seq,
                kind: ev.kind.clone(),
                actor: ev.actor.clone(),
                target: ev.target.clone(),
                payload: ev.payload.clone(),
                created_at: 0,
                client_op_id: ev.client_op_id.clone(),
            };
            if alice_policy
                .is_event_visible(mem_backend.as_ref(), &raw, &mut vis_cache)
                .expect("is_event_visible")
            {
                visible_seqs.insert(ev.seq);
            }
        }
    }
    for raw in read_all_events(mem_backend.as_ref()) {
        if alice_policy
            .is_event_visible(mem_backend.as_ref(), &raw, &mut vis_cache)
            .expect("is_event_visible")
        {
            visible_seqs.insert(raw.seq);
        }
    }
    expected_mem
        .events_before_prune
        .retain(|e| visible_seqs.contains(&e.seq));
    expected_mem
        .events_after_prune
        .retain(|e| visible_seqs.contains(&e.seq));
    assert!(
        expected_mem
            .events_before_prune
            .iter()
            .all(|e| e.target != "conf-del-priv"),
        "alice must not see alpha's private conf-del-priv events"
    );

    // HTTP Peer-scoped commits unconditionally stamp provenance & initiating_principal on
    // custom EmitEvent payloads (whereas the raw in-memory conformance backend does not).
    for ev in expected_mem
        .events_before_prune
        .iter_mut()
        .chain(expected_mem.events_after_prune.iter_mut())
        .chain(expected_mem.export.iter_mut().flat_map(|e| e.events.iter_mut()))
    {
        if ev.kind == "conf.ping" {
            if let Some(obj) = ev.payload.as_object_mut() {
                obj.insert("provenance".into(), serde_json::json!("request"));
                obj.insert("initiating_principal".into(), serde_json::json!("human:alice"));
            }
        }
    }
    assert_snapshot_parity(
        "memory(alice-visible)",
        &expected_mem,
        label,
        &http_rep.snapshot,
    )
    .unwrap_or_else(|e| panic!("{label} snapshot parity failed: {e}"));

    let alpha_events = read_all_events(alpha.as_ref());
    assert_eq!(
        alpha_events
            .iter()
            .filter(|e| e.target == "conf-del-priv")
            .count(),
        2,
        "alpha must see its own private conf-del-priv events"
    );
    assert_eq!(
        alpha_events
            .iter()
            .filter(|e| e.target == "conf-del-own")
            .count(),
        0,
        "alpha must not see alice's owner-only conf-del-own events"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_store_backend_memory_conformance_and_snapshot_parity() {
    let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c = Arc::clone(&clock);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    let handle = spawn_server(backend, "/sub", 2 * 1024 * 1024).await;
    let base_url = handle.base_url();
    let clock_for_test = Arc::clone(&clock);

    tokio::task::spawn_blocking(move || {
        verify_http_conformance("http(memory)", &base_url, Some(&clock_for_test));
    })
    .await
    .expect("join conformance");

    handle.shutdown().await.expect("shutdown");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_store_backend_sqlite_conformance_if_available() {
    let Some(store_bin) = find_optional_bin("impromptu-store") else {
        eprintln!("skipping SQLite conformance: impromptu-store binary not found");
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("conf.db");
    let backend: Arc<dyn StoreBackend> = Arc::new(
        RpcStoreBackend::connect_stdio(
            &store_bin,
            &[],
            &[("IMP_STORE_TARGET", "")],
            StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                ..Default::default()
            },
        )
        .expect("connect impromptu-store sqlite"),
    );
    let handle = spawn_server(backend, "", 2 * 1024 * 1024).await;
    let base_url = handle.base_url();

    tokio::task::spawn_blocking(move || {
        verify_http_conformance("http(sqlite)", &base_url, None);
    })
    .await
    .expect("join sqlite conformance");

    handle.shutdown().await.expect("shutdown");
}

struct NoTableRevsBackend(MemoryBackend);

impl StoreBackend for NoTableRevsBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.0.ensure_table(schema)
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.0.commit(preconditions, ops)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.0.read(req)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.0.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.0.subscribe_all()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_store_backend_leases_blobs_ops_renew_and_no_table_revs_cap() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:alice").unwrap();
    let handle = spawn_server(backend, "/api-root", 64).await;
    let base_url = handle.base_url();

    let no_rev_handle =
        spawn_server(Arc::new(NoTableRevsBackend(MemoryBackend::new())), "", 64).await;
    let no_rev_url = no_rev_handle.base_url();

    tokio::task::spawn_blocking(move || {
        let alice = connect_client(&base_url, ALICE_TOKEN);

        // Fenced lease acquire -> renew -> release(complete=true).
        let acq = alice
            .acquire_lease(&LeaseAcquireRequest {
                namespace: "job".into(),
                key: "k1".into(),
                holder_boot_id: "boot-1".into(),
                ttl_ms: Some(10_000),
            })
            .expect("acquire lease");
        assert_eq!(acq.lease.fencing_token, 1);
        assert!(!acq.completed);

        let ren = alice
            .renew_lease(&LeaseRenewRequest {
                namespace: "job".into(),
                key: "k1".into(),
                holder_boot_id: "boot-1".into(),
                fencing_token: acq.lease.fencing_token,
                ttl_ms: Some(15_000),
            })
            .expect("renew lease");
        assert_eq!(ren.lease.fencing_token, 1);
        assert!(ren.version > acq.version);

        let rel = alice
            .release_lease(&LeaseReleaseRequest {
                namespace: "job".into(),
                key: "k1".into(),
                holder_boot_id: "boot-1".into(),
                fencing_token: acq.lease.fencing_token,
                complete: true,
            })
            .expect("release lease");
        assert!(rel.completed);

        // Content-addressed blob put (idempotent) -> head -> get -> missing -> oversized.
        let payload = b"hello store_http blob";
        let m1 = alice
            .put_blob(payload, Some("text/plain"))
            .expect("put blob");
        assert!(m1.created);
        assert_eq!(m1.size_bytes, payload.len() as u64);
        assert_eq!(m1.mime_type, "text/plain");

        let m2 = alice
            .put_blob(payload, Some("text/plain"))
            .expect("put blob repeat");
        assert!(!m2.created);
        assert_eq!(m2.sha256, m1.sha256);

        let head = alice
            .head_blob(&m1.sha256)
            .expect("head blob")
            .expect("blob exists");
        assert_eq!(head.size_bytes, Some(payload.len() as u64));
        assert_eq!(head.mime_type, "text/plain");

        let got = alice
            .get_blob(&m1.sha256)
            .expect("get blob")
            .expect("blob bytes");
        assert_eq!(got, payload);

        let missing = "0".repeat(64);
        assert_eq!(alice.head_blob(&missing).expect("head missing"), None);
        assert_eq!(alice.get_blob(&missing).expect("get missing"), None);
        assert!(matches!(
            alice.put_blob(&[b'x'; 65], None),
            Err(HttpStoreError::PayloadTooLarge(_))
        ));
        assert!(matches!(
            alice.put_blob(b"", None),
            Err(HttpStoreError::Validation(_))
        ));

        // Native op renew delegates to StoreBackend::renew_op and enforces caller/boot binding.
        assert!(matches!(
            alice.renew_op(ALICE, "op-1", "boot-1"),
            Err(CommitError::PreconditionFailed(_))
        ));
        let op_hash = sha256_hex_json(&json!({ "op": "http-renew" }));
        assert_eq!(
            alice.reserve_op(ALICE, "op-1", "boot-1", &op_hash).expect("reserve op-1"),
            OpReserveResult::Reserved
        );
        assert!(matches!(
            alice.renew_op(ALPHA, "op-1", "boot-1"),
            Err(CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            alice.renew_op(ALICE, "op-1", "boot-2"),
            Err(CommitError::IdempotencyConflict(_))
        ));
        let renewed = alice.renew_op(ALICE, "op-1", "boot-1").expect("renew op-1");
        assert_eq!(renewed.status, impromptu_store::OpStatusKind::Pending);

        // Backend without table_revs omits capability and returns Ok(None).
        let no_rev = connect_client(&no_rev_url, ALICE_TOKEN);
        let caps = no_rev.backend_capabilities().expect("no_rev caps");
        assert!(!caps.table_revs);
        assert_eq!(no_rev.table_revs(&["some_tbl".into()]).unwrap(), None);
    })
    .await
    .expect("join roundtrip");

    handle.shutdown().await.expect("shutdown");
    no_rev_handle.shutdown().await.expect("shutdown no_rev");
}
