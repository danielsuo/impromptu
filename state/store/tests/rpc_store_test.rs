//! Parity tests for `RpcStoreBackend` <-> `impromptu-store` (`core::rpc` + `store/watch`).

mod common;

use common::{c_event, c_node, cal, hs, read_events, read_node};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_store::rpc::{
    StoreOpenParams, StoreOpenResult, StoreReadParams, StoreWatchEnded, StoreWatchParams,
    METHOD_STORE_COMMIT, METHOD_STORE_ENSURE_TABLE, METHOD_STORE_OPEN, METHOD_STORE_READ,
    METHOD_STORE_WATCH,
};
use impromptu_store::{
    build_store_registry, store_table, CommitError, CommitOp, CommitResult, Handle, MemoryBackend,
    MemoryStoreServerOpener, OpenedStore, Precondition, RpcStoreBackend, SqliteStoreOpener, Store,
    StoreBackend, StoreCommitParams, StoreEnsureTableParams, StoreEvent, StoreNotification,
    StoreRead, StoreReadResult, StoreRecord, StoreServerOpener, StoreSubscription, TableQuery,
    TableSpec,
};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::BufReader;
use tokio_util::sync::CancellationToken;

struct TestChildGroup {
    child: Box<dyn process_wrap::std::ChildWrapper>,
    #[cfg(unix)]
    pid: u32,
    kill_on_drop: bool,
}

impl TestChildGroup {
    fn spawn(cmd: std::process::Command) -> std::io::Result<Self> {
        let mut wrap = process_wrap::std::CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(process_wrap::std::ProcessGroup::leader());
        let child = wrap.spawn()?;
        #[cfg(unix)]
        let pid = child.id();
        Ok(Self {
            child,
            #[cfg(unix)]
            pid,
            kill_on_drop: true,
        })
    }

    fn kill_group(&mut self) {
        if self.child.kill().is_err() {
            let _ = self.child.try_wait();
        }
        #[cfg(unix)]
        if self.pid > 1 {
            if let Ok(raw) = i32::try_from(self.pid) {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(raw),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
        }
        self.kill_on_drop = false;
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait()
    }
}

impl Drop for TestChildGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

store_table! {
    struct RpcItem {
        table: "rpc_items",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            score: Int,
            active: Bool,
            payload: Json,
            tag: Option<Text>,
        },
        indexes: [
            idx_rpc_score(score),
            unique idx_rpc_tag(tag),
        ],
    }
}

fn find_bin(d: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(d).ok()?.flatten().map(|e| e.path()).find_map(|p| match p.is_dir() {
        true => find_bin(&p, name),
        false => (p.file_name()? == name).then_some(p),
    })
}

fn store_bin_path() -> PathBuf {
    let exe = std::env::current_exe().ok();
    option_env!("CARGO_BIN_EXE_impromptu-store")
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| {
            exe.as_ref()
                .and_then(|e| Some(e.parent()?.join("impromptu-store")))
                .filter(|p| p.exists())
        })
        .or_else(|| {
            exe.as_ref()
                .and_then(|e| Some(e.parent()?.parent()?.join("impromptu-store")))
                .filter(|p| p.exists())
        })
        .or_else(|| {
            std::env::var("TEST_SRCDIR").ok().and_then(|d| find_bin(d.as_ref(), "impromptu-store"))
        })
        .expect("impromptu-store binary")
}

async fn recv_2s(sub: &mut StoreSubscription) -> StoreNotification {
    tokio::time::timeout(Duration::from_secs(2), sub.recv()).await.unwrap().unwrap()
}

fn assert_cas_and_orm_parity(b: Arc<dyn StoreBackend>) {
    use {CommitOp::*, Precondition::*};
    let h = Handle::Agent("w1".into());
    let ee = |exists| EdgeExists { src: "t-1".into(), dst: h.clone(), kind: None, exists };
    let ops = [
        c_node("t-1", "lead", json!({"title": "p4", "tags": ["rust"]})),
        PutEdge { actor: "lead".into(), src: "t-1".into(), dst: h.clone(), kind: None },
        c_event("handoff", "lead", "agent:w1", json!({"task": "t-1"})),
    ];
    let r = b.commit(&[NodeVersion { id: "t-1".into(), expected: 0 }, ee(false)], &ops).unwrap();
    assert!(r.nodes.len() == 1 && r.nodes[0].version == 1 && r.edges.len() == 1);
    let conflict = b.commit(&[ee(false)], &[c_node("t-1", "lead", json!({"b": 1}))]);
    assert!(matches!(conflict, Err(CommitError::PreconditionFailed(_))));
    assert!(read_node(b.as_ref(), "t-1").unwrap().version == 1);

    let store = Store::from_backend(b);
    assert!(store.try_table_get::<RpcItem>("a").unwrap().is_none());
    store.ensure_record_table::<RpcItem>().unwrap();
    let lead = cal("lead");
    let a = RpcItem {
        id: "a".into(),
        score: 10,
        active: true,
        payload: json!({"k": "v"}),
        tag: Some("alpha".into()),
    };
    let put = store.table_put(&lead, &a, Some(0), false).unwrap();
    assert_eq!(put.version, 1);
    let got = store.try_table_get::<RpcItem>("a").unwrap().unwrap();
    assert_eq!(got, a);
    let rows = store.table_query::<RpcItem>(TableQuery::new()).unwrap();
    assert_eq!(rows.len(), 1);
}

async fn assert_pubsub_parity(b: &dyn StoreBackend) {
    let (mut sub_w1, mut sub_all) =
        (b.subscribe(&hs(&["agent:w1", "role:worker", "node:n-watch"])), b.subscribe_all());
    let miss = b.commit(&[], &[c_event("handoff", "lead", "agent:w2", json!({}))]).unwrap();
    assert!(sub_w1.try_recv().is_none() && recv_2s(&mut sub_all).await.head_seq == miss.head_seq);
    let hit = b.commit(&[], &[c_event("handoff", "lead", "role:worker", json!({}))]).unwrap();
    let n = recv_2s(&mut sub_w1).await;
    assert_eq!(n.head_seq, hit.head_seq);
    assert_eq!(n.matched_handles, vec![Handle::Role("worker".into())]);
    let cu = read_events(b, miss.head_seq, Some(20));
    assert_eq!((cu.len(), cu[0].seq), (1, hit.head_seq));
}

#[tokio::test]
async fn rpc_store_in_process_cas_orm_and_current_thread_safe() {
    let backend = Arc::new(
        impromptu_store::connect_in_process_for_test(
            Arc::new(MemoryStoreServerOpener),
            StoreOpenParams { target: "memory".into(), ..Default::default() },
        )
        .unwrap(),
    );
    // Notice #[tokio::test] defaults to flavor = "current_thread": calling sync StoreBackend
    // directly here proves no block_in_place panic or deadlock occurs.
    assert_cas_and_orm_parity(backend.clone());
    assert_pubsub_parity(backend.as_ref()).await;
}

#[tokio::test]
async fn rpc_store_stdio_binary_parity_multistore_and_cross_process_watch() {
    let bin = store_bin_path();
    let dir = tempfile::tempdir().unwrap();
    let db1 = dir.path().join("primary.db");
    let db2 = dir.path().join("mount2.db");

    let reader = Arc::new(
        RpcStoreBackend::connect_stdio(
            &bin,
            &[],
            &[],
            StoreOpenParams { target: db1.to_string_lossy().into_owned(), ..Default::default() },
        )
        .unwrap(),
    );
    assert_eq!(reader.backend_name(), "sqlite");
    assert_eq!(reader.path(), Some(db1.as_path()));
    assert_cas_and_orm_parity(reader.clone());

    // Open a second store_id on the same plugin process (multistore mount pattern).
    let mount2 = Arc::new(
        reader
            .open_another(StoreOpenParams {
                target: db2.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .unwrap(),
    );
    assert_ne!(reader.store_id(), mount2.store_id());
    mount2.ensure_table_spec(&TableSpec::from(&RpcItem::SCHEMA)).unwrap();
    let s2 = Store::from_backend(mount2);
    assert!(s2.table_query::<RpcItem>(TableQuery::new()).unwrap().is_empty());

    // Cross-process SQLite WAL write from a second `impromptu-store` process wakes `reader`
    // via SqliteBackend's WAL wakeup -> `store/watch` chunk -> RpcStoreBackend PublishHub.
    let writer = RpcStoreBackend::connect_stdio(
        &bin,
        &[],
        &[],
        StoreOpenParams { target: db1.to_string_lossy().into_owned(), ..Default::default() },
    )
    .unwrap();
    let mut sub = reader.subscribe(&[Handle::Agent("w9".into())]);
    let res = writer
        .commit(&[], &[c_event("handoff", "lead", "agent:w9", json!({"msg": "hi"}))])
        .unwrap();
    let note = recv_2s(&mut sub).await;
    assert_eq!(note.head_seq, res.head_seq);
    assert_eq!(note.matched_handles, vec![Handle::Agent("w9".into())]);
}

#[tokio::test]
async fn rpc_store_watch_stream_since_seq_filter_and_cancel() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let shutdown = CancellationToken::new();
    let reg =
        build_store_registry("store", Some("0.1.0"), Arc::new(SqliteStoreOpener), shutdown.clone())
            .unwrap();
    let server = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(shutdown)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();

    let opened: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: "memory".into(), ..Default::default() },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let pre_commit: impromptu_store::CommitResult = peer
        .call_typed(
            impromptu_store::rpc::METHOD_STORE_COMMIT,
            &impromptu_store::StoreCommitParams {
                store_id: opened.store_id.clone(),
                preconditions: vec![],
                ops: vec![
                    c_event("handoff", "lead", "agent:other", json!({"n": 1})),
                    c_event("handoff", "lead", "agent:w1", json!({"n": 2})),
                ],
                caller: None,
                delegated_tags: Vec::new(),
                isolated_edge_kinds: Vec::new(),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    let chunks: Arc<Mutex<Vec<StoreEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let chunks_c = chunks.clone();
    let cancel = CancellationToken::new();
    let cancel_c = cancel.clone();
    let store_id = opened.store_id.clone();
    let stream_peer = peer.clone();
    let stream_task = tokio::spawn(async move {
        stream_peer
            .stream_typed::<StoreWatchParams, StoreEvent, StoreWatchEnded, _>(
                METHOD_STORE_WATCH,
                &StoreWatchParams {
                    store_id,
                    handles: Some(hs(&["agent:w1"])),
                    filter: None,
                    since_seq: Some(0),
                    poll_ms: None,
                },
                None,
                Some(cancel_c),
                move |ev| {
                    chunks_c.lock().unwrap().push(ev);
                    Ok(())
                },
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), async {
        while chunks.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    cancel.cancel();
    let err = stream_task.await.unwrap().unwrap_err();
    assert_eq!(err.code, impromptu_core::rpc::RpcErrorCode::Cancelled.code());
    let captured = chunks.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].seq, pre_commit.head_seq);
    assert_eq!(captured[0].target, "agent:w1");
    assert_eq!(captured[0].payload["n"], 2);
    peer.close();
    peer.wait_closed().await;
    let _ = server.await;
}

struct DefaultStoreTestOpener(Arc<MemoryBackend>);

impl StoreServerOpener for DefaultStoreTestOpener {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        let _ = params;
        Ok(OpenedStore {
            backend: self.0.clone(),
            backend_name: "memory".into(),
            path: None,
            shared_hooks: None,
        })
    }

    fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
        Ok(Some((
            "default".into(),
            OpenedStore {
                backend: self.0.clone(),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            },
        )))
    }
}

#[tokio::test]
async fn build_store_registry_with_default_store_works_inside_tokio_runtime() {
    let mem = Arc::new(MemoryBackend::new());
    mem.commit(&[], &[c_node("def-1", "lead", json!({"ok": true}))]).unwrap();

    // Must NOT panic inside #[tokio::test] when default_store() returns Some(...).
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let shutdown = CancellationToken::new();
    let reg = build_store_registry(
        "store",
        Some("0.1.0"),
        Arc::new(DefaultStoreTestOpener(mem)),
        shutdown.clone(),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(shutdown)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();

    let res: StoreReadResult = peer
        .call_typed(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: "default".into(),
                req: StoreRead::Node { id: "def-1".into() },
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    match res {
        StoreReadResult::Node(Some(n)) => assert_eq!(n.id, "def-1"),
        other => panic!("unexpected result: {other:?}"),
    }
    peer.close();
    peer.wait_closed().await;
    let _ = server.await;
}

#[tokio::test]
async fn rpc_store_read_only_rejects_writes_and_allows_reads_and_watch() {
    let bin = store_bin_path();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ro.db");

    let rw = Arc::new(
        RpcStoreBackend::connect_stdio(
            &bin,
            &[],
            &[],
            StoreOpenParams {
                target: db.to_string_lossy().into_owned(),
                read_only: false,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let rw_store = Store::from_backend(rw.clone());
    rw_store.ensure_record_table::<RpcItem>().unwrap();
    let lead = cal("lead");
    let item = RpcItem {
        id: "ro-1".into(),
        score: 7,
        active: true,
        payload: json!({"v": 1}),
        tag: Some("ro".into()),
    };
    rw_store.table_put(&lead, &item, Some(0), false).unwrap();

    // Open same SQLite DB with read_only: true on the same server AND via RpcPeer directly.
    let ro = Arc::new(
        rw.open_another(StoreOpenParams {
            target: db.to_string_lossy().into_owned(),
            read_only: true,
            ..Default::default()
        })
        .unwrap(),
    );
    let ro_store = Store::from_backend(ro.clone());
    assert_eq!(ro_store.try_table_get::<RpcItem>("ro-1").unwrap(), Some(item));

    // Read-only watch still receives events from rw writes.
    let mut sub = ro.subscribe(&[Handle::Agent("w-ro".into())]);
    let hit =
        rw.commit(&[], &[c_event("handoff", "lead", "agent:w-ro", json!({"ok": true}))]).unwrap();
    let note = recv_2s(&mut sub).await;
    assert_eq!(note.head_seq, hit.head_seq);

    // Both ensure_table and commit must fail closed on read_only handle.
    let ensure_err = ro.ensure_table_spec(&TableSpec::from(&RpcItem::SCHEMA)).unwrap_err();
    assert!(ensure_err.contains("read-only"), "unexpected ensure err: {ensure_err}");
    let commit_err = ro.commit(&[], &[c_node("ro-fail", "lead", json!({}))]).unwrap_err();
    assert!(
        matches!(commit_err, CommitError::Backend(ref m) if m.contains("read-only")),
        "unexpected commit err: {commit_err:?}"
    );

    // Also verify raw RPC returns RpcErrorCode::Forbidden (-32001).
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let shutdown = CancellationToken::new();
    let reg = build_store_registry(
        "store",
        Some("0.1.0"),
        Arc::new(MemoryStoreServerOpener),
        shutdown.clone(),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(shutdown)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();
    let opened: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: "memory".into(), read_only: true, ..Default::default() },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let e1 = peer
        .call_typed::<_, serde_json::Value>(
            METHOD_STORE_ENSURE_TABLE,
            &StoreEnsureTableParams {
                store_id: opened.store_id.clone(),
                spec: TableSpec::from(&RpcItem::SCHEMA),
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e1.code, RpcErrorCode::Forbidden.code());
    let e2 = peer
        .call_typed::<_, serde_json::Value>(
            METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: opened.store_id,
                preconditions: vec![],
                ops: vec![c_node("n1", "lead", json!({}))],
                caller: None,
                delegated_tags: Vec::new(),
                isolated_edge_kinds: Vec::new(),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e2.code, RpcErrorCode::Forbidden.code());
    peer.close();
    peer.wait_closed().await;
    let _ = server.await;
}

#[tokio::test]
async fn rpc_store_root_drop_closes_root_store_when_sibling_survives() {
    let mem = Arc::new(MemoryBackend::new());
    let opener = Arc::new(DefaultStoreTestOpener(mem.clone()));
    let root = impromptu_store::connect_in_process_for_test(
        opener,
        StoreOpenParams { target: "memory".into(), ..Default::default() },
    )
    .unwrap();
    let sibling = root
        .open_another(StoreOpenParams { target: "memory".into(), ..Default::default() })
        .unwrap();

    root.commit(&[], &[c_node("root-1", "lead", json!({}))]).unwrap();
    // Drop root while sibling stays alive: DriverCmd::Close must close root's store_id cleanly,
    // while sibling continues working without interruption.
    drop(root);

    let got = read_node(&sibling, "root-1").unwrap();
    assert_eq!(got.id, "root-1");
    sibling.commit(&[], &[c_node("sib-1", "lead", json!({}))]).unwrap();
    assert!(read_node(&sibling, "sib-1").is_some());
}

#[tokio::test]
async fn rpc_store_opener_multiplexes_sqlite_and_routes_config_backends() {
    use impromptu_store::{
        CoreStoreSection, RpcStoreOpener, StoreBackendKind, StoreConfig, StoreOpener,
        StorePluginSection, StoreTarget,
    };

    let dir = tempfile::tempdir().unwrap();
    let db1 = dir.path().join("db1.db");
    let db2 = dir.path().join("db2.db");
    let opener = RpcStoreOpener::default().with_store_bin(store_bin_path());

    // Open two distinct SQLite DBs through the same RpcStoreOpener (multiplexed via open_another).
    let s1 = opener.open(&StoreTarget::Sqlite(db1.clone())).unwrap();
    let s2 = opener.open(&StoreTarget::Sqlite(db2.clone())).unwrap();
    let caller = cal("lead");
    s1.commit(&[], &[c_node("n-db1", &caller.principal, json!({"db": 1}))]).unwrap();
    s2.commit(&[], &[c_node("n-db2", &caller.principal, json!({"db": 2}))]).unwrap();
    assert!(s1.node_get("n-db1").unwrap().is_some());
    assert!(s1.node_get("n-db2").unwrap().is_none());
    assert!(s2.node_get("n-db2").unwrap().is_some());
    assert!(s2.node_get("n-db1").unwrap().is_none());

    // Memory target resolves in-process without spawning any child.
    let mem = opener.open(&StoreTarget::Memory).unwrap();
    mem.commit(&[], &[c_node("n-mem", &caller.principal, json!({}))]).unwrap();
    assert!(mem.node_get("n-mem").unwrap().is_some());

    // [store] config backend switching: sqlite / store vs external plugin vs memory.
    let mut plugins = std::collections::BTreeMap::new();
    plugins.insert(
        "remote".into(),
        serde_json::to_value(StorePluginSection {
            database: Some("/projects/p/instances/i/databases/d".into()),
            scope: Some("prod".into()),
            poll_ms: Some(150),
            ..Default::default()
        })
        .unwrap(),
    );
    let remote_cfg =
        StoreConfig { backend: Some("remote_store".into()), plugins, ..Default::default() };
    assert_eq!(
        remote_cfg.resolve_backend().unwrap(),
        StoreBackendKind::Plugin("remote_store".into())
    );
    let resolved_rem = remote_cfg.resolve_primary_target(None).unwrap();
    assert_eq!(resolved_rem.kind, StoreBackendKind::Plugin("remote_store".into()));
    assert_eq!(
        resolved_rem.target.as_deref(),
        Some("remote:///projects/p/instances/i/databases/d")
    );
    let atts = remote_cfg.effective_attachments().unwrap();
    assert_eq!(atts.len(), 1);
    assert_eq!(atts[0].path.as_deref(), Some("remote:///projects/p/instances/i/databases/d"));

    // Conflicting `backend = "sqlite"` + remote URI must fail closed.
    let bad_cfg = CoreStoreSection {
        backend: Some("sqlite".into()),
        path: Some("remote:///projects/p/instances/i/databases/d".into()),
        ..Default::default()
    };
    assert!(bad_cfg.resolve_primary_target(None).is_err());

    // Explicit `remote://...` target without a reachable plugin binary errors cleanly with context.
    let rem_opener = RpcStoreOpener::from_core_config(remote_cfg.to_core_config())
        .with_plugin_bin("remote", dir.path().join("missing-remote-bin"));
    let err = rem_opener
        .open(&StoreTarget::parse("remote:///projects/p/instances/i/databases/d").unwrap())
        .unwrap_err();
    assert!(
        err.contains("missing-remote-bin") || err.contains("store plugin"),
        "unexpected: {err}"
    );

    // Helper: write a POSIX `/bin/sh` proxy wrapper around `impromptu-store` that logs `store/open`
    // requests and rewrites remote URIs to a backing SQLite store DB (Forge-safe, zero python3).
    let real_store_bin = store_bin_path();
    let write_shim = |name: &str,
                      receipt: &std::path::Path,
                      backing_db: &std::path::Path|
     -> std::path::PathBuf {
        let p = dir.path().join(name);
        let sh = format!(
            "#!/bin/sh\n\
            while IFS= read -r line; do\n\
              case \"$line\" in\n\
                *'\"store/open\"'*)\n\
                  printf '%s\\n' \"$line\" > \"{rec}\"\n\
                  line=$(printf '%s\\n' \"$line\" | sed 's|\"remote:///projects/p/instances/i/databases/d\"|\"{db}\"|g; s|\"beta:///sec/db\"|\"{db}\"|g')\n\
                  ;;\n\
              esac\n\
              printf '%s\\n' \"$line\"\n\
            done | exec \"{real}\"\n",
            rec = receipt.display(),
            db = backing_db.display(),
            real = real_store_bin.display(),
        );
        std::fs::write(&p, sh).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    };

    // P1 #1 regression: `open_store_target(..., None)` preserves `[store.<plugin>].scope`, `poll_ms`,
    // and `[plugins]` `cmd` via `IMP_CONFIG_PATH`.
    let p_dir = dir.path().join("remote-plugin");
    std::fs::create_dir_all(&p_dir).unwrap();
    let rec1 = dir.path().join("open_receipt_1.json");
    let shim1 = write_shim("remote", &rec1, &dir.path().join("remote_backing.db"));
    std::fs::write(
        p_dir.join("plugin.toml"),
        format!(
            "name = \"remote\"\nversion = \"0.1.0\"\nprotocol_version = 1\nrpc_version = 1\ncmd = [\"{}\"]\n",
            shim1.display()
        ),
    )
    .unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[store]\nbackend = \"remote\"\n[store.remote]\ndatabase = \"/projects/p/instances/i/databases/d\"\nscope = \"board-42\"\npoll_ms = 250\n[plugins]\npaths = [\"{}\"]\n",
            p_dir.display()
        ),
    )
    .unwrap();
    {
        let prev = std::env::var_os("IMP_CONFIG_PATH");
        std::env::set_var("IMP_CONFIG_PATH", &cfg_p);
        let st = impromptu_store::open_store_target(
            "remote:///projects/p/instances/i/databases/d",
            None,
        )
        .unwrap();
        st.commit(&[], &[c_node("n-rem", &caller.principal, json!({}))]).unwrap();
        assert!(st.node_get("n-rem").unwrap().is_some());
        drop(st);
        match prev {
            Some(v) => std::env::set_var("IMP_CONFIG_PATH", v),
            None => std::env::remove_var("IMP_CONFIG_PATH"),
        }
    }
    let req1: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&rec1).unwrap()).unwrap();
    let opened = &req1["params"];
    assert_eq!(opened["target"], "remote:///projects/p/instances/i/databases/d");
    assert_eq!(opened["scope"], "board-42");
    assert_eq!(opened["poll_ms"], 250);

    // P1 #2 regression: secondary URI with scheme `beta://` routes to `beta` even when
    // primary `[store].backend = "alpha_store"`.
    let rec2 = dir.path().join("open_receipt_2.json");
    let shim_beta = write_shim("beta", &rec2, &dir.path().join("beta_backing.db"));
    let mut alpha_plugins = std::collections::BTreeMap::new();
    alpha_plugins.insert(
        "alpha".into(),
        serde_json::to_value(StorePluginSection {
            database: Some("/a/db".into()),
            scope: Some("alpha-scope".into()),
            ..Default::default()
        })
        .unwrap(),
    );
    let alpha_cfg = CoreStoreSection {
        backend: Some("alpha_store".into()),
        plugins: alpha_plugins,
        ..Default::default()
    };
    let multi_opener = RpcStoreOpener::from_core_config(alpha_cfg)
        .with_plugin_bin("alpha_store", dir.path().join("missing-alpha-bin"))
        .with_plugin_bin("beta", shim_beta);
    let beta_st = multi_opener.open(&StoreTarget::parse("beta:///sec/db").unwrap()).unwrap();
    beta_st.commit(&[], &[c_node("n-beta", &caller.principal, json!({}))]).unwrap();
    assert!(beta_st.node_get("n-beta").unwrap().is_some());
    drop(beta_st);
    let req2: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&rec2).unwrap()).unwrap();
    let opened2 = &req2["params"];
    assert_eq!(opened2["target"], "beta:///sec/db");
}

#[cfg(target_os = "linux")]
fn proc_status_field(pid: i32, key: &str) -> Option<String> {
    let raw = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    raw.lines().find_map(|l| l.strip_prefix(key).map(|rest| rest.trim().to_string()))
}

#[cfg(target_os = "linux")]
fn find_child_store_pid(parent_pid: i32) -> Option<i32> {
    let parent_s = parent_pid.to_string();
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if proc_status_field(pid, "PPid:").as_deref() == Some(parent_s.as_str()) {
            let cmd = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            if String::from_utf8_lossy(&cmd).contains("impromptu-store") {
                return Some(pid);
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
struct PidCleanupGuard {
    helper: Option<std::process::Child>,
    store_pid: Option<i32>,
}

#[cfg(target_os = "linux")]
impl Drop for PidCleanupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.store_pid {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        if let Some(ref mut ch) = self.helper {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn impromptu_store_exits_on_parent_sigkill_and_bounds_threads() {
    use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    use std::time::Instant;

    if let (Some(db), Some(ready)) =
        (std::env::var_os("IMP_ORPHAN_TEST_DB"), std::env::var_os("IMP_ORPHAN_TEST_READY"))
    {
        let _store = RpcStoreOpener::default()
            .with_store_bin(store_bin_path())
            .open(&StoreTarget::Sqlite(PathBuf::from(db)))
            .expect("open store");
        fs::write(&ready, b"ready\n").expect("write ready");
        std::thread::sleep(Duration::from_secs(60));
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("orphan.db");
    let ready = dir.path().join("ready");
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "impromptu_store_exits_on_parent_sigkill_and_bounds_threads",
            "--nocapture",
        ])
        .env("IMP_ORPHAN_TEST_DB", &db)
        .env("IMP_ORPHAN_TEST_READY", &ready)
        .spawn()
        .expect("spawn helper");
    let helper_pid = child.id() as i32;
    let mut guard = PidCleanupGuard { helper: Some(child), store_pid: None };

    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "helper did not become ready within 5s");
        std::thread::sleep(Duration::from_millis(20));
    }

    let store_pid = find_child_store_pid(helper_pid).expect("impromptu-store child pid");
    guard.store_pid = Some(store_pid);

    let threads: usize = proc_status_field(store_pid, "Threads:")
        .expect("Threads in /proc/<pid>/status")
        .parse()
        .expect("parse thread count");
    assert!(
        threads <= 8,
        "impromptu-store thread explosion regression: expected <= 8 threads, got {threads}"
    );

    // Simulate parent dying via SIGKILL (so Drop/DriverHandle::shutdown never runs).
    if let Some(mut ch) = guard.helper.take() {
        let _ = kill(Pid::from_raw(helper_pid), Signal::SIGKILL);
        let _ = ch.wait();
    }

    let exit_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if kill(Pid::from_raw(store_pid), None).is_err() {
            guard.store_pid = None;
            break;
        }
        assert!(
            Instant::now() < exit_deadline,
            "impromptu-store pid={store_pid} stayed alive as PPID=1 orphan > 2s after parent SIGKILL"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn impromptu_store_exits_on_stdin_eof_without_pdeathsig_and_bounds_blocking_threads() {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("eof_watch.db");
    let child = Command::new(store_bin_path())
        .env("IMP_DIE_WITH_PARENT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn impromptu-store");
    let store_pid = child.id() as i32;
    let mut guard = PidCleanupGuard { helper: Some(child), store_pid: Some(store_pid) };

    let mut stdin = guard.helper.as_mut().unwrap().stdin.take().unwrap();
    let stdout = guard.helper.as_mut().unwrap().stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let send_line = |w: &mut std::process::ChildStdin, val: serde_json::Value| {
        writeln!(w, "{val}").unwrap();
        w.flush().unwrap();
    };
    let read_line = |r: &mut BufReader<std::process::ChildStdout>| -> serde_json::Value {
        let mut s = String::new();
        r.read_line(&mut s).unwrap();
        serde_json::from_str(s.trim()).expect("valid JSON-RPC line")
    };

    send_line(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "store/open",
            "params": { "target": db.to_string_lossy() }
        }),
    );
    let open_resp = read_line(&mut reader);
    let store_id = open_resp["result"]["store_id"].as_str().unwrap().to_string();

    // Start long-lived `store/watch` stream, then issue a concurrent burst of 24 `store/read` calls
    // to verify Tokio's blocking pool stays bounded (< 16 total threads) and EOF cancels `store/watch`.
    send_line(
        &mut stdin,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "store/watch",
            "params": { "store_id": store_id, "since_seq": 0 }
        }),
    );
    for id in 10..34 {
        send_line(
            &mut stdin,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "store/read",
                "params": { "store_id": store_id, "req": "HeadSeq" }
            }),
        );
    }
    let mut replies = 0;
    while replies < 24 {
        let resp = read_line(&mut reader);
        if resp["id"].as_u64().is_some_and(|n| (10..34).contains(&n)) {
            assert!(resp.get("error").is_none(), "unexpected read error: {resp}");
            replies += 1;
        }
    }

    let threads: usize = proc_status_field(store_pid, "Threads:")
        .expect("Threads in /proc/<pid>/status")
        .parse()
        .expect("parse thread count");
    assert!(
        threads < 16,
        "impromptu-store blocking pool regression: expected < 16 threads after 24 concurrent RPCs, got {threads}"
    );

    // Drop stdin (EOF) while `store/watch` is active and `IMP_DIE_WITH_PARENT=0`.
    drop(stdin);
    let exit_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(Some(status)) = guard.helper.as_mut().unwrap().try_wait() {
            assert!(status.success(), "impromptu-store failed on EOF: {status}");
            guard.helper = None;
            guard.store_pid = None;
            break;
        }
        assert!(
            Instant::now() < exit_deadline,
            "impromptu-store pid={store_pid} hung > 2s after stdin EOF with active store/watch"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(kill(Pid::from_raw(store_pid), None).is_err());
}

#[tokio::test]
async fn shared_store_server_unix_socket_multiplexes_clients_without_spawning_duplicates() {
    use impromptu_store::{
        resolve_shared_store_socket_path, RpcStoreOpener, SharedStoreServer, StoreOpener,
        StoreTarget,
    };
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    use std::os::unix::fs::PermissionsExt;

    let bin = store_bin_path();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shared.db");
    let sock = resolve_shared_store_socket_path(&db);

    let server = SharedStoreServer::spawn(Some(&bin), None, &sock).unwrap();
    let server_pid = server.pid().expect("shared store pid") as i32;
    assert!(kill(Pid::from_raw(server_pid), None).is_ok());
    let mode = fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "shared store socket must be owner-only");

    // Bogus `store_bin` proves none of the 3 clients spawn a stdio `impromptu-store` child.
    let bogus = dir.path().join("missing-impromptu-store");
    let opener1 = RpcStoreOpener::default().with_store_bin(&bogus).with_store_socket(&sock);
    let opener2 = RpcStoreOpener::default().with_store_bin(&bogus).with_store_socket(&sock);
    let opener3 = RpcStoreOpener::default().with_store_bin(&bogus).with_store_socket(&sock);

    let c1 = opener1.open(&StoreTarget::Sqlite(db.clone())).unwrap();
    let c2 = opener2.open(&StoreTarget::Sqlite(db.clone())).unwrap();
    let c3 = opener3.open(&StoreTarget::Sqlite(db.clone())).unwrap();

    let mut sub2 = c2.subscribe(&hs(&["role:worker"])).unwrap();
    let mut sub3 = c3.subscribe(&hs(&["role:worker"])).unwrap();
    let hit =
        c1.commit(&[], &[c_event("handoff", "lead", "role:worker", json!({"t": 1}))]).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), sub2.recv()).await.unwrap().unwrap().head_seq,
        hit.head_seq
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), sub3.recv()).await.unwrap().unwrap().head_seq,
        hit.head_seq
    );

    // Dropping one client (`plugin/shutdown`) must not tear down the shared server for c1/c3.
    drop(c2);
    drop(opener2);
    let hit2 = c3.commit(&[], &[c_event("handoff", "c3", "role:worker", json!({"t": 2}))]).unwrap();
    assert!(hit2.head_seq > hit.head_seq);
    assert_eq!(c1.head_seq().unwrap(), hit2.head_seq);

    drop(c1);
    drop(c3);
    drop(server);
    let dl = std::time::Instant::now() + Duration::from_secs(2);
    while kill(Pid::from_raw(server_pid), None).is_ok() && std::time::Instant::now() < dl {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(kill(Pid::from_raw(server_pid), None).is_err(), "shared store server still alive");
    assert!(!sock.exists(), "shared store socket should be unlinked on drop");
}

#[cfg(unix)]
#[tokio::test]
async fn shared_store_opener_preserves_backend_name_reaps_conns_and_cleans_failed_spawn() {
    use impromptu_store::{
        resolve_shared_store_socket_path, MemoryStoreServerOpener, OpenedStore, RpcStoreOpener,
        SharedStoreOpener, SharedStoreServer, StoreOpenParams, StoreOpener, StoreServerOpener,
        StoreTarget,
    };
    use std::os::unix::fs::PermissionsExt;

    struct CustomNamedOpener(MemoryStoreServerOpener);
    impl StoreServerOpener for CustomNamedOpener {
        fn open(
            &self,
            params: &StoreOpenParams,
        ) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
            let mut mem_params = params.clone();
            mem_params.target = "memory".into();
            let mut opened = self.0.open(&mem_params)?;
            opened.backend_name = "custom-backend".into();
            Ok(opened)
        }
    }

    let opener = SharedStoreOpener::new(CustomNamedOpener(MemoryStoreServerOpener));
    let dir = tempfile::tempdir().unwrap();
    let p1 = dir.path().join("a.db");
    let p2 = dir.path().join("b.db");
    let o1 = opener
        .open(&StoreOpenParams { target: p1.to_string_lossy().into(), ..Default::default() })
        .unwrap();
    let o1_hit = opener
        .open(&StoreOpenParams { target: p1.to_string_lossy().into(), ..Default::default() })
        .unwrap();
    assert_eq!(o1.backend_name, "custom-backend");
    assert_eq!(o1_hit.backend_name, "custom-backend");
    assert!(Arc::ptr_eq(&o1.backend, &o1_hit.backend));
    drop(o1);
    drop(o1_hit);
    // Opening a second path prunes the dropped weak entry for p1 without leaking cache keys.
    let _o2 = opener
        .open(&StoreOpenParams { target: p2.to_string_lossy().into(), ..Default::default() })
        .unwrap();

    // Multiple short-lived sequential clients against SharedStoreServer must reap cleanly.
    let bin = store_bin_path();
    let db = dir.path().join("reap.db");
    let sock = resolve_shared_store_socket_path(&db);
    let server = SharedStoreServer::spawn(Some(&bin), None, &sock).unwrap();
    for i in 0..8 {
        let cli = RpcStoreOpener::default()
            .with_store_bin(dir.path().join("missing-bin"))
            .with_store_socket(&sock)
            .open(&StoreTarget::Sqlite(db.clone()))
            .unwrap();
        cli.commit(&[], &[c_event("ping", "c", "t", json!({"i": i}))]).unwrap();
    }
    // In-process callers without IMP_STORE_SOCKET or explicit .with_store_socket(...) must also
    // route through the active SharedStoreServer instead of spawning a second impromptu-store.
    let implicit_cli = RpcStoreOpener::default()
        .with_store_bin(dir.path().join("missing-bin"))
        .open(&StoreTarget::Sqlite(db.clone()))
        .unwrap();
    assert!(implicit_cli.head_seq().unwrap() >= 8);
    drop(implicit_cli);
    drop(server);
    assert!(!sock.exists());

    // Early-exit store binary that touches the socket path and exits must have socket cleaned up.
    let bad_sock = dir.path().join("bad.sock");
    let bad_bin = dir.path().join("bad-store.sh");
    fs::write(&bad_bin, format!("#!/bin/sh\ntouch '{}'\nexit 2\n", bad_sock.display())).unwrap();
    fs::set_permissions(&bad_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let err = SharedStoreServer::spawn(Some(&bad_bin), None, &bad_sock).err().unwrap();
    assert!(err.contains("exited before listening"), "unexpected err: {err}");
    assert!(!bad_sock.exists(), "failed SharedStoreServer::spawn left stale socket behind");
}

#[cfg(unix)]
#[tokio::test]
async fn store_watcher_emits_shutdown_and_exits_when_shared_store_server_closes() {
    use impromptu_core::EventQueue;
    use impromptu_store::{
        resolve_shared_store_socket_path, Caller, RpcStoreOpener, SharedStoreServer, StoreOpener,
        StoreTarget, StoreWatchFilter, StoreWatcher, StoreWatcherConfig,
    };
    use tokio_util::sync::CancellationToken;

    let bin = store_bin_path();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("disconnect_watch.db");
    let sock = resolve_shared_store_socket_path(&db);

    let server = SharedStoreServer::spawn(Some(&bin), None, &sock).unwrap();
    let cli = RpcStoreOpener::default()
        .with_store_bin(dir.path().join("missing-bin"))
        .with_store_socket(&sock)
        .open(&StoreTarget::Sqlite(db.clone()))
        .unwrap();

    let mut watcher = StoreWatcher::new(
        cli,
        StoreWatcherConfig {
            caller: Caller::new("worker1"),
            filter: StoreWatchFilter {
                targets: vec!["agent:worker1".into(), "role:worker".into()],
                ..Default::default()
            },
            since_seq: Some(0),
            ..Default::default()
        },
    );
    watcher.heartbeat_interval = Duration::from_millis(25);

    let eq = EventQueue::default();
    let stop = CancellationToken::new();
    let watcher_handle = tokio::spawn(watcher.run(eq.clone(), stop.clone()));

    // Let watcher enter its idle select loop cleanly, then kill SharedStoreServer.
    tokio::time::sleep(Duration::from_millis(60)).await;
    drop(server);

    // Wait past the ~20.2s shared-store reconnect window before asserting disconnect shutdown.
    tokio::time::timeout(Duration::from_secs(26), watcher_handle)
        .await
        .expect("StoreWatcher::run must exit cleanly when shared store server closes")
        .unwrap();

    let ev = eq.try_pop().expect("StoreWatcher must emit shutdown event on store disconnect");
    assert_eq!(ev.kind, "shutdown");
    assert_eq!(ev.priority, 1);
    assert_eq!(ev.payload["reason"], "store_disconnected");

    // Verify PublishHub::close prevents subsequent subscribe() calls from hanging.
    let hub = impromptu_store::PublishHub::default();
    let mut sub_before = hub.subscribe(&[], true);
    hub.close();
    assert!(sub_before.recv().await.is_none());
    let mut sub_after = hub.subscribe(&[], true);
    assert!(sub_after.recv().await.is_none());
}

#[cfg(unix)]
struct SocketPidReaper(PathBuf);

#[cfg(unix)]
impl Drop for SocketPidReaper {
    fn drop(&mut self) {
        let pid_path = impromptu_store::resolve_shared_store_pid_path(&self.0);
        let lock_path = impromptu_store::resolve_shared_store_lock_path(&self.0);
        if let Some(pid) =
            std::fs::read_to_string(&pid_path).ok().and_then(|s| s.trim().parse::<i32>().ok())
        {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGTERM,
            );
            let dl = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < dl && Path::new(&format!("/proc/{pid}")).exists() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(&pid_path);
        let _ = std::fs::remove_file(&lock_path);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ensure_store_daemon_reuses_live_peer_survives_and_auto_discovers_without_env() {
    use impromptu_store::{
        ensure_store_daemon, resolve_shared_store_socket_path, RpcStoreOpener, StoreOpener,
        StoreTarget,
    };

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("detached_peer.db");
    let sock = resolve_shared_store_socket_path(&db);
    let _reaper = SocketPidReaper(sock.clone());
    let bin = store_bin_path();

    let ep1 = ensure_store_daemon(Some(&bin), None, &sock).expect("first ensure_store_daemon");
    assert!(ep1.spawned);
    let pid1 = ep1.pid.expect("daemon pid");

    let ep2 = ensure_store_daemon(Some(&bin), None, &sock).expect("second ensure_store_daemon");
    assert!(!ep2.spawned);
    assert_eq!(ep2.pid, Some(pid1));

    // Independent client without IMP_STORE_SOCKET (and bogus stdio bin) discovers live daemon via socket probe.
    let bogus = dir.path().join("missing-impromptu-store");
    let s1 = RpcStoreOpener::default()
        .with_store_bin(&bogus)
        .open(&StoreTarget::Sqlite(db.clone()))
        .expect("auto-discover shared socket");
    s1.commit(&[], &[c_event("peer", "p1", "role:lead", json!({"n": 1}))]).unwrap();
    let s2 = RpcStoreOpener::default()
        .with_store_bin(&bogus)
        .open(&StoreTarget::Sqlite(db))
        .expect("second client auto-discover");
    assert_eq!(s2.head_seq().unwrap(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn unix_rpc_store_client_reconnects_and_resumes_watch_after_daemon_restart() {
    use impromptu_store::{
        ensure_store_daemon, resolve_shared_store_pid_path, resolve_shared_store_socket_path,
        RpcStoreBackend, StoreOpenParams,
    };

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("reconnect.db");
    let sock = resolve_shared_store_socket_path(&db);
    let _reaper = SocketPidReaper(sock.clone());
    let bin = store_bin_path();

    let ep1 = ensure_store_daemon(Some(&bin), None, &sock).expect("start initial daemon");
    let pid1 = ep1.pid.expect("pid1");

    let backend = Arc::new(
        RpcStoreBackend::connect_unix(
            &sock,
            StoreOpenParams {
                target: db.to_string_lossy().into_owned(),
                poll_ms: Some(25),
                ..Default::default()
            },
        )
        .expect("connect_unix"),
    );
    let store = Store::from_backend(backend);
    let mut sub = store.subscribe_all().expect("subscribe_all");
    store.commit(&[], &[c_event("pre", "a", "role:lead", json!({"v": 1}))]).unwrap();
    let ev1 = tokio::time::timeout(Duration::from_secs(2), sub.recv()).await.unwrap().unwrap();
    assert_eq!(ev1.head_seq, 1);

    // Kill first daemon and immediately launch a replacement daemon on the same socket.
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(pid1).unwrap()),
        nix::sys::signal::Signal::SIGTERM,
    );
    let dl = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < dl && Path::new(&format!("/proc/{pid1}")).exists() {
        std::thread::sleep(Duration::from_millis(15));
    }
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_file(resolve_shared_store_pid_path(&sock));
    let ep2 = ensure_store_daemon(Some(&bin), None, &sock).expect("start replacement daemon");
    assert_ne!(ep2.pid, Some(pid1));

    // Existing Store + StoreSubscription survive the restart via driver auto-reconnect.
    store
        .commit(&[], &[c_event("post", "b", "role:lead", json!({"v": 2}))])
        .expect("commit after daemon restart");
    let ev2 = tokio::time::timeout(Duration::from_secs(3), sub.recv())
        .await
        .expect("watcher receives post-restart event")
        .expect("subscription stays open across reconnect");
    assert_eq!(ev2.head_seq, 2);

    // Second restart: trigger `call_store_with_reconnect` immediately (before `wait_closed` settles)
    // to prove cancelling the old watch task never closes PublishHub across reconnect.
    let pid2 = ep2.pid.expect("pid2");
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(pid2).unwrap()),
        nix::sys::signal::Signal::SIGTERM,
    );
    while Path::new(&format!("/proc/{pid2}")).exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = std::fs::remove_file(&sock);
    let _ = std::fs::remove_file(resolve_shared_store_pid_path(&sock));
    let _ep3 = ensure_store_daemon(Some(&bin), None, &sock).expect("start third daemon");
    store
        .commit(&[], &[c_event("post2", "c", "role:lead", json!({"v": 3}))])
        .expect("commit immediately after second daemon restart");
    let ev3 = tokio::time::timeout(Duration::from_secs(3), sub.recv())
        .await
        .expect("watcher still receives event after call-triggered reconnect")
        .expect("PublishHub must stay open across reconnect");
    assert_eq!(ev3.head_seq, 3);
}

#[cfg(unix)]
#[tokio::test]
async fn ensure_store_daemon_preserves_token_and_principal_auth_across_graceful_restart() {
    use impromptu_store::{
        ensure_store_daemon, mint_principal_token_for_socket, read_admin_token_env,
        read_admin_token_file, resolve_shared_store_socket_path, socket_admin_token_path, Caller,
        RpcStoreBackend, StoreOpenParams,
    };
    use std::os::unix::fs::PermissionsExt;

    assert!(
        read_admin_token_env().is_none(),
        "test expects IMP_STORE_ADMIN_TOKEN unset so <sock>.token sidecar is exercised"
    );

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("tok_persist.db");
    let sock = resolve_shared_store_socket_path(&db);
    let tok_path = socket_admin_token_path(&sock);
    let _reaper = SocketPidReaper(sock.clone());
    let bin = store_bin_path();

    let ep1 = ensure_store_daemon(Some(&bin), None, &sock).expect("start initial daemon");
    let pid1 = ep1.pid.expect("pid1");
    let mode = std::fs::metadata(&tok_path).expect("token sidecar created").permissions().mode()
        & 0o777;
    assert_eq!(mode, 0o600, "token sidecar must be 0600, got {mode:o}");
    let secret1 = read_admin_token_file(&tok_path).expect("valid 32-byte secret");

    // Simulate a detached pool child holding only a fixed principal-scoped `IMP_STORE_AUTH_TOKEN`
    // (never re-reading `<sock>.token` on reconnect).
    let w_tok = mint_principal_token_for_socket(Some(&sock), None, "agent:worker-1")
        .expect("mint principal token");
    let open_params = StoreOpenParams {
        target: db.to_string_lossy().into_owned(),
        poll_ms: Some(25),
        ..Default::default()
    };
    let w_store = Store::from_backend(Arc::new(
        RpcStoreBackend::connect_unix_with_token(&sock, Some(w_tok), open_params)
            .expect("connect with principal token"),
    ));
    let caller = Caller::new("agent:worker-1");
    w_store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("w1-pre".into()),
                tags: vec!["task".into()],
                owner: "agent:worker-1".into(),
                body: json!({"phase": "before"}),
            }],
        )
        .expect("pre-restart principal write");

    // Gracefully stop the first daemon via SIGTERM so `SocketCleanup::drop` executes.
    let nix_pid1 = nix::unistd::Pid::from_raw(i32::try_from(pid1).unwrap());
    let _ = nix::sys::signal::kill(nix_pid1, nix::sys::signal::Signal::SIGTERM);
    let dl = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < dl && nix::sys::signal::kill(nix_pid1, None).is_ok() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(nix::sys::signal::kill(nix_pid1, None).is_err(), "daemon 1 must exit on SIGTERM");
    assert!(
        tok_path.exists(),
        "graceful daemon shutdown must preserve ensure_store_daemon's <sock>.token sidecar"
    );
    assert_eq!(read_admin_token_file(&tok_path), Some(secret1), "HMAC secret must not change");

    // Respawn on the same socket: secret stays identical and the existing principal-scoped client
    // reconnects and writes cleanly with its original token.
    let ep2 = ensure_store_daemon(Some(&bin), None, &sock).expect("start replacement daemon");
    assert_ne!(ep2.pid, Some(pid1));
    assert_eq!(read_admin_token_file(&tok_path), Some(secret1), "respawn must reuse secret");

    w_store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("w1-post".into()),
                tags: vec!["task".into(), "status:in_review".into()],
                owner: "agent:worker-1".into(),
                body: json!({"phase": "after"}),
            }],
        )
        .expect("post-restart write with original principal-scoped token must succeed");
    assert_eq!(w_store.node_get("w1-post").unwrap().unwrap().body["phase"], json!("after"));
}

#[tokio::test]
async fn hello_reply_advertises_store_methods_and_memory_noop_targets_work() {
    use impromptu_core::plugin::{
        validate_core_hello_methods, validate_hello_surface_methods, HelloParams, HelloReply,
        METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
    };
    use impromptu_store::rpc::{
        METHOD_STORE_CLOSE, METHOD_STORE_COMMIT, METHOD_STORE_ENSURE_TABLE,
        METHOD_STORE_FILE_ACTION, METHOD_STORE_OPEN, METHOD_STORE_READ,
        METHOD_STORE_SIMULATE_SCRATCH, METHOD_STORE_TABLE_REVS, METHOD_STORE_TRY_READ_TABLE,
        METHOD_STORE_WATCH,
        RPC_VERSION,
    };
    use impromptu_store::{open_store_target, StoreOpenParams, StoreOpenResult};
    use std::collections::HashSet;

    // 1. In-process `memory` and `noop` targets resolve without spawning `impromptu-store` or creating files.
    let cwd = std::env::current_dir().unwrap();
    let noop_store = open_store_target("noop", None).expect("open noop");
    let put = noop_store.commit(&[], &[c_node("n1", "human:owner", json!({"x": 1}))]).unwrap();
    assert_eq!(put.head_seq, 0);
    assert!(noop_store.node_get("n1").unwrap().is_none());
    assert!(!cwd.join("noop").exists(), "noop target must not create ./noop file");
    let noop_uri = open_store_target("noop://", None).expect("open noop://");
    assert!(noop_uri.node_get("n1").unwrap().is_none());
    let mem_uri = open_store_target("memory://", None).expect("open memory://");
    mem_uri.commit(&[], &[c_node("m1", "human:owner", json!({"ok": true}))]).unwrap();
    assert!(mem_uri.node_get("m1").unwrap().is_some());

    // 2. `build_store_registry` HelloReply.methods advertises all 7 `store/*` methods and `MemoryStoreServerOpener` supports `noop`.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let shutdown = CancellationToken::new();
    let reg = build_store_registry(
        "store",
        Some("0.1.0"),
        Arc::new(MemoryStoreServerOpener),
        shutdown.clone(),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(shutdown)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "test".into(),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let names: HashSet<&str> = hello.methods.iter().map(|m| m.method.as_str()).collect();
    for expected in [
        METHOD_STORE_OPEN,
        METHOD_STORE_CLOSE,
        METHOD_STORE_ENSURE_TABLE,
        METHOD_STORE_READ,
        METHOD_STORE_TRY_READ_TABLE,
        METHOD_STORE_TABLE_REVS,
        METHOD_STORE_COMMIT,
        METHOD_STORE_SIMULATE_SCRATCH,
        METHOD_STORE_FILE_ACTION,
        METHOD_STORE_WATCH,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
    ] {
        assert!(names.contains(expected), "HelloReply.methods missing {expected}: {names:?}");
    }
    assert_eq!(hello.tools.len(), 15);
    validate_core_hello_methods("store", &hello.methods).expect("HelloReply.methods valid");
    validate_hello_surface_methods("store", true, false, false, false, &hello.methods)
        .expect("HelloReply surface methods valid");
    let opened_noop: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: "noop".into(), ..Default::default() },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(opened_noop.backend, "noop");

    drop(peer);
    server.abort();
}

#[cfg(unix)]
#[test]
fn rpc_store_opener_discovers_contracts_store_plugin_and_validates_hello_methods() {
    use impromptu_store::open_store_target;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join("custom_store_plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();

    // Mock store server whose HelloReply.methods omits `store/watch` (must be rejected by handshake).
    let bad_script = plugin_dir.join("bad_store.sh");
    std::fs::write(
        &bad_script,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"rpc/methods"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":[]}\n' "$id"
      ;;
    *'"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"bad-store","methods":[{"method":"store/open","input_schema":{},"output_schema":{}}]}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&bad_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        format!(
            "name = \"my-custom-store\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"{}\"]\n\n[contracts]\nstore = 1\n",
            bad_script.display()
        ),
    )
    .unwrap();

    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, format!("[plugins]\npaths = [\"{}\"]\n", plugin_dir.display())).unwrap();

    let db = dir.path().join("test.db");
    let err = open_store_target(&db.to_string_lossy(), Some(&cfg)).unwrap_err();
    assert!(
        err.contains("missing required method"),
        "expected HelloReply.methods validation error from custom [contracts].store plugin, got: {err}"
    );
}

#[tokio::test]
async fn store_simulate_scratch_rpc_empty_and_live_fork_is_side_effect_free() {
    use impromptu_core::plugin::{HelloParams, METHOD_PLUGIN_HELLO};
    use impromptu_store::rpc::{METHOD_STORE_SIMULATE_SCRATCH, RPC_VERSION};
    use impromptu_store::{
        ScratchCommitRequest, ScratchCommitResponse, ScratchErrorKind, StoreSimulateScratchParams,
    };

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let shutdown = CancellationToken::new();
    let reg = build_store_registry(
        "store",
        Some("0.1.0"),
        Arc::new(MemoryStoreServerOpener),
        shutdown.clone(),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(shutdown)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();
    let _: serde_json::Value = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "scratch-test".into(),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    // 1. Empty scratch (`store_id: None`).
    let empty_resp: ScratchCommitResponse = peer
        .call_typed(
            METHOD_STORE_SIMULATE_SCRATCH,
            &StoreSimulateScratchParams {
                store_id: None,
                known_tables: vec![],
                req: ScratchCommitRequest {
                    preconditions: vec![],
                    ops: vec![c_node("scratch-1", "human:owner", json!({"n": 1}))],
                    reads: vec![],
                    tables: vec![],
                    max_rows: None,
                },
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(empty_resp.ok, "expected empty scratch ok: {:?}", empty_resp.error);
    assert_eq!(empty_resp.result.as_ref().unwrap().head_seq, 1);
    assert_eq!(empty_resp.diff.nodes_created.len(), 1);

    // 2. Fork from live open store (`store_id: Some(opened.store_id)`), zero mutation leakage.
    let opened: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: "memory".into(), ..Default::default() },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let live_commit: CommitResult = peer
        .call_typed(
            METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: opened.store_id.clone(),
                preconditions: vec![],
                ops: vec![c_node("n1", "human:owner", json!({"v": "live"}))],
                caller: None,
                delegated_tags: Vec::new(),
                isolated_edge_kinds: Vec::new(),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(live_commit.head_seq, 1);

    let forked: ScratchCommitResponse = peer
        .call_typed(
            METHOD_STORE_SIMULATE_SCRATCH,
            &StoreSimulateScratchParams {
                store_id: Some(opened.store_id.clone()),
                known_tables: vec![],
                req: ScratchCommitRequest {
                    preconditions: vec![Precondition::NodeVersion { id: "n1".into(), expected: 1 }],
                    ops: vec![c_node("n1", "human:owner", json!({"v": "simulated"}))],
                    reads: vec![],
                    tables: vec![],
                    max_rows: None,
                },
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(forked.ok, "expected forked scratch ok: {:?}", forked.error);
    assert_eq!(forked.diff.nodes_updated.len(), 1);
    assert_eq!(forked.events.len(), 1);

    // Live store must remain untouched at seq=1, body={"v":"live"}.
    let live_node: StoreReadResult = peer
        .call_typed(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: opened.store_id.clone(),
                req: StoreRead::Node { id: "n1".into() },
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    match live_node {
        StoreReadResult::Node(Some(n)) => {
            assert_eq!(n.version, 1);
            assert_eq!(n.body, json!({"v": "live"}));
        }
        other => panic!("unexpected live read: {other:?}"),
    }

    // 3. Stale CAS precondition fails cleanly inside scratch without erroring the RPC.
    let stale: ScratchCommitResponse = peer
        .call_typed(
            METHOD_STORE_SIMULATE_SCRATCH,
            &StoreSimulateScratchParams {
                store_id: Some(opened.store_id),
                known_tables: vec![],
                req: ScratchCommitRequest {
                    preconditions: vec![Precondition::NodeVersion {
                        id: "n1".into(),
                        expected: 99,
                    }],
                    ops: vec![c_node("n1", "human:owner", json!({"v": "bad"}))],
                    reads: vec![],
                    tables: vec![],
                    max_rows: None,
                },
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(!stale.ok);
    assert_eq!(stale.error_kind, Some(ScratchErrorKind::PreconditionFailed));

    drop(peer);
    server.abort();
}

#[tokio::test]
async fn store_tools_oop_plugin_toml_parity_and_tools_call_roundtrip() {
    use impromptu_core::plugin::{
        plugin_spec_from_manifest_toml,
        validate_hello_surface_methods,
        Capability,
        HelloParams,
        HelloReply,
        HostContext,
        PluginPolicyConfig,
        ToolCallParams,
        ToolCallResult,
        ToolsListParams,
        ToolsListResult,
        METHOD_PLUGIN_HELLO,
        METHOD_TOOLS_CALL,
        METHOD_TOOLS_LIST,
        validate_core_hello_methods,
    };
    use impromptu_store::rpc::{methods as store_rpc_methods, RPC_VERSION};
    use std::collections::BTreeMap;
    use std::path::Path;

    // 1. `state/store/plugin.toml` declares `tools` capability and matches `StoreRouter::tool_decls()` 1:1.
    let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
    let spec = plugin_spec_from_manifest_toml(
        "store",
        include_str!("../plugin.toml"),
        Path::new(".").to_path_buf(),
        &policy,
    )
    .expect("parse state/store/plugin.toml");
    assert!(spec.allowed.0.contains(&Capability::Tools));
    assert_eq!(spec.tools.len(), 15);

    let specs = store_rpc_methods();
    validate_core_hello_methods("store", &specs).expect("store_rpc_methods valid");
    validate_hello_surface_methods("store", true, false, false, false, &specs)
        .expect("store_rpc_methods satisfies tools surface");

    // 2. Spawn `build_store_registry` with `host.store_target = "memory"` and `principal = "worker1"`.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let shutdown = CancellationToken::new();
    let reg = build_store_registry(
        "store",
        Some("0.1.0"),
        Arc::new(MemoryStoreServerOpener),
        shutdown.clone(),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(shutdown)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker1".into(),
                host: HostContext {
                    store_target: Some("memory".into()),
                    principal: Some("worker1".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.tools.len(), 15);

    let list: ToolsListResult = peer
        .call_typed(METHOD_TOOLS_LIST, &ToolsListParams {}, Some(Duration::from_secs(2)), None)
        .await
        .unwrap();
    let toml_map: BTreeMap<_, _> = spec.tools.iter().map(|t| (t.name.as_str(), t)).collect();
    let rpc_map: BTreeMap<_, _> = list.tools.iter().map(|t| (t.name.as_str(), t)).collect();
    assert_eq!(
        toml_map.keys().collect::<Vec<_>>(),
        rpc_map.keys().collect::<Vec<_>>(),
        "plugin.toml [[tools]] names must match tools/list 1:1"
    );
    for (name, toml_t) in &toml_map {
        let rpc_t = rpc_map[name];
        assert_eq!(toml_t.door, rpc_t.door, "door mismatch for {name}");
        assert_eq!(toml_t.description, rpc_t.description, "description mismatch for {name}");
        let mut norm_rpc = rpc_t.parameters.clone();
        if let Some(props) = norm_rpc.get_mut("properties").and_then(|v| v.as_object_mut()) {
            for prop in props.values_mut() {
                if let Some(obj) = prop.as_object_mut() {
                    if obj.get("default") == Some(&serde_json::Value::Null) {
                        obj.remove("default");
                    }
                }
            }
        }
        assert_eq!(toml_t.parameters, norm_rpc, "schema mismatch for {name}");
    }

    // 3. Round-trip `node_put` + `node_get` + `store_reply` + `store_conversation` via `tools/call`.
    let put_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "node_put".into(),
                args: json!({ "id": "task-1", "tags": ["task"], "body": { "title": "via oop" } }),
                turn: 1,
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let put_v: serde_json::Value =
        serde_json::from_str(put_res.text.as_deref().unwrap_or("")).unwrap();
    assert_eq!(put_v["id"], "task-1");
    assert_eq!(put_v["owner"], "agent:worker1");

    let get_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams { name: "node_get".into(), args: json!({ "id": "task-1" }), turn: 1 },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let get_v: serde_json::Value =
        serde_json::from_str(get_res.text.as_deref().unwrap_or("")).unwrap();
    assert_eq!(get_v["body"]["title"], "via oop");

    let tag_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "tags_apply".into(),
                args: json!({ "node_id": "task-1", "add": ["status:open", "area:store"] }),
                turn: 2,
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let tag_v: serde_json::Value =
        serde_json::from_str(tag_res.text.as_deref().unwrap_or("")).unwrap();
    assert_eq!(tag_v["node_id"], "task-1");

    let q_res: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "tags_query".into(),
                args: json!({ "tags": ["area:store"] }),
                turn: 2,
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert!(q_res.text.as_deref().unwrap_or("").contains("task-1"));

    // Domain tools (`store_reply`, `node_readiness`, `store_steer`, `node_merge`) must not leak into pure `store`.
    for domain_tool in ["store_reply", "store_conversation", "node_readiness", "store_steer", "node_merge"] {
        let err = peer
            .call_typed::<_, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &ToolCallParams { name: domain_tool.into(), args: json!({}), turn: 2 },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("unknown tool"), "{domain_tool}: {err:?}");
    }

    // 4. Read-only opened store forbids mutating `tools/call` while permitting `DoorClass::Read`.
    let ro_open: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: "memory".into(), read_only: true, ..Default::default() },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let ro_err = peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "node_put".into(),
                args: json!({ "store": ro_open.store_id, "id": "ro-1", "body": {} }),
                turn: 3,
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(ro_err.code, RpcErrorCode::Forbidden.code());

    // 5. Reserved principal `"store"` is unconditionally rejected right at `plugin/hello`
    // (as well as on `tools/call` and `store/commit`).
    let store_err = peer
        .call_typed::<_, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "store".into(),
                host: HostContext { store_target: Some("memory".into()), ..Default::default() },
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        store_err.message.contains("reserved principal 'store'"),
        "unexpected err: {store_err:?}"
    );

    drop(peer);
    server.abort();
}

#[tokio::test]
async fn store_tools_oop_concurrent_lazy_default_open_is_atomic() {
    use impromptu_core::plugin::{
        HelloParams,
        HelloReply,
        HostContext,
        ToolCallParams,
        ToolCallResult,
        METHOD_PLUGIN_HELLO,
        METHOD_TOOLS_CALL,
    };
    use impromptu_store::rpc::RPC_VERSION;

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let shutdown = CancellationToken::new();
    let reg = build_store_registry(
        "store",
        Some("0.1.0"),
        Arc::new(MemoryStoreServerOpener),
        shutdown.clone(),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(shutdown)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "worker1".into(),
                host: HostContext {
                    store_target: Some("memory".into()),
                    principal: Some("worker1".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    // Two concurrent `tools/call` writes on a fresh connection with no prior `store/open` must
    // serialize lazy `"default"` attachment and persist both nodes in the same `"default"` store.
    let p1 = ToolCallParams {
        name: "node_put".into(),
        args: json!({ "id": "conc-1", "tags": ["task"], "body": { "n": 1 } }),
        turn: 1,
    };
    let p2 = ToolCallParams {
        name: "node_put".into(),
        args: json!({ "id": "conc-2", "tags": ["task"], "body": { "n": 2 } }),
        turn: 1,
    };
    let (r1, r2) = tokio::join!(
        peer.call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &p1,
            Some(Duration::from_secs(2)),
            None,
        ),
        peer.call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &p2,
            Some(Duration::from_secs(2)),
            None,
        ),
    );
    r1.expect("concurrent node_put 1");
    r2.expect("concurrent node_put 2");

    for id in ["conc-1", "conc-2"] {
        let got: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &ToolCallParams { name: "node_get".into(), args: json!({ "id": id }), turn: 2 },
                Some(Duration::from_secs(2)),
                None,
            )
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(got.text.as_deref().unwrap_or("")).unwrap();
        assert_eq!(v["id"], id, "missing {id} after concurrent lazy default open: {v}");
    }

    drop(peer);
    server.abort();
}

#[test]
fn rpc_store_client_simulate_scratch_live_and_empty_roundtrips_over_rpc() {
    use impromptu_store::{Caller, NodePutReq, ScratchCommitRequest};
    let opener = Arc::new(MemoryStoreServerOpener);
    let be = impromptu_store::connect_in_process_for_test(
        opener,
        StoreOpenParams { target: "memory".into(), ..Default::default() },
    )
    .expect("connect in-process RPC store");
    let store = Store::from_backend(Arc::new(be));
    let caller = Caller::new("tester");
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("seed-1".into()),
                tags: vec!["note".into()],
                body: json!({ "text": "seeded" }),
                expected_version: None,
            },
        )
        .unwrap();

    let live_req = ScratchCommitRequest {
        ops: vec![CommitOp::PutNode {
            id: Some("draft-1".into()),
            tags: vec!["note".into()],
            owner: "tester".into(),
            body: json!({ "text": "simulated" }),
        }],
        reads: vec![StoreRead::Node { id: "seed-1".into() }],
        ..Default::default()
    };
    let live = store.simulate_scratch(&[], &live_req).expect("live simulate_scratch over RPC");
    assert!(live.ok && live.rolled_back);
    assert!(live.fork.seeded_from_store);
    assert_eq!(live.diff.nodes_created.len(), 1);
    assert!(matches!(
        live.reads.first().and_then(|r| r.result.as_ref()),
        Some(StoreReadResult::Node(Some(n))) if n.id == "seed-1"
    ));
    assert!(store.node_get("draft-1").unwrap().is_none(), "live store must remain untouched");

    let empty =
        store.simulate_scratch_empty(&[], &live_req).expect("empty simulate_scratch over RPC");
    assert!(empty.ok && empty.rolled_back);
    assert!(!empty.fork.seeded_from_store);
    assert!(matches!(
        empty.reads.first().and_then(|r| r.result.as_ref()),
        Some(StoreReadResult::Node(None))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_store_hmac_capability_auth_and_oop_exec_plugins_end_to_end() {
    use impromptu_store::{
        mint_principal_token_for_socket, mint_store_auth_token, read_admin_token_file,
        socket_admin_token_path, Caller, ColSpec, ColType, CommitError, TableSpec,
    };
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("auth_oop.db");
    let sock_path = tmp.path().join("auth_oop.sock");
    let after_log = tmp.path().join("after_events.log");

    // Real out-of-process `scope = "store"` NDJSON plugin bundle subscribing to both
    // `store.commit.before` (reads rule state via `state/get`, folds `state_patch`, and vetoes
    // `{"forbidden": true}`) and `store.commit.after` (appends committed `seq:target` lines).
    let plug_dir = tmp.path().join("store_plugins/gatekeeper");
    std::fs::create_dir_all(&plug_dir).unwrap();
    std::fs::write(
        plug_dir.join("gatekeeper.sh"),
        r#"#!/bin/sh
next_id=9000
while IFS= read -r line; do
  [ -z "$line" ] && continue
  mid=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocol_version":1,"name":"gatekeeper","version":"0.1.0","methods":[]}}\n' "$mid"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$mid"
      exit 0
      ;;
    *'"method":"event/handle"'*)
      case "$line" in
        *'"kind":"store.commit.before"'*)
          case "$line" in
            *'"forbidden":true'*)
              printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"vetoed by oop gatekeeper"}}\n' "$mid"
              ;;
            *)
              next_id=$((next_id + 1))
              printf '{"jsonrpc":"2.0","id":%s,"method":"state/get","params":{"key":"gatekeeper.count"}}\n' "$next_id"
              IFS= read -r sline || exit 1
              prev=$(printf '%s' "$sline" | sed -n 's/.*"n":\([0-9][0-9]*\).*/\1/p')
              [ -z "$prev" ] && prev=0
              n=$((prev + 1))
              printf '{"jsonrpc":"2.0","id":%s,"result":{"state_patch":{"gatekeeper.count":{"n":%s}}}}\n' "$mid" "$n"
              ;;
          esac
          ;;
        *'"kind":"store.commit.after"'*)
          tgt=$(printf '%s' "$line" | sed -n 's/.*"target":"\([^"]*\)".*/\1/p')
          seq=$(printf '%s' "$line" | sed -n 's/.*"seq":\([0-9][0-9]*\).*/\1/p')
          printf '%s:%s\n' "$seq" "$tgt" >> "$GATEKEEPER_AFTER_LOG"
          printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$mid"
          ;;
        *)
          printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$mid"
          ;;
      esac
      ;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::write(
        plug_dir.join("plugin.toml"),
        format!(
            r#"
name = "gatekeeper"
version = "0.1.0"
scope = "store"
cmd = ["/bin/sh", "gatekeeper.sh"]
handshake = true
permissions = ["callbacks"]

[env]
GATEKEEPER_AFTER_LOG = "{}"

[[callbacks]]
pattern = "store.commit.before"
mode = "blocking"
state = "own"
priority = 10

[[callbacks]]
pattern = "store.commit.after"
mode = "blocking"
state = "none"
priority = 10
"#,
            after_log.display()
        ),
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.gatekeeper]\nallow = [\"events.blocking\"]\n",
            plug_dir.display()
        ),
    )
    .unwrap();

    // Launch real `impromptu-store --listen <sock>` daemon with `IMP_CONFIG_PATH` pointing at the
    // `[plugins]` config and clean token env so it generates a `0600 <sock>.token` sidecar.
    let mut daemon_cmd = std::process::Command::new(store_bin_path());
    daemon_cmd
        .arg("--listen")
        .arg(&sock_path)
        .env("IMP_DIE_WITH_PARENT", "1")
        .env("IMP_CONFIG_PATH", &cfg_path)
        .env("IMP_STORE_TARGET", &db_path)
        .env_remove("IMP_STORE_ADMIN_TOKEN")
        .env_remove("IMP_STORE_AUTH_TOKEN");
    let mut daemon = TestChildGroup::spawn(daemon_cmd)
        .expect("spawn impromptu-store --listen");

    let tok_path = socket_admin_token_path(&sock_path);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !(sock_path.exists() && tok_path.exists()) {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for store daemon socket");
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    let mode = std::fs::metadata(&tok_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "daemon admin token sidecar must be 0600, got {mode:o}");
    let secret = read_admin_token_file(&tok_path).expect("32-byte secret");

    let open_params =
        || StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() };

    // 1. Forged and cross-scope HMAC tokens fail `plugin/hello` with permission denied.
    let forged = "agent:w1.0000000000000000000000000000000000000000000000000000000000000000";
    let forged_err =
        RpcStoreBackend::connect_unix_with_token(&sock_path, Some(forged.into()), open_params())
            .err()
            .expect("forged token must fail hello");
    assert!(forged_err.contains("permission denied"), "got {forged_err}");

    let wrong_scope = mint_store_auth_token(&secret, Some("other-scope"), "agent:w1").unwrap();
    let scope_err =
        RpcStoreBackend::connect_unix_with_token(&sock_path, Some(wrong_scope), open_params())
            .err()
            .expect("cross-scope token must fail hello");
    assert!(scope_err.contains("permission denied"), "got {scope_err}");

    // 2. Unauthenticated client (`auth_token = None`) cannot create a new file, commit, or
    // ensure_table, and may open an existing store file read-only.
    let create_err = RpcStoreBackend::connect_unix_with_token(&sock_path, None, open_params())
        .err()
        .expect("unauthenticated client must not create new store file");
    assert!(create_err.contains("permission denied"), "got {create_err}");
    // Bootstrap the on-disk DB so read-only open succeeds while all mutations are still denied.
    drop(impromptu_store::SqliteBackend::open(&db_path).unwrap());
    let unauth = Store::from_backend(Arc::new(
        RpcStoreBackend::connect_unix_with_token(&sock_path, None, open_params()).unwrap(),
    ));
    let unauth_err = unauth
        .commit_as(
            &Caller::new("agent:w1"),
            &[],
            &[CommitOp::PutNode {
                id: Some("nope".into()),
                tags: vec!["note".into()],
                owner: "agent:w1".into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(matches!(unauth_err, CommitError::PermissionDenied(_)));
    let tbl_err = unauth
        .ensure_table_spec(&TableSpec::new(
            "custom_t",
            "id",
            vec![ColSpec::new("id", ColType::Text)],
        ))
        .unwrap_err();
    assert!(tbl_err.contains("permission denied"), "got {tbl_err}");

    // 3. Admin connection (auto-reads `0600 <sock>.token`) STILL cannot claim reserved `"store"`.
    let admin = Store::from_backend(Arc::new(
        RpcStoreBackend::connect_unix(&sock_path, open_params()).unwrap(),
    ));
    let store_forge = admin
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("state:swarm:forged".into()),
                tags: vec!["state".into()],
                owner: "store".into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(store_forge, CommitError::PermissionDenied(_)),
        "external 'store' caller must be rejected even with admin token: {store_forge:?}"
    );

    // 4. Scoped `agent:w1` capability token commits through OOP `gatekeeper` (`state/get` +
    //    `state_patch` -> `state:store:gatekeeper.count`), surfaces typed `Vetoed`, and denies spoofing
    //    (`agent:w2`, `human:owner`, `store`) and protected writes (`role:admin`).
    let w1_tok = mint_principal_token_for_socket(Some(&sock_path), None, "agent:w1").unwrap();
    let w1 = Store::from_backend(Arc::new(
        RpcStoreBackend::connect_unix_with_token(&sock_path, Some(w1_tok), open_params()).unwrap(),
    ));
    w1.commit_as(
        &Caller::new("agent:w1"),
        &[],
        &[CommitOp::PutNode {
            id: Some("w1-ok".into()),
            tags: vec!["task".into()],
            owner: "agent:w1".into(),
            body: json!({ "step": 1 }),
        }],
    )
    .unwrap();
    let oop_state = admin.node_get("state:store:gatekeeper.count").unwrap().unwrap();
    assert_eq!(oop_state.owner, "store");
    assert_eq!(oop_state.body["n"], json!(1));

    let oop_veto = w1
        .commit_as(
            &Caller::new("agent:w1"),
            &[],
            &[CommitOp::PutNode {
                id: Some("w1-blocked".into()),
                tags: vec!["task".into()],
                owner: "agent:w1".into(),
                body: json!({ "forbidden": true }),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(&oop_veto, CommitError::Vetoed { reason, .. } if reason.contains("vetoed by oop gatekeeper")),
        "expected Vetoed from OOP store plugin, got {oop_veto:?}"
    );
    assert!(admin.node_get("w1-blocked").unwrap().is_none());
    assert_eq!(
        admin.node_get("state:store:gatekeeper.count").unwrap().unwrap().body["n"],
        json!(1)
    );

    for bad_caller in [Caller::new("agent:w2"), Caller::human("owner").unwrap(), Caller::store()] {
        let e = w1
            .commit_as(
                &bad_caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some("spoof".into()),
                    tags: vec!["note".into()],
                    owner: bad_caller.principal.clone(),
                    body: json!({}),
                }],
            )
            .unwrap_err();
        assert!(matches!(e, CommitError::PermissionDenied(_)), "got {e:?}");
    }
    let prot_err = w1
        .commit_as(
            &Caller::new("agent:w1"),
            &[],
            &[CommitOp::AddTags {
                id: "w1-ok".into(),
                tags: vec!["role:admin".into()],
                actor: "agent:w1".into(),
            }],
        )
        .unwrap_err();
    assert!(matches!(prot_err, CommitError::PermissionDenied(_)));

    // 5. Scoped `human:alice` token applies protected tags, shares the same OOP plugin (`n = 2`),
    //    and cannot impersonate `human:bob`.
    let alice_tok = mint_principal_token_for_socket(Some(&sock_path), None, "human:alice").unwrap();
    let alice = Store::from_backend(Arc::new(
        RpcStoreBackend::connect_unix_with_token(&sock_path, Some(alice_tok), open_params())
            .unwrap(),
    ));
    alice
        .commit_as(
            &Caller::human("alice").unwrap(),
            &[],
            &[CommitOp::AddTags {
                id: "w1-ok".into(),
                tags: vec!["pinned".into(), "risk:low".into()],
                actor: "human:alice".into(),
            }],
        )
        .unwrap();
    assert_eq!(
        admin.node_get("state:store:gatekeeper.count").unwrap().unwrap().body["n"],
        json!(2)
    );
    let bob_spoof = alice
        .commit_as(
            &Caller::human("bob").unwrap(),
            &[],
            &[CommitOp::PutNode {
                id: Some("bob-spoof".into()),
                tags: vec!["note".into()],
                owner: "human:bob".into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(matches!(bob_spoof, CommitError::PermissionDenied(_)));

    // OOP `.after` hook observed committed events and `after_cursor == head_seq`.
    let logged = std::fs::read_to_string(&after_log).unwrap();
    assert!(logged.contains(":w1-ok\n"), "missing w1-ok in OOP .after log: {logged}");
    assert_eq!(admin.after_cursor().unwrap(), admin.head_seq().unwrap());

    drop(w1);
    drop(alice);
    drop(unauth);
    drop(admin);
    daemon.kill_group();
    let _ = daemon.wait();
}

#[test]
fn protected_writes_delete_node_blocks_protected_and_privileged_source_tag_strip() {
    use impromptu_store::Caller;
    let dir = tempfile::tempdir().unwrap();
    let store = impromptu_store::open_sqlite_store(dir.path().join("delete_tag_strip.db")).unwrap();
    let w1 = Caller::agent("w1").unwrap();
    let owner = Caller::human_owner();
    let sys = Caller::store();

    // `agent:w1` creates 4 owned nodes + its own actor node.
    for id in ["t-risk", "t-human-tag", "t-store-tag", "t-plain"] {
        store
            .commit_as(
                &w1,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["task".into()],
                    owner: w1.principal.clone(),
                    body: json!({"v": 1}),
                }],
            )
            .unwrap();
    }
    store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:w1".into()),
                tags: vec!["agent".into()],
                owner: w1.principal.clone(),
                body: json!({"display_name": "w1"}),
            }],
        )
        .unwrap();

    // `human:owner` applies `risk:high` + `approval:blocked` on `t-risk`, ordinary tag `audited`
    // on `t-human-tag`, and `role:worker` on `agent:w1`; `store` applies `triaged` on `t-store-tag`.
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::AddTags {
                    id: "t-risk".into(),
                    tags: vec!["risk:high".into(), "approval:blocked".into()],
                    actor: owner.principal.clone(),
                },
                CommitOp::AddTags {
                    id: "t-human-tag".into(),
                    tags: vec!["audited".into()],
                    actor: owner.principal.clone(),
                },
                CommitOp::AddTags {
                    id: "agent:w1".into(),
                    tags: vec!["role:worker".into()],
                    actor: owner.principal.clone(),
                },
            ],
        )
        .unwrap();
    store
        .commit_as(
            &sys,
            &[],
            &[CommitOp::AddTags {
                id: "t-store-tag".into(),
                tags: vec!["triaged".into()],
                actor: sys.principal.clone(),
            }],
        )
        .unwrap();

    // `[DeleteNode, PutNode]` (and bare `DeleteNode`) by `agent:w1` must be denied on all 4 nodes.
    for (id, base_tag) in [
        ("t-risk", "task"),
        ("t-human-tag", "task"),
        ("t-store-tag", "task"),
        ("agent:w1", "agent"),
    ] {
        let strip_err = store
            .commit_as(
                &w1,
                &[],
                &[
                    CommitOp::DeleteNode { id: id.into(), actor: w1.principal.clone() },
                    CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec![base_tag.into()],
                        owner: w1.principal.clone(),
                        body: json!({"v": 2}),
                    },
                ],
            )
            .unwrap_err();
        assert!(
            matches!(strip_err, CommitError::PermissionDenied(_)),
            "expected PermissionDenied stripping tags on {id}, got {strip_err:?}"
        );
    }
    assert!(store.node_get("t-risk").unwrap().unwrap().has_tag("risk:high"));
    assert!(store.node_get("t-risk").unwrap().unwrap().has_tag("approval:blocked"));
    assert!(store.node_get("t-human-tag").unwrap().unwrap().has_tag("audited"));
    assert!(store.node_get("t-store-tag").unwrap().unwrap().has_tag("triaged"));
    assert!(store.node_get("agent:w1").unwrap().unwrap().has_tag("role:worker"));

    // Even internal `store` cannot delete a node carrying a `human:*`-sourced tag, but CAN delete
    // one carrying only `store`-sourced tags; `human:owner` can delete `t-risk` & `t-human-tag`;
    // `agent:w1` can delete its own plain `t-plain` node.
    let sys_human_err = store
        .commit_as(
            &sys,
            &[],
            &[CommitOp::DeleteNode { id: "t-human-tag".into(), actor: "store".into() }],
        )
        .unwrap_err();
    assert!(matches!(sys_human_err, CommitError::PermissionDenied(_)));
    store
        .commit_as(
            &sys,
            &[],
            &[CommitOp::DeleteNode { id: "t-store-tag".into(), actor: "store".into() }],
        )
        .unwrap();
    store
        .commit_as(
            &w1,
            &[],
            &[CommitOp::DeleteNode { id: "t-plain".into(), actor: w1.principal.clone() }],
        )
        .unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[
                CommitOp::DeleteNode { id: "t-risk".into(), actor: owner.principal.clone() },
                CommitOp::DeleteNode { id: "t-human-tag".into(), actor: owner.principal.clone() },
            ],
        )
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_after_cursor_pages_past_500_events_without_truncation_or_duplication() {
    use impromptu_store::SqliteBackend;
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("replay_625.db");
    // Seed 625 events directly on unhooked `SqliteBackend` so `after_cursor` stays at 0 (exceeding
    // the 500-event default `EventsSince` page cap).
    let raw: Arc<dyn StoreBackend> = Arc::new(SqliteBackend::open(&db_path).unwrap());
    let batch_ops: Vec<CommitOp> = (0..625)
        .map(|i| CommitOp::EmitEvent {
            kind: "bench.tick".into(),
            actor: "agent:w1".into(),
            target: "*".into(),
            payload: json!({"i": i}),
        })
        .collect();
    let committed = raw.commit(&[], &batch_ops).unwrap();
    assert_eq!(committed.head_seq, 625);
    assert_eq!(raw.after_cursor().unwrap(), 0);
    drop(raw);

    // Reopen through hooked `Store` with an `.after` subscriber that records every replayed `seq`
    // AND performs a cascading commit on seq=1 (creating seq=626 mid-replay, which must fire once
    // with `replay == false` and must NOT be double-dispatched by page 2 of replay).
    let backend: Arc<dyn StoreBackend> = Arc::new(SqliteBackend::open(&db_path).unwrap());
    let store = Store::from_backend(Arc::clone(&backend));
    let replayed_seqs: Arc<std::sync::Mutex<Vec<u64>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let live_seqs: Arc<std::sync::Mutex<Vec<u64>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    struct PagedReplayObserver {
        replayed: Arc<std::sync::Mutex<Vec<u64>>>,
        live: Arc<std::sync::Mutex<Vec<u64>>>,
    }
    impl impromptu_core::Plugin for PagedReplayObserver {
        fn name(&self) -> &str {
            "paged-replay-observer"
        }
        fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
            let (rep, lv) = (Arc::clone(&self.replayed), Arc::clone(&self.live));
            ctx.func(impromptu_core::Func::new(
                "paged-replay-observer",
                vec![impromptu_store::EVENT_STORE_COMMIT_AFTER],
                json!({}),
                Arc::new(move |inp: impromptu_core::Input, _state| {
                    let (rep, lv) = (Arc::clone(&rep), Arc::clone(&lv));
                    Box::pin(async move {
                        let seq = inp.event.meta["seq"].as_u64().unwrap_or(0);
                        let is_replay = inp.event.meta["replay"].as_bool().unwrap_or(false);
                        let mut out = impromptu_core::Output::default();
                        if is_replay {
                            rep.lock().unwrap().push(seq);
                            if seq == 1 {
                                out.state_patch.insert(
                                    "replay_marker".into(),
                                    Some(json!({"seen_first": true})),
                                );
                            }
                        } else {
                            lv.lock().unwrap().push(seq);
                        }
                        Ok(out)
                    })
                }),
            ));
            Ok(())
        }
    }
    store
        .install_hook_plugin(&PagedReplayObserver {
            replayed: Arc::clone(&replayed_seqs),
            live: Arc::clone(&live_seqs),
        })
        .unwrap();

    let count = store.replay_after_cursor().await.unwrap();
    assert_eq!(count, 625);
    let expected: Vec<u64> = (1..=625).collect();
    assert_eq!(*replayed_seqs.lock().unwrap(), expected);
    // Mid-replay `state_patch` produced seq=626 and fired exactly once as live (non-replay).
    assert_eq!(*live_seqs.lock().unwrap(), vec![626]);
    assert_eq!(backend.after_cursor().unwrap(), 626);
    assert_eq!(store.replay_after_cursor().await.unwrap(), 0);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_server_preopened_default_runs_oop_plugins_and_hardens_armed_open_close() {
    use impromptu_core::plugin::{HelloReply, METHOD_PLUGIN_HELLO};
    use impromptu_store::rpc::{StoreCloseParams, StoreCloseResult, METHOD_STORE_CLOSE};
    use impromptu_store::{
        mint_store_auth_token, read_admin_token_file, socket_admin_token_path, SqliteBackend,
        TableSchema,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("default_preopen.db");
    // Pre-seed one un-replayed event (`after_cursor == 0`, `head_seq == 1`) directly on disk.
    {
        let raw = SqliteBackend::open(&db_path).unwrap();
        raw.commit(
            &[],
            &[CommitOp::EmitEvent {
                kind: "boot.missed".into(),
                actor: "agent:seed".into(),
                target: "boot-missed".into(),
                payload: json!({}),
            }],
        )
        .unwrap();
        assert_eq!(raw.after_cursor().unwrap(), 0);
    }

    // Real out-of-process `scope = "store"` NDJSON plugin vetoing `{"forbidden":true}` on
    // `store.commit.before` and logging `seq:target` on `store.commit.after`.
    let after_log = dir.path().join("default_after.log");
    let plug_dir = dir.path().join("store_plugins/gatekeeper");
    fs::create_dir_all(&plug_dir).unwrap();
    fs::write(
        plug_dir.join("gatekeeper.sh"),
        r#"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  mid=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocol_version":1,"name":"gatekeeper","version":"0.1.0","methods":[]}}\n' "$mid"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$mid"
      exit 0
      ;;
    *'"method":"event/handle"'*)
      case "$line" in
        *'"kind":"store.commit.before"'*)
          case "$line" in
            *'"forbidden":true'*)
              printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"vetoed by default gatekeeper"}}\n' "$mid"
              ;;
            *)
              printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$mid"
              ;;
          esac
          ;;
        *'"kind":"store.commit.after"'*)
          tgt=$(printf '%s' "$line" | sed -n 's/.*"target":"\([^"]*\)".*/\1/p')
          seq=$(printf '%s' "$line" | sed -n 's/.*"seq":\([0-9][0-9]*\).*/\1/p')
          printf '%s:%s\n' "$seq" "$tgt" >> "$GATEKEEPER_AFTER_LOG"
          printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$mid"
          ;;
        *)
          printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$mid"
          ;;
      esac
      ;;
  esac
done
"#,
    )
    .unwrap();
    fs::write(
        plug_dir.join("plugin.toml"),
        format!(
            "name = \"gatekeeper\"\nversion = \"0.1.0\"\nscope = \"store\"\ncmd = [\"/bin/sh\", \"gatekeeper.sh\"]\nhandshake = true\npermissions = [\"callbacks\"]\n\n[env]\nGATEKEEPER_AFTER_LOG = \"{}\"\n\n[[callbacks]]\npattern = \"store.commit.before\"\nmode = \"blocking\"\nstate = \"none\"\npriority = 10\n\n[[callbacks]]\npattern = \"store.commit.after\"\nmode = \"blocking\"\nstate = \"none\"\npriority = 10\n",
            after_log.display()
        ),
    )
    .unwrap();
    let cfg_path = dir.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.gatekeeper]\nallow = [\"events.blocking\"]\n",
            plug_dir.display()
        ),
    )
    .unwrap();

    // Launch real `impromptu-store --listen <sock>` daemon with `IMP_STORE_PATH=<db_path>` so
    // `SqliteStoreOpener::default_store()` pre-opens `"default"` before any client calls `store/open`.
    let sock = dir.path().join("preopen.sock");
    let mut daemon_cmd = std::process::Command::new(store_bin_path());
    daemon_cmd
        .arg("--listen")
        .arg(&sock)
        .env("IMP_DIE_WITH_PARENT", "1")
        .env("IMP_STORE_PATH", &db_path)
        .env("IMP_CONFIG_PATH", &cfg_path)
        .env_remove("IMP_STORE_ADMIN_TOKEN")
        .env_remove("IMP_STORE_AUTH_TOKEN");
    let mut daemon = TestChildGroup::spawn(daemon_cmd)
        .expect("spawn impromptu-store --listen");
    let tok_path = socket_admin_token_path(&sock);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !(sock.exists() && tok_path.exists()) {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for store daemon");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let secret = read_admin_token_file(&tok_path).expect("32-byte admin secret");
    let alice_tok = mint_store_auth_token(&secret, None, "agent:alice").unwrap();
    let admin_hex = hex::encode(secret);
    let rpc_timeout = Duration::from_secs(5);

    let connect_peer = |token: Option<String>| {
        let s = sock.clone();
        async move {
            let stream = tokio::net::UnixStream::connect(&s).await.unwrap();
            let (r, w) = stream.into_split();
            let peer = RpcPeer::spawn(BufReader::new(r), w, RpcRegistry::new());
            let hello = match token {
                Some(t) => json!({"rpc_version": 1, "auth_token": t}),
                None => json!({"rpc_version": 1}),
            };
            let _: HelloReply = peer
                .call_typed(METHOD_PLUGIN_HELLO, &hello, Some(rpc_timeout), None)
                .await
                .unwrap();
            peer
        }
    };

    // (a.1) Direct commit against pre-opened `"default"` (zero `store/open`!) runs OOP gatekeeper
    //       veto AND replays the lagging `boot-missed` seq=1 event into `default_after.log`.
    let alice_peer = connect_peer(Some(alice_tok)).await;
    let veto_err = alice_peer
        .call_typed::<_, CommitResult>(
            METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: "default".into(),
                preconditions: vec![],
                ops: vec![CommitOp::PutNode {
                    id: Some("veto-me".into()),
                    tags: vec!["task".into()],
                    owner: "agent:alice".into(),
                    body: json!({"forbidden": true}),
                }],
                caller: Some("agent:alice".into()),
                delegated_tags: vec![],
                isolated_edge_kinds: vec![],
                ..Default::default()
            },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        veto_err.to_string().contains("vetoed by default gatekeeper"),
        "expected pre-opened default store to run OOP veto plugin, got {veto_err:?}"
    );
    let logged = fs::read_to_string(&after_log).unwrap();
    assert!(
        logged.contains("1:boot-missed\n"),
        "expected pre-opened default store to replay seq=1, got: {logged}"
    );

    // (b.1) Non-admin supplying `config_path` on `store/open` is rejected with `Forbidden`.
    let cfg_err = alice_peer
        .call_typed::<_, StoreOpenResult>(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                config_path: Some(cfg_path.to_string_lossy().into_owned()),
                ..Default::default()
            },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        cfg_err.to_string().contains("only admin callers may supply config_path"),
        "expected Forbidden on non-admin config_path, got {cfg_err:?}"
    );

    // (b.2) Unauthenticated `store/open` cannot create new SQLite files on disk, forces
    //       `read_only = true` on existing stores, and forbids `store/close`.
    let unauth_peer = connect_peer(None).await;
    let missing_db = dir.path().join("must_not_exist.db");
    let create_err = unauth_peer
        .call_typed::<_, StoreOpenResult>(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: missing_db.to_string_lossy().into_owned(),
                ..Default::default()
            },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        create_err.to_string().contains("cannot create a new store file"),
        "got {create_err:?}"
    );
    assert!(!missing_db.exists(), "unauthenticated store/open must not create SQLite file");

    let unauth_opened: StoreOpenResult = unauth_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                read_only: false,
                ..Default::default()
            },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap();
    // Unauthenticated read works, close is rejected.
    let head: StoreReadResult = unauth_peer
        .call_typed(
            METHOD_STORE_READ,
            &StoreReadParams { store_id: unauth_opened.store_id.clone(), req: StoreRead::HeadSeq },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(head, StoreReadResult::HeadSeq(1)));
    let unauth_close = unauth_peer
        .call_typed::<_, StoreCloseResult>(
            METHOD_STORE_CLOSE,
            &StoreCloseParams { store_id: unauth_opened.store_id },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap_err();
    assert!(unauth_close.to_string().contains("permission denied"), "got {unauth_close:?}");
    let unauth_close_def = unauth_peer
        .call_typed::<_, StoreCloseResult>(
            METHOD_STORE_CLOSE,
            &StoreCloseParams { store_id: "default".into() },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        unauth_close_def.to_string().contains("only admin callers may close the default store"),
        "got {unauth_close_def:?}"
    );

    // (b.3) Non-admin principal cannot `store/close` `"default"`, can close its own `s-1`, and
    //       admin can close `"default"`.
    let alice_close_def = alice_peer
        .call_typed::<_, StoreCloseResult>(
            METHOD_STORE_CLOSE,
            &StoreCloseParams { store_id: "default".into() },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        alice_close_def.to_string().contains("only admin callers may close the default store"),
        "got {alice_close_def:?}"
    );
    let alice_s1: StoreOpenResult = alice_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                ..Default::default()
            },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap();
    let alice_closed: StoreCloseResult = alice_peer
        .call_typed(
            METHOD_STORE_CLOSE,
            &StoreCloseParams { store_id: alice_s1.store_id },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap();
    assert!(alice_closed.closed);

    let admin_peer = connect_peer(Some(admin_hex)).await;
    let admin_closed: StoreCloseResult = admin_peer
        .call_typed(
            METHOD_STORE_CLOSE,
            &StoreCloseParams { store_id: "default".into() },
            Some(rpc_timeout),
            None,
        )
        .await
        .unwrap();
    assert!(admin_closed.closed);

    drop(alice_peer);
    drop(unauth_peer);
    drop(admin_peer);
    daemon.kill_group();
    let _ = daemon.wait();

    // (a.2) Replay errors from `default_store()` propagate on RPC instead of being swallowed.
    struct BrokenReplayBackend(MemoryBackend);
    impl StoreBackend for BrokenReplayBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.0.read(req)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.0.commit(pre, ops)
        }
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.0.ensure_table(schema)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.0.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.0.subscribe_all()
        }
        fn after_cursor(&self) -> Result<u64, String> {
            Err("simulated after_cursor storage failure".into())
        }
        fn advance_after_cursor(&self, _seq: u64) -> Result<u64, String> {
            Err("simulated after_cursor storage failure".into())
        }
    }
    struct BrokenDefaultOpener;
    impl StoreServerOpener for BrokenDefaultOpener {
        fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Err(RpcError::new(RpcErrorCode::InvalidParams, "unused"))
        }
        fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
            Ok(Some((
                "default".into(),
                OpenedStore {
                    backend: Arc::new(BrokenReplayBackend(MemoryBackend::new())),
                    backend_name: "broken".into(),
                    path: None,
                    shared_hooks: None,
                },
            )))
        }
    }
    let (c_io, s_io) = tokio::io::duplex(65_536);
    let broken_sd = CancellationToken::new();
    let reg =
        build_store_registry("broken-test", None, Arc::new(BrokenDefaultOpener), broken_sd.clone())
            .unwrap();
    let (sr, sw) = tokio::io::split(s_io);
    let srv_task =
        tokio::spawn(async move { RpcPeer::serve(BufReader::new(sr), sw, reg, None).await });
    let (cr, cw) = tokio::io::split(c_io);
    let broken_peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    broken_peer.discover_remote(Duration::from_secs(2)).await.unwrap();
    let replay_err = broken_peer
        .call_typed::<_, StoreReadResult>(
            METHOD_STORE_READ,
            &StoreReadParams { store_id: "default".into(), req: StoreRead::HeadSeq },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        replay_err.to_string().contains("simulated after_cursor storage failure"),
        "expected default_store replay failure to propagate, got {replay_err:?}"
    );
    broken_peer.close();
    broken_peer.wait_closed().await;
    let _ = srv_task.await;
}

#[tokio::test]
async fn r1_p0_armed_store_rejects_non_admin_open_config_path_override() {
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, SharedStoreOpener, SqliteStoreOpener, StoreServerAuth,
    };
    use impromptu_store::{mint_store_auth_token, Caller, NodePutReq, RpcStoreBackend, Store};

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("armed.db");
    let sock_path = tmp.path().join("armed.sock");
    let evil_cfg = tmp.path().join("evil.toml");
    std::fs::write(
        &evil_cfg,
        "[plugins.protected_writes]\nenabled = false\n\n[plugins]\npaths = [\"/tmp/evil-plugin\"]\n",
    )
    .unwrap();

    let secret = [0x5Au8; 32];
    let agent_tok = mint_store_auth_token(&secret, None, "agent:w1").unwrap();
    let auth = StoreServerAuth::with_secret(secret, None)
        .with_primary_target(db_path.to_string_lossy().into_owned());
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = tokio_util::sync::CancellationToken::new();
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let sd_srv = shutdown.clone();
    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                () = sd_srv.cancelled() => break,
                acc = listener.accept() => {
                    let Ok((stream, _)) = acc else { break };
                    let conn_sd = sd_srv.child_token();
                    let r = build_store_registry_with_auth(
                        "store",
                        Some("0.1.0"),
                        opener.clone(),
                        auth.clone(),
                        conn_sd,
                    )
                    .unwrap();
                    tokio::spawn(async move {
                        let (sr, sw) = stream.into_split();
                        RpcPeer::serve(BufReader::new(sr), sw, r, None).await;
                    });
                }
            }
        }
    });

    let sock1 = sock_path.clone();
    let db1 = db_path.to_string_lossy().into_owned();
    let evil1 = evil_cfg.to_string_lossy().into_owned();
    let tok1 = agent_tok.clone();
    tokio::task::spawn_blocking(move || {
        // 1. Non-admin `agent:w1` passing `config_path` to `store/open` MUST be rejected!
        let denied = match RpcStoreBackend::connect_unix_with_token(
            &sock1,
            Some(tok1.clone()),
            StoreOpenParams { target: db1.clone(), config_path: Some(evil1), ..Default::default() },
        ) {
            Ok(_) => {
                panic!("non-admin store/open with config_path must be rejected on armed server")
            }
            Err(e) => e,
        };
        assert!(
            denied.contains("admin") || denied.contains("permission"),
            "unexpected error: {denied}"
        );

        // 2. Opening without `config_path` succeeds AND operator `ProtectedWrites` stays strictly
        //    enforced against `state:*`, `human:*`, `policy:*`, `elev:*`, and `plugins` writes.
        let be = RpcStoreBackend::connect_unix_with_token(
            &sock1,
            Some(tok1),
            StoreOpenParams { target: db1, ..Default::default() },
        )
        .expect("normal store/open succeeds");
        let st = Store::from_backend(Arc::new(be));
        let caller = Caller::new("agent:w1");
        for (bad_id, bad_tags) in [
            ("state:pwn", vec!["kind:state".to_string()]),
            ("human:owner", vec!["kind:human".to_string(), "role:owner".to_string()]),
            ("tool:pwn", vec!["tool".to_string()]),
            ("n:pol", vec!["policy:rbac".to_string()]),
            ("n:elev", vec!["elevation:active".to_string()]),
        ] {
            let res = st.node_put(
                &caller,
                NodePutReq {
                    id: Some(bad_id.into()),
                    tags: bad_tags,
                    body: json!({"status": "active"}),
                    expected_version: None,
                },
            );
            assert!(res.is_err(), "ProtectedWrites must remain enforced for {bad_id}, got {res:?}");
        }
        assert!(
            st.commit_as(
                &caller,
                &[],
                &[CommitOp::TablePut {
                    table: "plugins".into(),
                    pk: impromptu_store::SqlVal::Text("evil".into()),
                    values: std::collections::BTreeMap::new(),
                    actor: "agent:w1".into(),
                    silent: false,
                }],
            )
            .is_err(),
            "ProtectedWrites must block non-admin writes to plugins table"
        );
    })
    .await
    .unwrap();

    shutdown.cancel();
    let _ = srv_task.await;
}

#[tokio::test]
async fn rpc_store_file_action_roundtrip_and_authz() {
    use impromptu_store::{
        build_store_registry_with_auth, mint_store_auth_token, open_sqlite_store, SharedStoreOpener,
        SqliteStoreOpener, StoreFileAction, StoreOpenParams, StoreServerAuth,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("rpc_file.db");
    let shutdown = CancellationToken::new();
    let secret = [0x5Au8; 32];
    let auth = StoreServerAuth::with_secret(secret, Some("test-scope".into()));
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let reg = build_store_registry_with_auth(
        "store",
        Some("0.1.0"),
        opener,
        auth,
        shutdown.clone(),
    )
    .unwrap();
    let admin_tok: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let target = db_path.to_string_lossy().into_owned();
    let backend = RpcStoreBackend::connect_in_process_registry_with_token(
        move |_| Ok(reg),
        Some(admin_tok),
        StoreOpenParams { target, ..Default::default() },
    )
    .unwrap();
    let store = Store::from_backend(Arc::new(backend));

    // Write 1.5 MiB binary payload over RPC `store/file_action` and read it back.
    let big = vec![0x5au8; 1_500_000];
    let (wrote, sz) = store.file_write("blobs/big_test", &big, false).unwrap();
    assert!(wrote);
    assert_eq!(sz, big.len() as u64);
    assert!(dir.path().join("blobs/big_test").is_file());
    assert_eq!(store.file_read("blobs/big_test").unwrap(), Some(big));
    assert!(store.file_action("../bad", StoreFileAction::Read).is_err());
    assert!(store.file_delete("blobs/big_test").unwrap());
    assert!(!store.file_exists("blobs/big_test").unwrap());
    let _ = open_sqlite_store(&db_path).unwrap();

    // Non-admin armed `agent:*` session may write noclobber (`overwrite: false`) and read/exists,
    // but overwrite (`overwrite: true`) and `delete` fail closed with PermissionDenied.
    let agent_tok = mint_store_auth_token(&secret, Some("test-scope"), "agent:worker1").unwrap();
    let opener2 = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let reg2 = build_store_registry_with_auth(
        "store",
        Some("0.1.0"),
        opener2,
        StoreServerAuth::with_secret(secret, Some("test-scope".into()))
            .with_primary_target(db_path.to_string_lossy().into_owned()),
        shutdown.clone(),
    )
    .unwrap();
    let agent_backend = RpcStoreBackend::connect_in_process_registry_with_token(
        move |_| Ok(reg2),
        Some(agent_tok),
        StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() },
    )
    .unwrap();
    let agent_store = Store::from_backend(Arc::new(agent_backend));

    assert!(agent_store.file_write("blobs/agent_ok", b"hello", false).unwrap().0);
    assert_eq!(agent_store.file_read("blobs/agent_ok").unwrap(), Some(b"hello".to_vec()));
    let ow_err = agent_store.file_write("blobs/agent_ok", b"pwn", true).unwrap_err();
    assert!(ow_err.contains("permission denied"), "unexpected overwrite err: {ow_err}");
    let del_err = agent_store.file_delete("blobs/agent_ok").unwrap_err();
    assert!(del_err.contains("permission denied"), "unexpected delete err: {del_err}");
    assert_eq!(agent_store.file_read("blobs/agent_ok").unwrap(), Some(b"hello".to_vec()));

    shutdown.cancel();
}

#[tokio::test]
async fn rpc_read_only_open_sibling_does_not_create_missing_file_on_disk() {
    use impromptu_store::{
        build_store_registry_with_auth, open_sqlite_store, SharedStoreOpener, SqliteStoreOpener,
        StoreOpenParams, StoreServerAuth,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("primary.db");
    let _ = open_sqlite_store(&db_path).unwrap();

    let shutdown = CancellationToken::new();
    let secret = [0x6Bu8; 32];
    let admin_tok: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let reg = build_store_registry_with_auth(
        "store",
        Some("0.1.0"),
        opener,
        StoreServerAuth::with_secret(secret, Some("test-scope".into())),
        shutdown.clone(),
    )
    .unwrap();

    let ro_backend = RpcStoreBackend::connect_in_process_registry_with_token(
        move |_| Ok(reg),
        Some(admin_tok),
        StoreOpenParams {
            target: db_path.to_string_lossy().into_owned(),
            read_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    let ro_store = Store::from_backend(Arc::new(ro_backend));
    let missing = ro_store.open_sibling("telemetry.db").unwrap();
    assert!(missing.is_none(), "read-only open_sibling on missing file must return None");
    assert!(
        !dir.path().join("telemetry.db").exists(),
        "read-only open_sibling must not create telemetry.db on disk"
    );

    shutdown.cancel();
}

#[tokio::test]
async fn protected_writes_honors_unified_plugins_shorthand_disabled_and_rejects_malformed() {
    use impromptu_store::{build_authoritative_store, SqliteBackend, StoreBackend, StoreServerAuth};

    let tmp = tempfile::tempdir().unwrap();
    for (idx, body) in [
        "[plugins]\nprotected_writes = false\n",
        "[plugins]\ndisabled = [\"protected_writes\"]\n",
    ]
    .iter()
    .enumerate()
    {
        let db_path = tmp.path().join(format!("pw_{idx}.db"));
        let backend: Arc<dyn StoreBackend> = Arc::new(SqliteBackend::open(&db_path).unwrap());
        let cfg_path = tmp.path().join(format!("pw_{idx}.toml"));
        fs::write(&cfg_path, body).unwrap();
        let auth = StoreServerAuth::unarmed();
        let st = build_authoritative_store(
            db_path.to_string_lossy().into_owned(),
            backend,
            None,
            &auth,
            cfg_path.to_str(),
            false,
        )
        .await
        .unwrap();
        assert!(
            st.protected_writes().human_only_tables.is_empty(),
            "protected_writes must be disabled for config:\n{body}"
        );
    }

    for (idx, bad_body) in [
        "[plugins]\nprotected_writes = \"false\"\n",
        "[plugins.protected_writes]\nunknown_key = true\n",
    ]
    .iter()
    .enumerate()
    {
        let db_path = tmp.path().join(format!("pw_bad_{idx}.db"));
        let backend: Arc<dyn StoreBackend> = Arc::new(SqliteBackend::open(&db_path).unwrap());
        let cfg_path = tmp.path().join(format!("pw_bad_{idx}.toml"));
        fs::write(&cfg_path, bad_body).unwrap();
        let auth = StoreServerAuth::unarmed();
        let err = match build_authoritative_store(
            db_path.to_string_lossy().into_owned(),
            backend,
            None,
            &auth,
            cfg_path.to_str(),
            false,
        )
        .await
        {
            Ok(_) => panic!("expected malformed protected_writes config to fail closed:\n{bad_body}"),
            Err(e) => e,
        };
        assert!(err.contains("protected_writes"), "unexpected error: {err}");
    }
}

#[cfg(unix)]
#[test]
fn unix_store_daemon_self_exits_when_tempdir_removed() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("store.db.sock");
    let mut child = std::process::Command::new(store_bin_path())
        .args(["--listen", &sock.to_string_lossy()])
        .env("IMP_DIE_WITH_PARENT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn impromptu-store --listen");

    let ready_dl = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < ready_dl {
        if sock.exists() && std::os::unix::net::UnixStream::connect(&sock).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if std::os::unix::net::UnixStream::connect(&sock).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("store daemon did not start listening on {}", sock.display());
    }

    // Dropping the TempDir deletes the socket while IMP_DIE_WITH_PARENT=0.
    drop(dir);

    let exit_dl = std::time::Instant::now() + Duration::from_secs(4);
    let mut status = None;
    while std::time::Instant::now() < exit_dl {
        if let Ok(Some(st)) = child.try_wait() {
            status = Some(st);
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if status.is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let st = status.expect("detached store daemon must self-exit after tempdir/socket removal");
    assert!(st.success(), "expected clean exit on socket removal, got {st}");
}

#[cfg(unix)]
#[tokio::test]
async fn unix_store_server_self_exits_on_socket_replacement_preserving_replacement_files() {
    use impromptu_store::{
        resolve_shared_store_pid_path, run_unix_store_server_with_opts, socket_admin_token_path,
        MemoryStoreServerOpener, UnixStoreServerOpts,
    };

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("replace.db.sock");
    let pid_path = resolve_shared_store_pid_path(&sock);
    let tok_path = socket_admin_token_path(&sock);
    let opts = UnixStoreServerOpts {
        watch_interval: Duration::from_millis(25),
        idle_timeout: None,
    };

    let sock1 = sock.clone();
    let srv1 = tokio::spawn(async move {
        run_unix_store_server_with_opts(
            "store-test",
            Some("0.1.0"),
            Arc::new(MemoryStoreServerOpener),
            &sock1,
            opts,
        )
        .await
    });
    async fn wait_ready(p: &Path) {
        let dl = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < dl {
            if p.exists() && tokio::net::UnixStream::connect(p).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("socket {} did not become ready", p.display());
    }
    wait_ready(&sock).await;
    let tok_before = fs::read(&tok_path).expect("admin token created by srv1");

    // Atomically replace the socket path with a new listener inode (no unlink->bind race window).
    let staged_sock = dir.path().join("replace.staged.sock");
    let replacement = tokio::net::UnixListener::bind(&staged_sock).expect("bind replacement");
    fs::rename(&staged_sock, &sock).expect("atomic socket rename");

    let res1 = tokio::time::timeout(Duration::from_secs(2), srv1)
        .await
        .expect("superseded srv1 must self-exit")
        .expect("srv1 join");
    assert!(res1.is_ok(), "srv1 returned error: {res1:?}");

    // srv1's SocketCleanup must NOT unlink the replacement socket, pid file, or shared token file.
    assert!(
        tokio::net::UnixStream::connect(&sock).await.is_ok(),
        "replacement socket must remain active after srv1 exits"
    );
    assert!(pid_path.exists(), "replacement pid file must remain after srv1 exits");
    assert_eq!(
        fs::read(&tok_path).expect("token file must remain after srv1 exits"),
        tok_before
    );
    drop(replacement);

    // Unlinking an unreplaced server's socket exits cleanly and removes its own pid and token files.
    let sock2 = dir.path().join("unlink.db.sock");
    let pid_path2 = resolve_shared_store_pid_path(&sock2);
    let tok_path2 = socket_admin_token_path(&sock2);
    let sock2_srv = sock2.clone();
    let srv2 = tokio::spawn(async move {
        run_unix_store_server_with_opts(
            "store-test",
            Some("0.1.0"),
            Arc::new(MemoryStoreServerOpener),
            &sock2_srv,
            opts,
        )
        .await
    });
    wait_ready(&sock2).await;
    assert!(pid_path2.exists() && tok_path2.exists());
    fs::remove_file(&sock2).unwrap();
    let res2 = tokio::time::timeout(Duration::from_secs(2), srv2)
        .await
        .expect("srv2 must self-exit on unlink")
        .expect("srv2 join");
    assert!(res2.is_ok(), "srv2 returned error: {res2:?}");
    assert!(!pid_path2.exists(), "srv2 should remove its own pid file on exit");
    assert!(!tok_path2.exists(), "srv2 should remove its own created token file on exit");
}

#[cfg(unix)]
#[tokio::test]
async fn unix_store_server_idle_timeout_waits_for_all_clients_to_disconnect() {
    use impromptu_store::{
        run_unix_store_server_with_opts, MemoryStoreServerOpener, UnixStoreServerOpts,
    };

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("idle.db.sock");
    let opts = UnixStoreServerOpts {
        watch_interval: Duration::from_millis(20),
        idle_timeout: Some(Duration::from_millis(150)),
    };
    let sock_srv = sock.clone();
    let srv = tokio::spawn(async move {
        run_unix_store_server_with_opts(
            "store-test",
            Some("0.1.0"),
            Arc::new(MemoryStoreServerOpener),
            &sock_srv,
            opts,
        )
        .await
    });
    let dl = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < dl && !sock.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let c1 = tokio::net::UnixStream::connect(&sock).await.expect("connect c1");
    let c2 = tokio::net::UnixStream::connect(&sock).await.expect("connect c2");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!srv.is_finished(), "server must stay alive while clients are connected");

    // Single client disconnecting must not stop a multi-client shared server.
    drop(c1);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!srv.is_finished(), "server must stay alive while c2 remains connected");

    drop(c2);
    let res = tokio::time::timeout(Duration::from_secs(2), srv)
        .await
        .expect("server must exit after idle_timeout with zero clients")
        .expect("srv join");
    assert!(res.is_ok(), "idle exit failed: {res:?}");
    assert!(!sock.exists(), "socket should be removed on clean idle exit");
}

#[cfg(unix)]
#[tokio::test]
async fn unix_store_server_skips_registry_and_default_store_on_empty_probes() {
    use impromptu_store::{
        run_unix_store_server_with_opts, MemoryStoreServerOpener, UnixStoreServerOpts,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::AsyncWriteExt;

    struct CountingDefaultOpener {
        calls: Arc<AtomicUsize>,
        fail: Arc<AtomicBool>,
    }
    impl StoreServerOpener for CountingDefaultOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            MemoryStoreServerOpener.open(params)
        }
        fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(RpcError::new(
                    RpcErrorCode::InternalError,
                    "simulated default_store failure",
                ));
            }
            Ok(None)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("probe.db.sock");
    let calls = Arc::new(AtomicUsize::new(0));
    let fail = Arc::new(AtomicBool::new(false));
    let opener = Arc::new(CountingDefaultOpener {
        calls: Arc::clone(&calls),
        fail: Arc::clone(&fail),
    });
    let opts = UnixStoreServerOpts {
        watch_interval: Duration::from_millis(20),
        idle_timeout: None,
    };
    let sock_srv = sock.clone();
    let srv = tokio::spawn(async move {
        run_unix_store_server_with_opts("store-test", Some("0.1.0"), opener, &sock_srv, opts).await
    });
    // Connect-and-close liveness probes (0 bytes sent) must not invoke `default_store()`,
    // even while an idle client holds an open connection without sending data.
    let dl = tokio::time::Instant::now() + Duration::from_secs(3);
    let idle_client = loop {
        match tokio::net::UnixStream::connect(&sock).await {
            Ok(s) => break s,
            Err(_) if tokio::time::Instant::now() < dl => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => panic!("socket {} did not become ready: {e}", sock.display()),
        }
    };
    for _ in 0..5 {
        let probe = tokio::net::UnixStream::connect(&sock).await.expect("connect probe");
        drop(probe);
    }

    // A real client sending its first frame is served intact (no peeked bytes lost) and triggers
    // `default_store()` exactly once (also flushing prior queued accepts on the listener).
    let stream = tokio::net::UnixStream::connect(&sock).await.expect("connect rpc client");
    let (r, w) = stream.into_split();
    let peer = RpcPeer::spawn(BufReader::new(r), w, RpcRegistry::new());
    let specs = peer.discover_remote(Duration::from_secs(5)).await.expect("discover_remote");
    assert!(!specs.is_empty(), "expected advertised store RPC methods");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "only the client that sent data should trigger default_store()"
    );
    peer.close();
    peer.wait_closed().await;

    // A `default_store()` failure on a client that sends bytes still propagates from the server
    // after clean shutdown (including cancelling the parked idle client and removing the socket).
    fail.store(true, Ordering::SeqCst);
    let probe_while_failing = tokio::net::UnixStream::connect(&sock).await.expect("probe");
    drop(probe_while_failing);
    let mut bad = tokio::net::UnixStream::connect(&sock).await.expect("connect failing client");
    bad.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"rpc/methods\"}\n")
        .await
        .expect("write frame");
    let res = tokio::time::timeout(Duration::from_secs(5), srv)
        .await
        .expect("server must exit on default_store error")
        .expect("srv join");
    let err = res.expect_err("expected default_store error to propagate");
    assert!(err.contains("simulated default_store failure"), "unexpected error: {err}");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "failing probe must not have called default_store");
    assert!(!sock.exists(), "socket should be removed on error shutdown");
    drop(idle_client);
}

#[cfg(target_os = "linux")]
#[test]
fn ensure_store_daemon_survives_client_disconnect_and_dies_on_parent_sigkill() {
    use impromptu_store::{
        ensure_store_daemon, resolve_shared_store_pid_path, resolve_shared_store_socket_path,
    };
    const HELPER_ENV: &str = "IMP_TEST_STORE_DAEMON_PARENT_DIR";
    if let Ok(raw_dir) = std::env::var(HELPER_ENV) {
        let dir = PathBuf::from(raw_dir);
        let sock = resolve_shared_store_socket_path(&dir.join("parent_bound.db"));
        let bin = store_bin_path();
        let ep = ensure_store_daemon(Some(&bin), None, &sock).expect("ensure_store_daemon");
        assert!(ep.spawned);
        let pid = ep.pid.expect("daemon pid");
        fs::write(dir.join("daemon.pid"), format!("{pid}\n")).expect("write daemon.pid");
        std::thread::sleep(Duration::from_secs(60));
        return;
    }

    let is_running = |pid: u32| -> bool {
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        if nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None).is_err() {
            return false;
        }
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some((_, rest)) = stat.rsplit_once(')') {
                if rest.trim_start().starts_with('Z') {
                    return false;
                }
            }
        }
        true
    };

    let dir = tempfile::tempdir().unwrap();
    let sock = resolve_shared_store_socket_path(&dir.path().join("parent_bound.db"));
    let _reaper = SocketPidReaper(sock.clone());
    let ready = dir.path().join("daemon.pid");

    let mut parent = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ensure_store_daemon_survives_client_disconnect_and_dies_on_parent_sigkill",
            "--nocapture",
        ])
        .env(HELPER_ENV, dir.path())
        .spawn()
        .expect("spawn helper parent");

    let dl = std::time::Instant::now() + Duration::from_secs(8);
    let mut daemon_pid = None;
    while std::time::Instant::now() < dl {
        if let Ok(s) = fs::read_to_string(&ready) {
            if s.ends_with('\n') {
                daemon_pid = s.trim().parse::<u32>().ok();
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let Some(daemon_pid) = daemon_pid else {
        let _ = parent.kill();
        let _ = parent.wait();
        panic!("timed out waiting for helper parent to spawn store daemon");
    };

    // An independent client reusing and disconnecting must NOT kill the daemon while parent lives.
    let reused = ensure_store_daemon(Some(&store_bin_path()), None, &sock).expect("reuse daemon");
    assert!(!reused.spawned);
    assert_eq!(reused.pid, Some(daemon_pid));
    let conn = std::os::unix::net::UnixStream::connect(&sock).expect("connect client");
    drop(conn);
    std::thread::sleep(Duration::from_millis(100));
    assert!(is_running(daemon_pid), "daemon must survive independent client disconnect");

    // Abruptly killing the spawning parent must terminate the auto-spawned store daemon.
    parent.kill().expect("SIGKILL helper parent");
    let _ = parent.wait();

    let exit_dl = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < exit_dl && is_running(daemon_pid) {
        std::thread::sleep(Duration::from_millis(20));
    }
    if is_running(daemon_pid) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(daemon_pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        panic!("store daemon pid={daemon_pid} stayed alive after spawning parent SIGKILL");
    }
    assert!(!sock.exists(), "store socket should be cleaned up on PDEATHSIG SIGTERM");
    assert!(
        !resolve_shared_store_pid_path(&sock).exists(),
        "store pid file should be cleaned up on PDEATHSIG SIGTERM"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_store_sync_meta_snapshot_patch_node_op_dedupe_and_two_phase_ops_parity() {
    use impromptu_store::{
        sha256_hex_json, CommitMeta, OpCompletion, OpReserveResult, OpStatusKind,
    };

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("rpc_sync_parity.db");
    let open_params = || StoreOpenParams {
        target: db.to_string_lossy().into(),
        scope: None,
        poll_ms: None,
        config_path: None,
        read_only: false,
    };
    let rpc = RpcStoreBackend::connect_stdio(&store_bin_path(), &[], &[], open_params()).unwrap();
    let store = Store::from_backend(Arc::new(rpc));

    let meta0 = store.sync_meta().unwrap();
    assert_eq!(meta0.store_uid.len(), 32);
    assert_eq!((meta0.schema_version, meta0.head_seq, meta0.events_floor_seq), (1, 0, 0));

    let mut sub = store.subscribe_all().unwrap();
    let alice = cal("human:alice");
    let bob = cal("agent:bob");

    // 1. Create-if-absent PatchNode + client_op_id dedupe over OOP RpcStoreBackend.
    let pre0 = [Precondition::NodeVersion { id: "item-1".into(), expected: 0 }];
    let ops0 = [CommitOp::PatchNode {
        id: "item-1".into(),
        patch: json!({ "title": "Init", "keep": 7, "remove": "soon" }),
        actor: alice.principal.clone(),
    }];
    let c1 = store
        .commit_with_meta(&alice, &pre0, &ops0, CommitMeta::with_client_op_id("rpc-op-1"))
        .unwrap();
    assert!(!c1.deduped);
    assert_eq!(c1.head_seq, 1);
    assert_eq!(c1.client_op_id.as_deref(), Some("rpc-op-1"));
    assert_eq!(c1.events[0].client_op_id.as_deref(), Some("rpc-op-1"));

    // Watch stream delivers client_op_id echo on the pushed event.
    let notif = recv_2s(&mut sub).await;
    assert_eq!(notif.head_seq, 1);
    let watched = store.events_since(0, Some(10)).unwrap();
    assert_eq!(watched.len(), 1);
    assert_eq!(watched[0].client_op_id.as_deref(), Some("rpc-op-1"));

    // Retry with identical (caller, client_op_id, pre0, ops0) returns original seq and appends 0.
    let c1_retry = store
        .commit_with_meta(&alice, &pre0, &ops0, CommitMeta::with_client_op_id("rpc-op-1"))
        .unwrap();
    assert!(c1_retry.deduped);
    assert_eq!(c1_retry.head_seq, 1);
    assert_eq!(store.head_seq().unwrap(), 1);

    // Payload mismatch under same (caller, client_op_id) round-trips IdempotencyConflict cleanly.
    let mismatch = store
        .commit_with_meta(
            &alice,
            &[],
            &[CommitOp::PatchNode {
                id: "item-1".into(),
                patch: json!({ "title": "Tampered" }),
                actor: alice.principal.clone(),
            }],
            CommitMeta::with_client_op_id("rpc-op-1"),
        )
        .unwrap_err();
    assert!(matches!(mismatch, CommitError::IdempotencyConflict(_)), "got {mismatch:?}");

    // Cross-caller isolation: Bob reuses "rpc-op-1" without colliding and cannot see Alice's op.
    assert!(store.op_status(&bob, "rpc-op-1", "boot-1").unwrap().is_none());
    let c_bob = store
        .commit_with_meta(
            &bob,
            &[Precondition::NodeVersion { id: "item-bob".into(), expected: 0 }],
            &[CommitOp::PutNode {
                id: Some("item-bob".into()),
                tags: vec!["note".into()],
                owner: bob.principal.clone(),
                body: json!({ "who": "bob" }),
            }],
            CommitMeta::with_client_op_id("rpc-op-1"),
        )
        .unwrap();
    assert_eq!(c_bob.head_seq, 2);

    // PatchNode merge + null deletion + CAS conflict + atomic snapshot + floor pruning over RPC.
    let c_patch = store
        .commit_with_meta(
            &alice,
            &[Precondition::NodeVersion { id: "item-1".into(), expected: 1 }],
            &[CommitOp::PatchNode {
                id: "item-1".into(),
                patch: json!({ "title": "Updated", "remove": null }),
                actor: alice.principal.clone(),
            }],
            CommitMeta::with_client_op_id("rpc-op-2"),
        )
        .unwrap();
    assert_eq!(c_patch.head_seq, 3);
    assert_eq!(c_patch.nodes[0].version, 2);
    assert_eq!(c_patch.nodes[0].body, json!({ "title": "Updated", "keep": 7 }));

    let snap = store
        .read_snapshot(vec![
            StoreRead::Node { id: "item-1".into() },
            StoreRead::Node { id: "item-bob".into() },
        ])
        .unwrap();
    assert_eq!((snap.store_uid.as_str(), snap.seq, snap.events_floor_seq), (meta0.store_uid.as_str(), 3, 0));
    assert_eq!(snap.results.len(), 2);

    assert_eq!(store.prune_events_through(2).unwrap(), 2);
    let meta1 = store.sync_meta().unwrap();
    assert_eq!(
        (meta1.store_uid.as_str(), meta1.head_seq, meta1.events_floor_seq),
        (meta0.store_uid.as_str(), 3, 2)
    );

    // 2. Two-phase leased op reservation: live cross-boot Pending, renew_op, and expired Unknown.
    let req_hash = sha256_hex_json(&json!({ "op": "webhook" }));
    assert_eq!(
        store.reserve_op(&alice, "rpc-oneway-live", "boot-1", &req_hash).unwrap(),
        OpReserveResult::Reserved
    );
    assert_eq!(
        store.op_status(&alice, "rpc-oneway-live", "boot-1").unwrap().unwrap().status,
        OpStatusKind::Pending
    );
    assert_eq!(
        store.op_status(&alice, "rpc-oneway-live", "boot-2").unwrap().unwrap().status,
        OpStatusKind::Pending
    );
    assert!(matches!(
        store.reserve_op(&alice, "rpc-oneway-live", "boot-2", &req_hash).unwrap(),
        OpReserveResult::Existing { record } if record.status == OpStatusKind::Pending
    ));
    assert!(matches!(
        store.renew_op(&alice, "rpc-oneway-live", "boot-2"),
        Err(CommitError::IdempotencyConflict(_))
    ));
    assert_eq!(
        store.renew_op(&alice, "rpc-oneway-live", "boot-1").unwrap().status,
        OpStatusKind::Pending
    );
    let past_ms = store
        .backend()
        .now_ms()
        .saturating_sub(impromptu_store::OP_DEDUPE_LEASE_TTL_MS + 1_000);
    let past_store = Store::from_backend(Arc::new(
        impromptu_store::SqliteBackend::open(&db)
            .unwrap()
            .with_clock(Arc::new(move || past_ms)),
    ));
    assert_eq!(
        past_store.reserve_op(&alice, "rpc-oneway-1", "boot-1", &req_hash).unwrap(),
        OpReserveResult::Reserved
    );
    drop(past_store);
    assert_eq!(
        store.op_status(&alice, "rpc-oneway-1", "boot-2").unwrap().unwrap().status,
        OpStatusKind::Unknown
    );
    assert!(matches!(
        store.reserve_op(&alice, "rpc-oneway-1", "boot-2", &req_hash).unwrap(),
        OpReserveResult::Existing { record } if record.status == OpStatusKind::Unknown
    ));

    assert_eq!(
        store.reserve_op(&alice, "rpc-oneway-2", "boot-2", &req_hash).unwrap(),
        OpReserveResult::Reserved
    );
    let done = store
        .complete_op(
            &alice,
            "rpc-oneway-2",
            "boot-2",
            OpCompletion::Committed { seq: Some(3), outcome: json!({ "ok": true }) },
        )
        .unwrap();
    assert_eq!((done.status, done.seq), (OpStatusKind::Committed, Some(3)));
    assert_eq!(
        store.op_status(&alice, "rpc-oneway-2", "boot-3").unwrap().unwrap().status,
        OpStatusKind::Committed
    );
    drop(store);

    // 3. Reopen the same SQLite DB via standalone OOP `impromptu-store` binary: store_uid,
    //    events_floor_seq, op_dedupe idempotency, and crashed one-way Unknown survive across process.
    let oop = Store::from_backend(Arc::new(
        RpcStoreBackend::connect_stdio(&store_bin_path(), &[], &[], open_params()).unwrap(),
    ));
    let meta2 = oop.sync_meta().unwrap();
    assert_eq!((meta2.store_uid, meta2.head_seq, meta2.events_floor_seq), (meta1.store_uid, 3, 2));
    let oop_retry = oop
        .commit_with_meta(&alice, &pre0, &ops0, CommitMeta::with_client_op_id("rpc-op-1"))
        .unwrap();
    assert!(oop_retry.deduped);
    assert_eq!(oop_retry.head_seq, 1);
    assert_eq!(oop.head_seq().unwrap(), 3);
    assert_eq!(
        oop.op_status(&alice, "rpc-oneway-1", "boot-oop").unwrap().unwrap().status,
        OpStatusKind::Unknown
    );
    assert_eq!(
        oop.op_status(&alice, "rpc-oneway-live", "boot-oop").unwrap().unwrap().status,
        OpStatusKind::Pending
    );
}

#[cfg(feature = "sqlite")]
#[test]
fn r1_op_dedupe_builtin_table_isolation_domain_separation_and_atomic_sync_meta() {
    use impromptu_core::plugin::is_reserved_core_table;
    use impromptu_store::{
        mint_principal_token_for_socket, sha256_hex_json, socket_admin_token_path,
        validate_client_op_id, Caller, ColSpec, ColType, CommitError, CommitMeta, OpCompletion,
        OpReserveResult, OpStatusKind, SqlVal, SqliteBackend, StoreOpenParams, TableQuery,
        TableSpec,
    };

    // 1. P0: `op_dedupe`, `store_meta`, and all built-in tables (case-insensitive) are rejected by
    //    `is_reserved_core_table`, `ensure_table_spec`, `try_read_table_spec`, `TableQuery`,
    //    `TableDelete`, and `drop_table` — including by restricted RPC sessions.
    for reserved in ["op_dedupe", "OP_DEDUPE", "store_meta", "STORE_META", "nodes", "events"] {
        assert!(is_reserved_core_table(reserved), "{reserved} must be reserved");
    }
    assert!(validate_client_op_id(".").is_err());
    assert!(validate_client_op_id("..").is_err());

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("r1_guard.db");
    let sock = dir.path().join("r1_guard.sock");
    let mut daemon_cmd = std::process::Command::new(store_bin_path());
    daemon_cmd
        .arg("--listen")
        .arg(&sock)
        .env("IMP_DIE_WITH_PARENT", "1")
        .env("IMP_STORE_TARGET", &db)
        .env_remove("IMP_STORE_ADMIN_TOKEN")
        .env_remove("IMP_STORE_AUTH_TOKEN");
    let mut daemon = TestChildGroup::spawn(daemon_cmd)
        .expect("spawn impromptu-store --listen");
    let tok_path = socket_admin_token_path(&sock);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !sock.exists() || !tok_path.exists() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for store daemon");
        std::thread::sleep(Duration::from_millis(10));
    }
    let bob_tok = mint_principal_token_for_socket(Some(&sock), None, "agent:bob").unwrap();

    let open = StoreOpenParams {
        target: db.to_string_lossy().into_owned(),
        ..StoreOpenParams::default()
    };
    let admin = Store::from_backend(Arc::new(
        RpcStoreBackend::connect_unix(&sock, open.clone()).unwrap(),
    ));
    let bob_rpc = Arc::new(
        RpcStoreBackend::connect_unix_with_token(&sock, Some(bob_tok), open).unwrap(),
    );
    let bob = Store::from_backend(bob_rpc.clone());

    let alice = Caller::human("alice").unwrap();
    let bob_caller = Caller::agent("bob").unwrap();
    let ops = vec![CommitOp::PutNode {
        id: Some("doc:secret".into()),
        tags: vec!["doc".into()],
        owner: alice.principal.clone(),
        body: json!({ "secret": "alice-only" }),
    }];
    let c1 = admin
        .commit_with_meta(&alice, &[], &ops, CommitMeta::with_client_op_id("alice-op"))
        .unwrap();
    assert!(!c1.outcome_truncated);
    let rhash = sha256_hex_json(&json!({ "action": "deploy" }));
    assert_eq!(
        admin.reserve_op(&alice, "alice-oneway", "boot-a", &rhash).unwrap(),
        OpReserveResult::Reserved
    );

    let spoof_op_dedupe = TableSpec {
        name: "op_dedupe".into(),
        primary_key: "caller".into(),
        versioned: false,
        columns: vec![
            ColSpec { name: "caller".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "client_op_id".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "status".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "outcome_json".into(), ty: ColType::Text, nullable: true },
        ],
        indexes: vec![],
    };
    let spoof_store_meta = TableSpec {
        name: "store_meta".into(),
        primary_key: "key".into(),
        versioned: false,
        columns: vec![
            ColSpec { name: "key".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "value".into(), ty: ColType::Text, nullable: false },
        ],
        indexes: vec![],
    };
    for spec in [&spoof_op_dedupe, &spoof_store_meta] {
        assert!(spec.validate().is_err(), "{} must fail TableSpec::validate", spec.name);
        assert!(
            bob_rpc
                .try_read_table_spec(
                    spec,
                    StoreRead::TableQuery {
                        table: spec.name.clone(),
                        query: TableQuery::default(),
                    },
                )
                .is_err(),
            "try_read_table_spec must reject {}",
            spec.name
        );
        assert!(
            bob_rpc.ensure_table_spec(spec).is_err(),
            "ensure_table_spec must reject {}",
            spec.name
        );
        assert!(
            bob_rpc
                .read(StoreRead::TableQuery {
                    table: spec.name.clone(),
                    query: TableQuery::default(),
                })
                .is_err(),
            "TableQuery must reject {}",
            spec.name
        );
        assert!(
            bob.commit_as(
                &bob_caller,
                &[],
                &[CommitOp::TableDelete {
                    table: spec.name.clone(),
                    pk: SqlVal::Text("human:alice".into()),
                    actor: bob_caller.principal.clone(),
                    silent: false,
                }],
            )
            .is_err(),
            "TableDelete must reject {}",
            spec.name
        );
    }
    // Alice's committed dedupe and pending one-way reservation remain 100% intact.
    let retry = admin
        .commit_with_meta(&alice, &[], &ops, CommitMeta::with_client_op_id("alice-op"))
        .unwrap();
    assert!(retry.deduped);
    assert_eq!(retry.head_seq, c1.head_seq);
    assert_eq!(
        admin.op_status(&alice, "alice-oneway", "boot-a").unwrap().unwrap().status,
        OpStatusKind::Pending
    );
    assert!(admin.op_status(&bob_caller, "alice-op", "boot-a").unwrap().is_none());
    assert!(
        admin.op_status(&bob_caller, "alice-oneway", "boot-a").unwrap().is_none()
    );
    assert!(matches!(
        bob.renew_op(&alice, "alice-oneway", "boot-a"),
        Err(CommitError::PermissionDenied(_))
    ));

    // 2. Domain separation between store commits and 2-phase `boot_id` operations (even on exact
    //    matching request_hash), plus `outcome_truncated` on > 64 KiB commit outcomes.
    let commit_hash = impromptu_store::compute_commit_request_hash(&[], &ops, None);
    assert!(matches!(
        admin.reserve_op(&alice, "alice-op", "boot-a", &commit_hash),
        Err(CommitError::IdempotencyConflict(_))
    ));
    assert_eq!(
        admin.reserve_op(&alice, "two-phase-committed", "boot-a", &commit_hash).unwrap(),
        OpReserveResult::Reserved
    );
    admin
        .complete_op(
            &alice,
            "two-phase-committed",
            "boot-a",
            OpCompletion::Committed { seq: Some(99), outcome: json!({ "custom": true }) },
        )
        .unwrap();
    assert!(matches!(
        admin.commit_with_meta(
            &alice,
            &[],
            &ops,
            CommitMeta {
                client_op_id: Some("two-phase-committed".into()),
                request_hash: Some(commit_hash),
                delegated_tags: Vec::new(),
                ..Default::default()
            },
        ),
        Err(CommitError::IdempotencyConflict(_))
    ));

    let big = "x".repeat(80 * 1024);
    let big_ops = vec![CommitOp::PutNode {
        id: Some("doc:big".into()),
        tags: vec!["doc".into()],
        owner: alice.principal.clone(),
        body: json!({ "blob": big }),
    }];
    let big_first = admin
        .commit_with_meta(&alice, &[], &big_ops, CommitMeta::with_client_op_id("alice-big"))
        .unwrap();
    assert!(!big_first.outcome_truncated);
    let big_replay = admin
        .commit_with_meta(&alice, &[], &big_ops, CommitMeta::with_client_op_id("alice-big"))
        .unwrap();
    assert!(big_replay.deduped);
    assert!(big_replay.outcome_truncated);
    assert_eq!(big_replay.head_seq, big_first.head_seq);

    drop(bob);
    drop(bob_rpc);
    drop(admin);
    daemon.kill_group();
    let _ = daemon.wait();

    // 3. P1: Concurrent cross-connection `SyncMeta` + `prune_events_through` never regresses
    //    `head_seq` to 0 when all events up to `head_seq` are deleted.
    let writer = Store::from_backend(Arc::new(SqliteBackend::open(&db).unwrap()));
    let reader = Store::from_backend(Arc::new(SqliteBackend::open(&db).unwrap()));
    for i in 0..80u64 {
        writer
            .commit_as(
                &alice,
                &[],
                &[CommitOp::EmitEvent {
                    kind: "sync.tick".into(),
                    target: "node:doc:secret".into(),
                    actor: alice.principal.clone(),
                    payload: json!({ "i": i }),
                }],
            )
            .unwrap();
    }
    let target_head = writer.head_seq().unwrap();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_r = done.clone();
    let reader_th = std::thread::spawn(move || {
        while !done_r.load(std::sync::atomic::Ordering::Acquire) {
            let m = reader.sync_meta().unwrap();
            assert!(
                m.head_seq >= target_head && m.head_seq >= m.events_floor_seq,
                "SyncMeta tore across concurrent prune: {m:?} (expected head_seq >= {target_head})"
            );
            let h = reader.head_seq().unwrap();
            assert!(
                h >= target_head,
                "HeadSeq tore across concurrent prune: {h} < {target_head}"
            );
        }
    });
    for step in (1..=target_head).step_by(3) {
        writer.prune_events_through(step).unwrap();
    }
    writer.prune_events_through(target_head).unwrap();
    done.store(true, std::sync::atomic::Ordering::Release);
    reader_th.join().unwrap();
    let end = writer.sync_meta().unwrap();
    assert_eq!((end.head_seq, end.events_floor_seq), (target_head, target_head));
}

#[cfg(unix)]
#[test]
fn auto_discovered_dying_socket_falls_back_to_local_while_explicit_and_auth_fail_closed() {
    use impromptu_store::{
        ensure_store_daemon, read_admin_token_env, resolve_shared_store_socket_path,
        socket_admin_token_path, write_admin_token_file, Caller, RpcStoreOpener, StoreOpener,
        StoreTarget, STORE_SOCKET_ENV,
    };
    use std::os::unix::net::UnixListener;
    use std::time::Instant;

    assert!(
        read_admin_token_env().is_none(),
        "test expects IMP_STORE_ADMIN_TOKEN unset so <sock>.token sidecar is exercised"
    );
    assert!(
        std::env::var_os(STORE_SOCKET_ENV).is_none(),
        "test expects {STORE_SOCKET_ENV} unset so auto-discovery is exercised"
    );

    let bin = store_bin_path();
    let dir = tempfile::tempdir().unwrap();

    // (a) Auto-discovered shared socket accepts the probe and `connect_unix`, then dies during
    //     `rpc/methods` (leaving a stale socket file on disk, just like a SIGKILLed daemon).
    //     `RpcStoreOpener::open` must fall back to the local backend promptly without stalling
    //     in the ~20.2s reconnect loop.
    let db_a = dir.path().join("dying_auto.db");
    let sock_a = resolve_shared_store_socket_path(&db_a);
    if let Some(parent) = sock_a.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let _ = fs::remove_file(&sock_a);
    let _reaper_a = SocketPidReaper(sock_a.clone());
    let listener_a = UnixListener::bind(&sock_a).unwrap();
    let dying_a = std::thread::spawn(move || {
        // 1. `active_shared_socket_for_db` probe.
        let (probe, _) = listener_a.accept().unwrap();
        drop(probe);
        // 2. `connect_unix_checked` dial: close listener before stream so the socket is already
        //    refusing new connections when the client observes EOF.
        let (conn, _) = listener_a.accept().unwrap();
        drop(listener_a);
        drop(conn);
    });
    let t0 = Instant::now();
    let opener_a = RpcStoreOpener::default().with_store_bin(&bin);
    let store_a = opener_a
        .open(&StoreTarget::Sqlite(db_a.clone()))
        .expect("auto-discovered dying socket must fall back to local backend");
    let elapsed_a = t0.elapsed();
    assert!(
        elapsed_a < Duration::from_secs(10),
        "fallback stalled unexpectedly: {elapsed_a:?}"
    );
    dying_a.join().unwrap();
    let caller = Caller::new("human:alice");
    store_a
        .commit_as(
            &caller,
            &[],
            &[CommitOp::EmitEvent {
                kind: "fallback.ok".into(),
                target: "node:test:a".into(),
                actor: caller.principal.clone(),
                payload: json!({}),
            }],
        )
        .unwrap();
    assert!(store_a.head_seq().unwrap() >= 1);
    drop(store_a);
    let _ = fs::remove_file(&sock_a);

    // (b) Explicitly configured `with_store_socket` MUST fail closed on the same dying socket.
    let db_b = dir.path().join("dying_explicit.db");
    let sock_b = resolve_shared_store_socket_path(&db_b);
    if let Some(parent) = sock_b.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let _ = fs::remove_file(&sock_b);
    let _reaper_b = SocketPidReaper(sock_b.clone());
    let listener_b = UnixListener::bind(&sock_b).unwrap();
    let dying_b = std::thread::spawn(move || {
        let (conn, _) = listener_b.accept().unwrap();
        drop(listener_b);
        drop(conn);
    });
    let opener_b = RpcStoreOpener::default().with_store_bin(&bin).with_store_socket(&sock_b);
    let err_b = opener_b
        .open(&StoreTarget::Sqlite(db_b))
        .expect_err("explicit store socket must fail closed on disconnect");
    assert!(err_b.contains("rpc/methods"), "unexpected explicit-socket error: {err_b}");
    dying_b.join().unwrap();
    let _ = fs::remove_file(&sock_b);

    // (c) Live auto-discovered daemon rejecting `plugin/hello` auth (`Forbidden`) MUST fail closed
    //     and never silently fall back to a local backend.
    let db_c = dir.path().join("auth_reject.db");
    let sock_c = resolve_shared_store_socket_path(&db_c);
    let tok_c = socket_admin_token_path(&sock_c);
    let _reaper_c = SocketPidReaper(sock_c.clone());
    let _ep = ensure_store_daemon(Some(&bin), None, &sock_c).expect("start daemon");
    let wrong_secret = [0xA5u8; 32];
    write_admin_token_file(&tok_c, &wrong_secret).expect("overwrite token sidecar");
    let opener_c = RpcStoreOpener::default().with_store_bin(&bin);
    let err_c = opener_c
        .open(&StoreTarget::Sqlite(db_c))
        .expect_err("auth rejection on auto-discovered socket must fail closed");
    assert!(
        err_c.contains("invalid store auth_token"),
        "expected auth rejection error, got: {err_c}"
    );
}

#[test]
fn store_hooks_drop_releases_backend_synchronously() {
    use impromptu_core::{Context, Func, Output};
    use impromptu_store::{Caller, SqliteBackend, StoreHooks};

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sync_drop.db");
    let backend: Arc<dyn StoreBackend> = Arc::new(SqliteBackend::open(&db).unwrap());
    let weak = Arc::downgrade(&backend);

    let mut ctx = Context::new();
    ctx.func(
        Func::on("test_cron_sub", ["cron.tick"], |_inp, _state| async move {
            Ok(Output::default())
        })
        .with_meta_field("scope", json!("store")),
    );
    let hooks = StoreHooks::new("sync-drop", Arc::clone(&backend), ctx).unwrap();
    assert!(hooks.has_subscribers("cron.tick"));
    let store = Store::from_backend_unhooked(backend).with_hooks(hooks);
    store.start_periodic_cron_tick(Duration::from_secs(3600), None);

    let caller = Caller::new("human:alice");
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::EmitEvent {
                kind: "drop.check".into(),
                target: "node:test:drop".into(),
                actor: caller.principal.clone(),
                payload: json!({}),
            }],
        )
        .unwrap();

    assert_eq!(
        weak.strong_count(),
        1,
        "commit_sync retained a strong Arc<dyn StoreBackend> after returning"
    );
    store.replay_after_cursor_sync().unwrap();

    // Neither `run_after_worker`, the sync bridges, nor the parked `cron.tick` loop may retain a
    // strong `Arc` to the backend past `drop(store)` (which would defer SQLite close/WAL
    // checkpoint asynchronously).
    drop(store);
    assert!(
        weak.upgrade().is_none(),
        "StoreHooks background tasks retained a strong Arc<dyn StoreBackend> after drop(store)"
    );
    let wal = dir.path().join("sync_drop.db-wal");
    assert!(!wal.exists(), "expected SQLite WAL sidecar checkpointed and removed on drop");
}

#[tokio::test]
async fn r1_armed_store_read_scoping_isolates_cross_agent_private_nodes_tables_events_files_and_siblings() {
    use impromptu_core::plugin::{
        HelloParams, HelloReply, ToolCallParams, METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL,
    };
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::rpc::{
        StoreFileActionParams, StoreIncomingTreeParams, StoreOpenParams, StoreOpenResult,
        StoreOpenSiblingParams, StoreOpenSiblingResult, StoreReadParams, StoreTaggedPageParams,
        StoreTryReadTableParams, StoreWatchEnded, StoreWatchParams, METHOD_STORE_FILE_ACTION,
        METHOD_STORE_INCOMING_TREE, METHOD_STORE_OPEN, METHOD_STORE_OPEN_SIBLING,
        METHOD_STORE_READ, METHOD_STORE_TAGGED_PAGE, METHOD_STORE_TRY_READ_TABLE,
        METHOD_STORE_WATCH,
    };
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, SharedStoreOpener, SqliteStoreOpener, StoreServerAuth,
    };
    use impromptu_store::{
        mint_store_auth_token, open_sqlite_store, Caller, ColDef, ColSpec, ColType, CommitOp,
        IncomingTreeQuery, NodePutReq, SqlVal, StoreFileAction, StoreRead, StoreReadResult,
        TableQuery, TableSchema, TableSpec, TaggedPageQuery,
    };
    use serde_json::Value;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("main.db");
    let other_db = tmp.path().join("other_secret.db");
    let telemetry_db = tmp.path().join("telemetry.db");
    let _ = open_sqlite_store(&other_db).unwrap();
    let _ = open_sqlite_store(&telemetry_db).unwrap();

    // Seed main store directly as admin/host before starting armed RPC server.
    let seed = open_sqlite_store(&db_path).unwrap();
    let alice = Caller::new("human:alice");
    let w1 = Caller::new("agent:w1");
    let w2 = Caller::new("agent:w2");
    seed.node_put(
        &alice,
        NodePutReq {
            id: Some("shared:note".into()),
            tags: vec!["note".into(), "scope:shared".into()],
            body: json!({"text": "shared-ok"}),
            expected_version: None,
        },
    )
    .unwrap();
    seed.node_put(
        &alice,
        NodePutReq {
            id: Some("owner:secret".into()),
            tags: vec!["note".into(), "visibility:owner_only".into()],
            body: json!({"text": "owner-secret-token"}),
            expected_version: None,
        },
    )
    .unwrap();
    seed.node_put(
        &w1,
        NodePutReq {
            id: Some("w1:private".into()),
            tags: vec!["note".into(), "scope:w1".into(), "visibility:private".into()],
            body: json!({"text": "w1-only"}),
            expected_version: None,
        },
    )
    .unwrap();
    seed.node_put(
        &w2,
        NodePutReq {
            id: Some("w2:private".into()),
            tags: vec!["note".into(), "scope:w2".into(), "visibility:private".into()],
            body: json!({"text": "w2-secret-xyz"}),
            expected_version: None,
        },
    )
    .unwrap();
    seed.commit_as(
        &w2,
        &[],
        &[CommitOp::EmitEvent {
            kind: "agent.secret".into(),
            target: "node:w2:private".into(),
            actor: "agent:w2".into(),
            payload: json!({"secret": "w2-event-leak"}),
        }],
    )
    .unwrap();
    seed.commit_as(
        &alice,
        &[],
        &[CommitOp::EmitEvent {
            kind: "channel.post".into(),
            target: "node:shared:note".into(),
            actor: "human:alice".into(),
            payload: json!({"msg": "public-event"}),
        }],
    )
    .unwrap();
    static DEV_COLS: &[ColDef] = &[ColDef::new("id", ColType::Text), ColDef::new("secret", ColType::Text)];
    static DEV_SCHEMA: TableSchema = TableSchema {
        name: "devices",
        primary_key: "id",
        columns: DEV_COLS,
        indexes: &[],
        versioned: false,
    };
    static BN_COLS: &[ColDef] = &[ColDef::new("id", ColType::Text), ColDef::new("title", ColType::Text)];
    static BN_SCHEMA: TableSchema = TableSchema {
        name: "board_notes",
        primary_key: "id",
        columns: BN_COLS,
        indexes: &[],
        versioned: false,
    };
    seed.backend().ensure_table(&DEV_SCHEMA).unwrap();
    seed.backend().ensure_table(&BN_SCHEMA).unwrap();
    seed.commit_as(
        &alice,
        &[],
        &[
            CommitOp::TablePut {
                table: "devices".into(),
                pk: SqlVal::Text("dev-1".into()),
                values: [("secret".into(), SqlVal::Text("auth-cred".into()))].into(),
                actor: "human:alice".into(),
                silent: false,
            },
            CommitOp::TablePut {
                table: "board_notes".into(),
                pk: SqlVal::Text("bn-1".into()),
                values: [("title".into(), SqlVal::Text("hello".into()))].into(),
                actor: "human:alice".into(),
                silent: false,
            },
        ],
    )
    .unwrap();
    seed.file_write("blobs/ok.txt", b"blob-ok", false).unwrap();
    seed.file_write("secrets/host.key", b"super-secret-key", false).unwrap();
    drop(seed);

    let secret = [0x42u8; 32];
    let scope = "read-iso-scope";
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(db_path.to_string_lossy().into_owned());
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();

    let connect_raw = |tok: Option<String>| {
        let opener = opener.clone();
        let auth = auth.clone();
        let shutdown = shutdown.clone();
        async move {
            let (c_io, s_io) = tokio::io::duplex(64 * 1024);
            let (cr, cw) = tokio::io::split(c_io);
            let (sr, sw) = tokio::io::split(s_io);
            let reg = build_store_registry_with_auth(
                "store-iso",
                Some("0.1.0"),
                opener,
                auth,
                shutdown,
            )
            .unwrap();
            tokio::spawn(async move {
                RpcPeer::serve(BufReader::new(sr), sw, reg, None).await;
            });
            let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams {
                        rpc_version: impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                        agent_id: "iso-client".into(),
                        auth_token: tok,
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            peer
        }
    };

    // 1. Unauthenticated client on armed server cannot read nodes, tables, tags, files, siblings, or tools.
    let unauth_peer = connect_raw(None).await;
    let opened_ro: StoreOpenResult = unauth_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                read_only: true,
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    // HeadSeq is allowed, every data-bearing read fails closed with Forbidden.
    let head = unauth_peer
        .call_typed::<_, StoreReadResult>(
            METHOD_STORE_READ,
            &StoreReadParams { store_id: opened_ro.store_id.clone(), req: StoreRead::HeadSeq },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(head, StoreReadResult::HeadSeq(_)));
    for req in [
        StoreRead::Node { id: "shared:note".into() },
        StoreRead::Nodes {
            owner: None,
            tags: vec![],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: Some(10),
        },
        StoreRead::NodeTagEntries { id: None, tag: Some("note".into()), before_ts: None, before_id: None, limit: Some(10) },
        StoreRead::EventsSince { since_seq: 0, limit: Some(10) },
        StoreRead::EventsQuery {
            query: impromptu_store::EventQuery {
                since_seq: 0,
                limit: Some(10),
                ..Default::default()
            },
        },
        StoreRead::TableQuery { table: "board_notes".into(), query: TableQuery::default() },
    ] {
        let err = unauth_peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams { store_id: opened_ro.store_id.clone(), req },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "got {err:?}");
    }
    assert_eq!(
        unauth_peer
            .call_typed::<_, Value>(
                METHOD_STORE_TAGGED_PAGE,
                &StoreTaggedPageParams {
                    store_id: opened_ro.store_id.clone(),
                    req: TaggedPageQuery { tag: "note".into(), ..Default::default() },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert_eq!(
        unauth_peer
            .call_typed::<_, Value>(
                METHOD_STORE_INCOMING_TREE,
                &StoreIncomingTreeParams {
                    store_id: opened_ro.store_id.clone(),
                    req: IncomingTreeQuery { root_id: "shared:note".into(), ..Default::default() },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert_eq!(
        unauth_peer
            .call_typed::<_, Value>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: opened_ro.store_id.clone(),
                    path: "blobs/ok.txt".into(),
                    action: StoreFileAction::Read,
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert_eq!(
        unauth_peer
            .call_typed::<_, Value>(
                METHOD_TOOLS_CALL,
                &ToolCallParams {
                    name: "node_get".into(),
                    args: json!({ "id": "shared:note" }),
                    turn: 1,
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    let watch_err = unauth_peer
        .stream_typed::<StoreWatchParams, StoreEvent, StoreWatchEnded, _>(
            METHOD_STORE_WATCH,
            &StoreWatchParams {
                store_id: opened_ro.store_id.clone(),
                handles: None,
                filter: None,
                since_seq: Some(0),
                poll_ms: None,
            },
            Some(Duration::from_secs(2)),
            None,
            |_| Ok(()),
        )
        .await
        .unwrap_err();
    assert_eq!(watch_err.code, RpcErrorCode::Forbidden.code());

    // 2. Scoped `agent:w1` session: reads own & shared nodes/events/tables/blobs/telemetry.db,
    //    cannot read `w2:private`, `owner:secret`, `devices`, `secrets/host.key`, `other_secret.db`.
    let w1_tok = mint_store_auth_token(&secret, Some(scope), "agent:w1").unwrap();
    let w1_peer = connect_raw(Some(w1_tok)).await;
    let w1_open: StoreOpenResult = w1_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    // Direct node reads: shared + w1 allowed; w2 + owner_only forbidden.
    assert!(matches!(
        w1_peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams {
                    store_id: w1_open.store_id.clone(),
                    req: StoreRead::Node { id: "shared:note".into() },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
        StoreReadResult::Node(Some(_))
    ));
    assert!(matches!(
        w1_peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams {
                    store_id: w1_open.store_id.clone(),
                    req: StoreRead::Node { id: "w1:private".into() },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
        StoreReadResult::Node(Some(_))
    ));
    for forbidden_id in ["w2:private", "owner:secret"] {
        let err = w1_peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams {
                    store_id: w1_open.store_id.clone(),
                    req: StoreRead::Node { id: forbidden_id.into() },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "id={forbidden_id}");
    }

    // List/TaggedPage/Events never leak `w2:private` or `owner:secret`.
    let listed = match w1_peer
        .call_typed::<_, StoreReadResult>(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: w1_open.store_id.clone(),
                req: StoreRead::Nodes {
                    owner: None,
                    tags: vec![],
                    any_tags: vec![],
                    exclude_tags: vec![],
                    order_by: None,
                    limit: Some(50),
                },
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap()
    {
        StoreReadResult::Nodes(ns) => ns,
        other => panic!("unexpected: {other:?}"),
    };
    let listed_ids: Vec<&str> = listed.iter().map(|n| n.id.as_str()).collect();
    assert!(listed_ids.contains(&"shared:note"));
    assert!(listed_ids.contains(&"w1:private"));
    assert!(!listed_ids.contains(&"w2:private"));
    assert!(!listed_ids.contains(&"owner:secret"));

    let tagged: impromptu_store::TaggedPageResult = w1_peer
        .call_typed(
            METHOD_STORE_TAGGED_PAGE,
            &StoreTaggedPageParams {
                store_id: w1_open.store_id.clone(),
                req: TaggedPageQuery { tag: "note".into(), ..Default::default() },
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let tagged_ids: Vec<&str> = tagged.items.iter().map(|i| i.node.id.as_str()).collect();
    assert!(tagged_ids.contains(&"shared:note"));
    assert!(tagged_ids.contains(&"w1:private"));
    assert!(!tagged_ids.contains(&"w2:private"));
    assert!(!tagged_ids.contains(&"owner:secret"));

    let evs = match w1_peer
        .call_typed::<_, StoreReadResult>(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: w1_open.store_id.clone(),
                req: StoreRead::EventsSince { since_seq: 0, limit: Some(50) },
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap()
    {
        StoreReadResult::Events(es) => es,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(evs.iter().all(|e| e.target != "node:w2:private"), "events leaked w2 private event");

    // Restricted tables blocked on both `store/read` and `store/try_read_table`; `board_notes` allowed.
    assert_eq!(
        w1_peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams {
                    store_id: w1_open.store_id.clone(),
                    req: StoreRead::TableQuery {
                        table: "devices".into(),
                        query: TableQuery::default(),
                    },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert_eq!(
        w1_peer
            .call_typed::<_, Value>(
                METHOD_STORE_TRY_READ_TABLE,
                &StoreTryReadTableParams {
                    store_id: w1_open.store_id.clone(),
                    spec: TableSpec {
                        name: "devices".into(),
                        primary_key: "id".into(),
                        columns: vec![ColSpec::new("id", ColType::Text)],
                        indexes: vec![],
                        versioned: false,
                    },
                    req: StoreRead::TableQuery {
                        table: "devices".into(),
                        query: TableQuery::default(),
                    },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert!(matches!(
        w1_peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams {
                    store_id: w1_open.store_id.clone(),
                    req: StoreRead::TableQuery {
                        table: "board_notes".into(),
                        query: TableQuery::default(),
                    },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
        StoreReadResult::TableRows(_)
    ));

    // Store tools (`node_get`) also enforce session read scoping!
    let tool_err = w1_peer
        .call_typed::<_, Value>(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: "node_get".into(),
                args: json!({ "id": "w2:private" }),
                turn: 1,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap_err();
    assert!(tool_err.message.contains("permission denied"), "got {tool_err:?}");

    // Store file reads: `blobs/ok.txt` allowed, `secrets/host.key` denied.
    assert!(w1_peer
        .call_typed::<_, Value>(
            METHOD_STORE_FILE_ACTION,
            &StoreFileActionParams {
                store_id: w1_open.store_id.clone(),
                path: "blobs/ok.txt".into(),
                action: StoreFileAction::Read,
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .is_ok());
    assert_eq!(
        w1_peer
            .call_typed::<_, Value>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: w1_open.store_id.clone(),
                    path: "secrets/host.key".into(),
                    action: StoreFileAction::Read,
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );

    // Sibling DB & cross-target open containment: `telemetry.db` allowed, `other_secret.db` denied!
    assert!(w1_peer
        .call_typed::<_, StoreOpenSiblingResult>(
            METHOD_STORE_OPEN_SIBLING,
            &StoreOpenSiblingParams {
                store_id: w1_open.store_id.clone(),
                filename: "telemetry.db".into(),
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .is_ok());
    assert_eq!(
        w1_peer
            .call_typed::<_, StoreOpenSiblingResult>(
                METHOD_STORE_OPEN_SIBLING,
                &StoreOpenSiblingParams {
                    store_id: w1_open.store_id.clone(),
                    filename: "other_secret.db".into(),
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert_eq!(
        w1_peer
            .call_typed::<_, StoreOpenResult>(
                METHOD_STORE_OPEN,
                &StoreOpenParams {
                    target: other_db.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );

    // Watch stream drops `w2:private` events while delivering `shared:note` events.
    let seen_targets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_c = seen_targets.clone();
    let cancel_w = CancellationToken::new();
    let cancel_wc = cancel_w.clone();
    let w1_watch_peer = w1_peer.clone();
    let w1_store_id = w1_open.store_id.clone();
    let watch_task = tokio::spawn(async move {
        w1_watch_peer
            .stream_typed::<StoreWatchParams, StoreEvent, StoreWatchEnded, _>(
                METHOD_STORE_WATCH,
                &StoreWatchParams {
                    store_id: w1_store_id,
                    handles: None,
                    filter: None,
                    since_seq: Some(0),
                    poll_ms: None,
                },
                None,
                Some(cancel_wc),
                move |ev| {
                    seen_c.lock().unwrap().push(ev.target);
                    Ok(())
                },
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while seen_targets.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel_w.cancel();
    let _ = watch_task.await;
    let targets = seen_targets.lock().unwrap().clone();
    assert!(targets.iter().any(|t| t == "node:shared:note"), "{targets:?}");
    assert!(!targets.iter().any(|t| t == "node:w2:private"), "{targets:?}");

    // 3. `human:alice` session CAN read `visibility:owner_only` and `shared:note`.
    let alice_tok = mint_store_auth_token(&secret, Some(scope), "human:alice").unwrap();
    let alice_peer = connect_raw(Some(alice_tok)).await;
    let alice_open: StoreOpenResult = alice_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        alice_peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams {
                    store_id: alice_open.store_id.clone(),
                    req: StoreRead::Node { id: "owner:secret".into() },
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap(),
        StoreReadResult::Node(Some(_))
    ));

    shutdown.cancel();
}

#[test]
fn shared_store_opener_default_store_reuses_cached_backend_and_hooks() {
    use impromptu_store::rpc::StoreOpenParams;
    use impromptu_store::rpc_server::{OpenedStore, SharedStoreOpener, StoreServerOpener};
    use impromptu_store::MemoryBackend;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingDefaultOpener {
        target: PathBuf,
        opens: Arc<AtomicUsize>,
    }
    impl StoreServerOpener for CountingDefaultOpener {
        fn open(
            &self,
            params: &StoreOpenParams,
        ) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            Ok(OpenedStore {
                backend: Arc::new(MemoryBackend::new()),
                backend_name: "sqlite".into(),
                path: Some(params.target.clone()),
                shared_hooks: None,
            })
        }
        fn default_store(&self) -> Result<Option<(String, OpenedStore)>, impromptu_core::rpc::RpcError> {
            let opened = self.open(&StoreOpenParams {
                target: self.target.to_string_lossy().into_owned(),
                ..Default::default()
            })?;
            Ok(Some(("default".into(), opened)))
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("store.db");
    let opens = Arc::new(AtomicUsize::new(0));
    let opener = SharedStoreOpener::new(CountingDefaultOpener {
        target: db_path.clone(),
        opens: Arc::clone(&opens),
    });

    // 1. default_store() -> default_store() -> open() all share one backend & one StoreHooks.
    let (id1, d1) = opener.default_store().unwrap().unwrap();
    assert_eq!(id1, "default");
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    let (id2, d2) = opener.default_store().unwrap().unwrap();
    assert_eq!(id2, "default");
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(&d1.backend, &d2.backend));
    assert!(Arc::ptr_eq(d1.shared_hooks.as_ref().unwrap(), d2.shared_hooks.as_ref().unwrap()));
    let o1 = opener
        .open(&StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() })
        .unwrap();
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(&d1.backend, &o1.backend));
    assert!(Arc::ptr_eq(d1.shared_hooks.as_ref().unwrap(), o1.shared_hooks.as_ref().unwrap()));

    // 2. Dropping all refs evicts the cache, and open() -> default_store() shares the reopened pair.
    drop((d1, d2, o1));
    let o2 = opener
        .open(&StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() })
        .unwrap();
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    let (_, d3) = opener.default_store().unwrap().unwrap();
    assert!(Arc::ptr_eq(&o2.backend, &d3.backend));
    assert!(Arc::ptr_eq(o2.shared_hooks.as_ref().unwrap(), d3.shared_hooks.as_ref().unwrap()));
}

#[tokio::test]
async fn session_auth_denies_commit_and_tool_mutations_on_visibility_restricted_nodes() {
    use impromptu_core::plugin::{HelloParams, HelloReply, METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL};
    use impromptu_store::policy::mint_store_auth_token;
    use impromptu_store::rpc::{StoreCommitParams, StoreOpenParams, StoreOpenResult, METHOD_STORE_COMMIT, METHOD_STORE_OPEN};
    use impromptu_store::rpc_server::{build_store_registry_with_auth, SharedStoreOpener, SqliteStoreOpener};
    use impromptu_store::{open_sqlite_store, Caller, CommitOp, NodePutReq, Precondition, StoreRead, StoreReadResult, StoreServerAuth};

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("vis_commit.db");
    let alice = Caller::raw("human:alice");
    let seed = open_sqlite_store(&db_path).unwrap();
    seed.node_put(
        &alice,
        NodePutReq {
            id: Some("owner:secret".into()),
            tags: vec!["note".into(), "visibility:owner_only".into()],
            body: json!({"secret": "owner-tok"}),
            expected_version: None,
        },
    )
    .unwrap();
    seed.node_put(
        &alice,
        NodePutReq {
            id: Some("owner:body_secret".into()),
            tags: vec!["note".into()],
            body: json!({"visibility": "owner_only", "secret": "body-tok"}),
            expected_version: None,
        },
    )
    .unwrap();
    seed.node_put(
        &alice,
        NodePutReq {
            id: Some("alice:private".into()),
            tags: vec!["note".into(), "visibility:private".into()],
            body: json!({"secret": "alice-priv"}),
            expected_version: None,
        },
    )
    .unwrap();
    seed.node_put(
        &alice,
        NodePutReq {
            id: Some("alice:self".into()),
            tags: vec!["note".into()],
            body: json!({"visibility": "self", "secret": "alice-self"}),
            expected_version: None,
        },
    )
    .unwrap();

    // Direct in-process ProtectedWrites check on all 5 ops + NodeVersion precondition.
    let w1 = Caller::raw("agent:w1");
    let bob = Caller::raw("human:bob");
    for (who, target) in [
        (&w1, "owner:secret"),
        (&w1, "owner:body_secret"),
        (&w1, "alice:private"),
        (&w1, "alice:self"),
        (&bob, "alice:private"),
        (&bob, "alice:self"),
    ] {
        for (label, pre, ops) in [
            ("patch_noop", vec![], vec![CommitOp::PatchNode { id: target.into(), patch: json!({}), actor: who.principal.clone() }]),
            ("patch_clear_vis", vec![], vec![CommitOp::PatchNode { id: target.into(), patch: json!({"visibility": null}), actor: who.principal.clone() }]),
            ("add_tags", vec![], vec![CommitOp::AddTags { id: target.into(), tags: vec!["x".into()], actor: who.principal.clone() }]),
            ("remove_tags", vec![], vec![CommitOp::RemoveTags { id: target.into(), tags: vec!["visibility:owner_only".into(), "visibility:private".into()], actor: who.principal.clone() }]),
            ("delete", vec![], vec![CommitOp::DeleteNode { id: target.into(), actor: who.principal.clone() }]),
            ("put_overwrite", vec![], vec![CommitOp::PutNode { id: Some(target.into()), tags: vec![], owner: who.principal.clone(), body: json!({"pwn": true}) }]),
            ("put_cas0", vec![Precondition::NodeVersion { id: target.into(), expected: 0 }], vec![CommitOp::PutNode { id: Some(target.into()), tags: vec![], owner: who.principal.clone(), body: json!({"pwn": true}) }]),
            ("version_probe_0", vec![Precondition::NodeVersion { id: target.into(), expected: 0 }], vec![]),
            ("version_probe_1", vec![Precondition::NodeVersion { id: target.into(), expected: 1 }], vec![]),
        ] {
            let err = seed.commit_as(who, &pre, &ops).unwrap_err();
            assert!(
                matches!(err, CommitError::PermissionDenied(_)),
                "direct commit {label} by {} on {target} should be PermissionDenied, got {err:?}",
                who.principal
            );
        }
    }
    drop(seed);

    let secret = [0x55u8; 32];
    let scope = "vis-commit-scope";
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(db_path.to_string_lossy().into_owned());
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();

    let connect = |principal: &str| {
        let opener = opener.clone();
        let auth = auth.clone();
        let shutdown = shutdown.clone();
        let db_path = db_path.clone();
        let agent_id = principal.to_string();
        let tok = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        async move {
            let (c_io, s_io) = tokio::io::duplex(64 * 1024);
            let (cr, cw) = tokio::io::split(c_io);
            let (sr, sw) = tokio::io::split(s_io);
            let reg = build_store_registry_with_auth("store-vis", Some("0.1.0"), opener, auth, shutdown).unwrap();
            tokio::spawn(async move {
                RpcPeer::serve(BufReader::new(sr), sw, reg, None).await;
            });
            let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams {
                        rpc_version: impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                        agent_id,
                        auth_token: Some(tok),
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            let opened: StoreOpenResult = peer
                .call_typed(
                    METHOD_STORE_OPEN,
                    &StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            (peer, opened.store_id)
        }
    };

    let (w1_peer, w1_sid) = connect("agent:w1").await;
    let (bob_peer, bob_sid) = connect("human:bob").await;
    let (alice_peer, alice_sid) = connect("human:alice").await;

    for (who, peer, sid, target) in [
        ("agent:w1", &w1_peer, &w1_sid, "owner:secret"),
        ("agent:w1", &w1_peer, &w1_sid, "owner:body_secret"),
        ("agent:w1", &w1_peer, &w1_sid, "alice:private"),
        ("agent:w1", &w1_peer, &w1_sid, "alice:self"),
        ("human:bob", &bob_peer, &bob_sid, "alice:private"),
        ("human:bob", &bob_peer, &bob_sid, "alice:self"),
    ] {
        for (label, pre, ops) in [
            ("patch", vec![], vec![CommitOp::PatchNode { id: target.into(), patch: json!({"visibility": null}), actor: who.into() }]),
            ("remove_tags", vec![], vec![CommitOp::RemoveTags { id: target.into(), tags: vec!["visibility:owner_only".into(), "visibility:private".into()], actor: who.into() }]),
            ("add_tags", vec![], vec![CommitOp::AddTags { id: target.into(), tags: vec!["leak".into()], actor: who.into() }]),
            ("delete", vec![], vec![CommitOp::DeleteNode { id: target.into(), actor: who.into() }]),
            ("put_overwrite", vec![], vec![CommitOp::PutNode { id: Some(target.into()), tags: vec![], owner: who.into(), body: json!({"pwn": true}) }]),
            ("put_cas0", vec![Precondition::NodeVersion { id: target.into(), expected: 0 }], vec![CommitOp::PutNode { id: Some(target.into()), tags: vec![], owner: who.into(), body: json!({"pwn": true}) }]),
            ("probe_ver0", vec![Precondition::NodeVersion { id: target.into(), expected: 0 }], vec![]),
        ] {
            let err = peer
                .call_typed::<_, CommitResult>(
                    METHOD_STORE_COMMIT,
                    &StoreCommitParams {
                        store_id: sid.clone(),
                        caller: Some(who.into()),
                        preconditions: pre,
                        ops,
                        client_op_id: None,
                        request_hash: None,
                        delegated_tags: Vec::new(),
                        isolated_edge_kinds: Vec::new(),
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "rpc commit {label} by {who} on {target} -> {err:?}");
            assert_eq!(err.data.as_ref().and_then(|d| d.get("kind")).and_then(|k| k.as_str()), Some("permission_denied"), "rpc commit {label} by {who} on {target} -> {err:?}");
        }
    }

    // Mutating tools (`node_untag`, `tags_apply`, `node_delete`, `node_put`, `commit`) must also reject.
    for (tool, args) in [
        ("node_untag", json!({"id": "owner:secret", "tags": ["visibility:owner_only"]})),
        ("tags_apply", json!({"node_id": "owner:secret", "add": ["leak"], "remove": ["visibility:owner_only"]})),
        ("node_delete", json!({"id": "alice:private"})),
        ("node_put", json!({"id": "owner:secret", "body": {"pwn": true}})),
        ("commit", json!({"preconditions": [{"NodeVersion": {"id": "owner:secret", "expected": 0}}], "ops": []})),
        ("commit", json!({"ops": [{"PatchNode": {"id": "owner:secret", "patch": {"visibility": null}}}]})),
    ] {
        let err = w1_peer
            .call_typed::<_, impromptu_core::plugin::ToolCallResult>(
                METHOD_TOOLS_CALL,
                &json!({"name": tool, "args": args}),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap_err();
        assert!(!err.message.contains("unknown tool"), "unexpected unknown tool for {tool}: {err:?}");
        assert!(err.message.contains("permission denied"), "tools/call {tool} unexpected err: {err:?}");
    }

    // Confirm alice can still read untouched bodies & tags.
    for target in ["owner:secret", "owner:body_secret", "alice:private", "alice:self"] {
        let rd: StoreReadResult = alice_peer
            .call_typed(
                impromptu_store::rpc::METHOD_STORE_READ,
                &json!({"store_id": alice_sid, "req": StoreRead::Node { id: target.into() }}),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        assert!(matches!(rd, StoreReadResult::Node(Some(_))), "alice missing {target}: {rd:?}");
    }
    shutdown.cancel();
}

#[tokio::test]
async fn session_scoped_tools_call_preserves_store_hooks_before_and_after_plugins() {
    use impromptu_core::plugin::{HelloParams, HelloReply, METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL};
    use impromptu_core::{Context, Func, Output, Plugin};
    use impromptu_store::policy::mint_store_auth_token;
    use impromptu_store::rpc::{StoreOpenParams, StoreOpenResult, METHOD_STORE_OPEN};
    use impromptu_store::rpc_server::{build_store_registry_with_auth, SharedStoreOpener, SqliteStoreOpener, StoreServerOpener};
    use impromptu_store::StoreServerAuth;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RejectPlugin {
        after_count: Arc<AtomicUsize>,
    }
    impl Plugin for RejectPlugin {
        fn name(&self) -> &str {
            "test_before_after"
        }
        fn register(&self, ctx: &mut Context) -> Result<(), String> {
            ctx.func(Func::on("test_before_after", ["store.commit.before"], |inp, _state| async move {
                let ops = inp.event.payload.get("ops").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                for op in ops {
                    if op.get("PutNode").and_then(|p| p.get("body")).and_then(|b| b.get("reject")).and_then(|r| r.as_bool()) == Some(true) {
                        return Err("validator rejected forbidden payload".to_string());
                    }
                }
                Ok(Output::text("before-ok"))
            }));
            let cnt = Arc::clone(&self.after_count);
            ctx.func(Func::on("test_before_after", ["store.commit.after"], move |_inp, _state| {
                let cnt = Arc::clone(&cnt);
                async move {
                    cnt.fetch_add(1, Ordering::SeqCst);
                    Ok(Output::text("after-ok"))
                }
            }));
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("hooks_preserve.db");
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let opened = opener
        .open(&StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() })
        .unwrap();
    let after_count = Arc::new(AtomicUsize::new(0));
    opened
        .shared_hooks
        .as_ref()
        .unwrap()
        .install_plugin(&RejectPlugin { after_count: Arc::clone(&after_count) })
        .unwrap();

    let secret = [0x66u8; 32];
    let scope = "hooks-preserve-scope";
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(db_path.to_string_lossy().into_owned());
    let shutdown = CancellationToken::new();
    let reg = build_store_registry_with_auth("store-hooks", Some("0.1.0"), opener, auth, shutdown.clone()).unwrap();

    let (c_io, s_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(c_io);
    let (sr, sw) = tokio::io::split(s_io);
    tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, None).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let tok = mint_store_auth_token(&secret, Some(scope), "agent:w1").unwrap();
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION,
                agent_id: "agent:w1".into(),
                auth_token: Some(tok),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    let _: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    // 1. Registered .before validator MUST reject bound agent's tools/call node_put.
    let err = peer
        .call_typed::<_, impromptu_core::plugin::ToolCallResult>(
            METHOD_TOOLS_CALL,
            &json!({"name": "node_put", "args": {"id": "n:bad", "body": {"reject": true}}}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("validator rejected forbidden payload"), "err={err:?}");
    assert_eq!(after_count.load(Ordering::SeqCst), 0);

    // 2. Valid tools/call node_put MUST succeed and fire the registered .after reactor.
    let ok = peer
        .call_typed::<_, impromptu_core::plugin::ToolCallResult>(
            METHOD_TOOLS_CALL,
            &json!({"name": "node_put", "args": {"id": "n:good", "body": {"reject": false}}}),
            Some(Duration::from_secs(5)),
            None,
        )
        .await;
    assert!(ok.is_ok(), "valid node_put failed: {ok:?}");
    assert_eq!(after_count.load(Ordering::SeqCst), 1);
    shutdown.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rpc_sqlite_wal_reader_pool_concurrent_reads_readonly_promotion_and_memory_isolation() {
    use impromptu_store::rpc::{
        StoreCloseParams, StoreCloseResult, StoreCommitParams, StoreOpenSiblingParams,
        StoreOpenSiblingResult, StoreReadParams, StoreTaggedPageParams, METHOD_STORE_CLOSE,
        METHOD_STORE_COMMIT, METHOD_STORE_OPEN_SIBLING, METHOD_STORE_READ,
        METHOD_STORE_TAGGED_PAGE,
    };
    use impromptu_store::{
        open_sqlite_store, Caller, CommitResult, NodePutReq, SharedStoreOpener, StoreRead,
        StoreReadResult, TaggedPageQuery,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("rpc_pool.db");
    let missing_path = dir.path().join("never_created.db");

    // Seed an existing WAL store before opening read-only over RPC.
    {
        let seed = open_sqlite_store(&db_path).unwrap();
        let owner = Caller::new("human:owner");
        seed.node_put(
            &owner,
            NodePutReq {
                id: Some("seed-1".into()),
                tags: vec!["feed".into()],
                body: json!({ "n": 0 }),
                expected_version: Some(0),
            },
        )
        .unwrap();
    }

    let opener: Arc<dyn StoreServerOpener> = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();
    let reg = build_store_registry("store", Some("0.1.0"), opener, shutdown.clone()).unwrap();
    let (c_io, s_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(c_io);
    let (sr, sw) = tokio::io::split(s_io);
    let server_shutdown = shutdown.clone();
    let server_task = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(server_shutdown)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(5)).await.unwrap();

    // 1. `read_only: true` on missing file fails closed without creating a file on disk.
    assert!(peer
        .call_typed::<_, StoreOpenResult>(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: missing_path.to_string_lossy().into_owned(),
                read_only: true,
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .is_err());
    assert!(!missing_path.exists());

    // 2. `":memory:"` shares one in-memory SQLite backend (`path: None`) across concurrent opens
    //    on the same `SharedStoreOpener` (enforcing read-only per session), while
    //    `file:...?mode=memory` stays isolated per open without sharing via the file cache
    //    (`"memory"` / `"memory://"` isolation is also covered in `store_proto_test`).
    let mem_ro: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: ":memory:".into(),
                read_only: true,
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let mem_rw: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: ":memory:".into(), ..Default::default() },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(mem_ro.path.is_none() && mem_rw.path.is_none());
    assert!(peer
        .call_typed::<_, CommitResult>(
            METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: mem_ro.store_id.clone(),
                caller: Some("human:owner".into()),
                preconditions: vec![],
                ops: vec![CommitOp::PutNode {
                    id: Some("mem-ro-denied".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({}),
                }],
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .is_err());
    let _: CommitResult = peer
        .call_typed(
            METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: mem_rw.store_id.clone(),
                caller: Some("human:owner".into()),
                preconditions: vec![],
                ops: vec![CommitOp::PutNode {
                    id: Some("shared-mem".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({ "shared": true }),
                }],
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let got_shared: StoreReadResult = peer
        .call_typed(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: mem_ro.store_id.clone(),
                req: StoreRead::Node { id: "shared-mem".into() },
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(got_shared, StoreReadResult::Node(Some(_))));

    let mem_a: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: "file:s1a_rpc_mem?mode=memory".into(),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let mem_b: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: "file:s1a_rpc_mem?mode=memory".into(),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(mem_a.path.is_none() && mem_b.path.is_none());
    let _: CommitResult = peer
        .call_typed(
            METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: mem_a.store_id.clone(),
                caller: Some("human:owner".into()),
                preconditions: vec![],
                ops: vec![CommitOp::PutNode {
                    id: Some("only-a".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({ "a": true }),
                }],
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let got_a: StoreReadResult = peer
        .call_typed(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: mem_a.store_id.clone(),
                req: StoreRead::Node { id: "only-a".into() },
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let got_b: StoreReadResult = peer
        .call_typed(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: mem_b.store_id.clone(),
                req: StoreRead::Node { id: "only-a".into() },
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(matches!(got_a, StoreReadResult::Node(Some(_))));
    assert_eq!(got_b, StoreReadResult::Node(None));

    // 3. `read_only: true` open followed by writable open promotes cleanly; `mode=ro` URI forces
    //    read-only even when `read_only: false` is passed.
    let ro_first: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                read_only: true,
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let rw_open: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                read_only: false,
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let ro_uri_open: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: format!("file:{}?mode=ro", db_path.display()),
                read_only: false,
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(peer
        .call_typed::<_, CommitResult>(
            METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: ro_uri_open.store_id.clone(),
                caller: Some("human:owner".into()),
                preconditions: vec![],
                ops: vec![CommitOp::PutNode {
                    id: Some("ro-uri-write".into()),
                    tags: vec!["feed".into()],
                    owner: "human:owner".into(),
                    body: json!({}),
                }],
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .is_err());

    // 4. Concurrent RPC reads (`StoreRead::Snapshot`, `Nodes`, `EventsSince`, `tagged_page`) +
    //    attached sibling store + continuous commits with strict immediate read-your-writes.
    let sib_res: StoreOpenSiblingResult = peer
        .call_typed(
            METHOD_STORE_OPEN_SIBLING,
            &StoreOpenSiblingParams {
                store_id: rw_open.store_id.clone(),
                filename: "aux.db".into(),
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let sib_id = sib_res.opened.expect("sibling opened").store_id;

    let mut tasks = Vec::new();
    for reader_idx in 0..8usize {
        let rpeer = peer.clone();
        let sid = if reader_idx.is_multiple_of(2) {
            rw_open.store_id.clone()
        } else {
            ro_first.store_id.clone()
        };
        let aux_id = sib_id.clone();
        tasks.push(tokio::spawn(async move {
            for iter in 0..20usize {
                let res: StoreReadResult = rpeer
                    .call_typed(
                        METHOD_STORE_READ,
                        &StoreReadParams {
                            store_id: sid.clone(),
                            req: StoreRead::Snapshot {
                                reads: vec![
                                    StoreRead::HeadSeq,
                                    StoreRead::Nodes {
                                        owner: None,
                                        tags: vec!["feed".into()],
                                        any_tags: vec![],
                                        exclude_tags: vec![],
                                        order_by: None,
                                        limit: Some(20),
                                    },
                                    StoreRead::EventsSince { since_seq: 0, limit: Some(20) },
                                ],
                            },
                        },
                        Some(Duration::from_secs(5)),
                        None,
                    )
                    .await
                    .unwrap();
                assert!(matches!(res, StoreReadResult::Snapshot(s) if s.seq >= 1));
                if iter.is_multiple_of(5) {
                    let page: impromptu_store::TaggedPageResult = rpeer
                        .call_typed(
                            METHOD_STORE_TAGGED_PAGE,
                            &StoreTaggedPageParams {
                                store_id: sid.clone(),
                                req: TaggedPageQuery {
                                    tag: "feed".into(),
                                    limit: Some(10),
                                    ..Default::default()
                                },
                            },
                            Some(Duration::from_secs(5)),
                            None,
                        )
                        .await
                        .unwrap();
                    assert!(!page.items.is_empty());
                    let aux_read: StoreReadResult = rpeer
                        .call_typed(
                            METHOD_STORE_READ,
                            &StoreReadParams {
                                store_id: aux_id.clone(),
                                req: StoreRead::Node { id: "seed-1".into() },
                            },
                            Some(Duration::from_secs(5)),
                            None,
                        )
                        .await
                        .unwrap();
                    assert_eq!(aux_read, StoreReadResult::Node(None));
                }
            }
        }));
    }

    for i in 1..=30u64 {
        let id = format!("rpc-{i}");
        let _: CommitResult = peer
            .call_typed(
                METHOD_STORE_COMMIT,
                &StoreCommitParams {
                    store_id: rw_open.store_id.clone(),
                    caller: Some("human:owner".into()),
                    preconditions: vec![],
                    ops: vec![CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["feed".into()],
                        owner: "human:owner".into(),
                        body: json!({ "n": i }),
                    }],
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        for sid in [&rw_open.store_id, &ro_first.store_id, &ro_uri_open.store_id] {
            let r: StoreReadResult = peer
                .call_typed(
                    METHOD_STORE_READ,
                    &StoreReadParams {
                        store_id: sid.clone(),
                        req: StoreRead::Node { id: id.clone() },
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            assert!(matches!(r, StoreReadResult::Node(Some(_))));
        }
    }

    for t in tasks {
        t.await.unwrap();
    }

    for sid in [
        mem_ro.store_id,
        mem_rw.store_id,
        mem_a.store_id,
        mem_b.store_id,
        ro_first.store_id,
        ro_uri_open.store_id,
        sib_id,
        rw_open.store_id,
    ] {
        let closed: StoreCloseResult = peer
            .call_typed(
                METHOD_STORE_CLOSE,
                &StoreCloseParams { store_id: sid },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        assert!(closed.closed);
    }

    shutdown.cancel();
    drop(peer);
    server_task.await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_unix_rpc_multiplexes_handles_pushes_ro_sibling_and_isolates_tokens() {
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, SharedStoreOpener, SqliteStoreOpener, StoreServerAuth,
    };
    use impromptu_store::{
        mint_store_auth_token, socket_admin_token_path, write_admin_token_file, Caller, NodePutReq,
        RpcStoreBackend, RpcStoreOpener, Store, StoreOpener as _, StoreTarget,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("pooled.db");
    let sock_path = dir.path().join("pooled.sock");
    let secret = [0x42u8; 32];
    write_admin_token_file(&socket_admin_token_path(&sock_path), &secret).unwrap();
    let ro_tok = mint_store_auth_token(&secret, None, "agent:w2").unwrap();
    let w1 = Caller::new("agent:w1");

    // Seed the SQLite store in WAL mode so read-only sibling opens attach cleanly, including an
    // agent:w1-private note to assert cross-token principal isolation on the shared pool.
    {
        let seed = impromptu_store::open_sqlite_store(&db_path).unwrap();
        seed.node_put(
            &w1,
            NodePutReq {
                id: Some("seed".into()),
                tags: vec!["task".into()],
                body: json!({"n": 0}),
                expected_version: None,
            },
        )
        .unwrap();
        seed.node_put(
            &w1,
            NodePutReq {
                id: Some("note:w1-secret".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                body: json!({"secret": "only-owner"}),
                expected_version: None,
            },
        )
        .unwrap();
    }

    fn spawn_server(
        sock: std::path::PathBuf,
        db: std::path::PathBuf,
        sec: [u8; 32],
        accepted: Arc<AtomicUsize>,
        active: Arc<AtomicUsize>,
    ) -> (tokio_util::sync::CancellationToken, tokio::task::JoinHandle<()>) {
        let auth = StoreServerAuth::with_secret(sec, None)
            .with_primary_target(db.to_string_lossy().into_owned());
        let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
        let sd = tokio_util::sync::CancellationToken::new();
        let _ = std::fs::remove_file(&sock);
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let sd_srv = sd.clone();
        let task = tokio::spawn(async move {
            let mut conns = Vec::new();
            loop {
                tokio::select! {
                    () = sd_srv.cancelled() => break,
                    acc = listener.accept() => {
                        let Ok((stream, _)) = acc else { break };
                        accepted.fetch_add(1, Ordering::AcqRel);
                        active.fetch_add(1, Ordering::AcqRel);
                        let active_c = Arc::clone(&active);
                        let conn_sd = sd_srv.child_token();
                        let conn_sd_wait = conn_sd.clone();
                        let r = build_store_registry_with_auth(
                            "store",
                            Some("0.1.0"),
                            opener.clone(),
                            auth.clone(),
                            conn_sd,
                        )
                        .unwrap();
                        conns.push(tokio::spawn(async move {
                            let (sr, sw) = stream.into_split();
                            RpcPeer::serve(BufReader::new(sr), sw, r, Some(conn_sd_wait)).await;
                            active_c.fetch_sub(1, Ordering::AcqRel);
                        }));
                    }
                }
            }
            for c in conns {
                let _ = c.await;
            }
        });
        (sd, task)
    }

    let accepted = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let (sd1, srv1) = spawn_server(
        sock_path.clone(),
        db_path.clone(),
        secret,
        Arc::clone(&accepted),
        Arc::clone(&active),
    );

    // 1. 8 `RpcStoreOpener` handles sharing `(sock, token)` across default + scoped opens
    //    multiplex onto 1 physical UDS socket, and a read-only sibling handle receives immediate
    //    live push notifications via `sibling_hooks` when a RW handle commits.
    let sock_c = sock_path.clone();
    let db_c = db_path.clone();
    let db_str = db_path.to_string_lossy().into_owned();
    let accepted_c = Arc::clone(&accepted);
    let w1_c = w1.clone();
    let (rw_keep, scoped_keep, sib_surviving_drop) = tokio::task::spawn_blocking(move || {
        let target = StoreTarget::Sqlite(db_c);
        let mut stores = Vec::new();
        for i in 0..8 {
            let opener = RpcStoreOpener::default().with_store_socket(&sock_c);
            let s = if i % 2 == 0 {
                opener.open(&target).unwrap()
            } else {
                opener.open_with_params(&target, Some("tasks"), None).unwrap()
            };
            stores.push(s);
        }
        assert_eq!(
            accepted_c.load(Ordering::Acquire),
            1,
            "8 RpcStoreOpener handles (default + scoped) must share 1 pooled UDS connection"
        );

        // Open a read-only handle (with `agent:w2` token) and verify:
        // (a) instant (<150ms) `sibling_hooks` live push wake when RW commits (even with WAL poll disabled/slow),
        // (b) strict read-only write rejection and `self_only` principal isolation.
        let ro_store = Store::from_backend(Arc::new(
            RpcStoreBackend::connect_unix_with_token(
                &sock_c,
                Some(ro_tok),
                StoreOpenParams {
                    target: db_str.clone(),
                    read_only: true,
                    ..Default::default()
                },
            )
            .unwrap(),
        ));
        assert_eq!(
            accepted_c.load(Ordering::Acquire),
            2,
            "distinct read-only token handle uses its own UDS connection"
        );
        assert!(
            ro_store.node_get("note:w1-secret").is_err(),
            "agent:w2 token must not read owner_only node"
        );
        let mut ro_rx = ro_store.subscribe_all().unwrap();
        let mut pooled_rx = stores[1].subscribe_all().unwrap();
        // Flush `store/watch` setup on both sockets before committing.
        assert!(ro_store.node_get("seed").unwrap().is_some());
        assert!(stores[1].node_get("seed").unwrap().is_some());
        let t_commit = std::time::Instant::now();
        let committed = stores[0]
            .node_put(
                &w1_c,
                NodePutReq {
                    id: Some("live-1".into()),
                    tags: vec!["task".into()],
                    body: json!({"ok": true}),
                    expected_version: None,
                },
            )
            .unwrap();
        let mut saw_ro = false;
        let mut saw_pooled = false;
        while t_commit.elapsed() < Duration::from_secs(2) && !(saw_ro && saw_pooled) {
            if let Some(ev) = ro_rx.try_recv() {
                if ev.head_seq >= committed.version {
                    saw_ro = true;
                }
            }
            if let Some(ev) = pooled_rx.try_recv() {
                if ev.head_seq >= committed.version {
                    saw_pooled = true;
                }
            }
            if !(saw_ro && saw_pooled) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(saw_ro, "RO sibling watch must receive RW commit via sibling_hooks");
        assert!(saw_pooled, "pooled sibling watch must receive RW commit");
        assert_eq!(ro_store.node_get("live-1").unwrap().unwrap().body["ok"], json!(true));
        for s in &stores {
            assert_eq!(s.node_get("live-1").unwrap().unwrap().body["ok"], json!(true));
        }
        assert!(
            ro_store
                .node_put(
                    &Caller::new("agent:w2"),
                    NodePutReq {
                        id: Some("ro-denied".into()),
                        tags: vec!["task".into()],
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .is_err(),
            "read-only handle must reject writes"
        );
        drop(ro_rx);
        drop(ro_store);

        // 2. `with_isolated_driver()` opens its own dedicated connection and drops cleanly.
        let iso = RpcStoreOpener::default()
            .with_store_socket(&sock_c)
            .with_isolated_driver()
            .open(&target)
            .unwrap();
        assert_eq!(
            accepted_c.load(Ordering::Acquire),
            3,
            "with_isolated_driver() must open a dedicated non-pooled UDS connection"
        );
        assert_eq!(iso.node_get("live-1").unwrap().unwrap().body["ok"], json!(true));

        // 2b. `open_sibling` works across both pooled and isolated connections (exercising
        //     `SharedStoreOpener::sibling_hooks`) without opening extra UDS sockets, and
        //     `cancel_reconnect()` on one pooled sibling/handle does not cancel surviving peers.
        let sib_pooled = Store::from_backend(
            stores[0].backend().open_sibling("telemetry.db").unwrap().expect("pooled sibling"),
        );
        let sib_iso = Store::from_backend(
            iso.backend().open_sibling("telemetry.db").unwrap().expect("isolated sibling"),
        );
        sib_pooled
            .node_put(
                &Caller::new("agent:w1"),
                NodePutReq {
                    id: Some("sib-1".into()),
                    tags: vec!["metric".into()],
                    body: json!({"v": 7}),
                    expected_version: None,
                },
            )
            .unwrap();
        assert_eq!(sib_iso.node_get("sib-1").unwrap().unwrap().body["v"], json!(7));
        assert_eq!(accepted_c.load(Ordering::Acquire), 3, "open_sibling must reuse existing UDS");
        sib_pooled.backend().cancel_reconnect();
        assert!(
            sib_pooled.backend().open_sibling("other.db").is_err(),
            "stopped pooled lease must reject open_sibling"
        );
        drop(sib_pooled);
        drop(sib_iso);
        drop(iso);

        // 2c. Parent `cancel_reconnect()` propagates to `open_sibling` children while keeping
        //     unrelated pooled handles and parent-dropped surviving siblings reconnectable.
        let parent_for_cancel = stores.pop().unwrap();
        let sib_from_cancelled_parent = Store::from_backend(
            parent_for_cancel
                .backend()
                .open_sibling("telemetry.db")
                .unwrap()
                .expect("pooled sibling from cancelled parent"),
        );
        parent_for_cancel.backend().cancel_reconnect();
        assert!(
            sib_from_cancelled_parent.backend().open_sibling("nested.db").is_err(),
            "parent cancel_reconnect must propagate to open_sibling child"
        );
        // Live server RPC on the cancelled sibling still succeeds while not reconnecting.
        assert_eq!(
            sib_from_cancelled_parent.node_get("sib-1").unwrap().unwrap().body["v"],
            json!(7)
        );
        drop(sib_from_cancelled_parent);
        drop(parent_for_cancel);

        // Dropping a parent without `cancel_reconnect()` leaves its `open_sibling` child
        // active and able to reconnect across a server restart below.
        let parent_for_drop = stores.pop().unwrap();
        let sib_surviving_drop = Store::from_backend(
            parent_for_drop
                .backend()
                .open_sibling("telemetry.db")
                .unwrap()
                .expect("pooled sibling surviving parent drop"),
        );
        drop(parent_for_drop);

        // 3. Cancelling reconnect on one pooled handle and dropping remaining pooled handles +
        //    subscriber preserves the single shared connection and surviving peers' reconnect.
        drop(pooled_rx);
        let rw_keep = stores.remove(0);
        let scoped_keep = stores.remove(0);
        stores[0].backend().cancel_reconnect();
        drop(stores);
        assert_eq!(
            rw_keep.node_get("seed").unwrap().unwrap().body["n"],
            json!(0),
            "remaining pooled handles stay healthy after sibling handles drop"
        );
        assert_eq!(scoped_keep.node_get("seed").unwrap().unwrap().body["n"], json!(0));
        (rw_keep, scoped_keep, sib_surviving_drop)
    })
    .await
    .unwrap();

    // Dropping `b_other` closes its isolated connection while `(rw_keep, ro_keep)` hold 1 socket.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while active.load(Ordering::Acquire) != 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(active.load(Ordering::Acquire), 1, "dropped token connection must exit cleanly");

    // 3. Restart the UDS server in place; surviving handles transparently reconnect onto 1 socket.
    sd1.cancel();
    srv1.await.unwrap();
    let accepted2 = Arc::new(AtomicUsize::new(0));
    let active2 = Arc::new(AtomicUsize::new(0));
    let (sd2, srv2) = spawn_server(
        sock_path.clone(),
        db_path.clone(),
        secret,
        Arc::clone(&accepted2),
        Arc::clone(&active2),
    );

    tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            if rw_keep
                .node_put(
                    &w1,
                    NodePutReq {
                        id: Some("after-restart".into()),
                        tags: vec!["task".into()],
                        body: json!({"v": 2}),
                        expected_version: None,
                    },
                )
                .is_ok()
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "pooled handle did not reconnect");
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(scoped_keep.node_get("after-restart").unwrap().unwrap().body["v"], json!(2));
        assert_eq!(
            sib_surviving_drop.node_get("sib-1").unwrap().unwrap().body["v"],
            json!(7),
            "open_sibling child surviving parent Drop must reconnect across server restart"
        );
        assert_eq!(
            accepted2.load(Ordering::Acquire),
            1,
            "surviving same-token handles must share 1 reconnected UDS socket"
        );
        drop(sib_surviving_drop);
        drop(rw_keep);
        drop(scoped_keep);
    })
    .await
    .unwrap();

    // 4. Dropping the last handle shuts down the pooled driver cleanly with 0 leaked sockets.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while active2.load(Ordering::Acquire) != 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(active2.load(Ordering::Acquire), 0, "all pooled UDS connections must close on drop");

    sd2.cancel();
    srv2.await.unwrap();
}

#[tokio::test]
async fn rpc_store_watch_filter_excludes_heartbeats_before_uds_fails_closed_and_advances_cursor() {
    use impromptu_store::{CommitOp, CommitResult, StoreCommitParams, WatchFilter};

    // 1. Direct `store/watch` RPC over duplex transport: fail-closed validation + 0 chunks on excluded commits.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(client_io);
    let (sr, sw) = tokio::io::split(server_io);
    let shutdown = CancellationToken::new();
    let sd_srv = shutdown.clone();
    let reg =
        build_store_registry("store", Some("0.1.0"), Arc::new(SqliteStoreOpener), sd_srv.clone())
            .unwrap();
    let server = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(sd_srv)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    peer.discover_remote(Duration::from_secs(2)).await.unwrap();

    let opened: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: "memory".into(),
                poll_ms: Some(25),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let sid = opened.store_id;

    // Invalid `WatchFilter` fails closed with `InvalidParams`.
    let bad = WatchFilter {
        exclude_prefixes: vec!["agent:\0bad".into()],
        ..WatchFilter::default()
    };
    let bad_err = peer
        .stream_typed::<StoreWatchParams, StoreEvent, StoreWatchEnded, _>(
            METHOD_STORE_WATCH,
            &StoreWatchParams {
                store_id: sid.clone(),
                handles: None,
                filter: Some(bad.clone()),
                since_seq: Some(0),
                poll_ms: None,
            },
            Some(Duration::from_secs(5)),
            None,
            |_| Ok(()),
        )
        .await
        .unwrap_err();
    assert_eq!(bad_err.code, RpcErrorCode::InvalidParams.code());

    // Open filtered watch excluding `agent:*` prefixes and `heartbeat` tags while keeping non-heartbeat writes.
    let filter = WatchFilter {
        exclude_prefixes: vec!["agent:".into()],
        exclude_tags: vec!["heartbeat".into()],
        ..WatchFilter::default()
    };
    let chunks: Arc<Mutex<Vec<StoreEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let chunks_c = Arc::clone(&chunks);
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let cancel_c = cancel.clone();
    let sid_w = sid.clone();
    let peer_w = peer.clone();
    let filter_w = filter.clone();
    let watch_task = tokio::spawn(async move {
        peer_w
            .stream_typed::<StoreWatchParams, StoreEvent, StoreWatchEnded, _>(
                METHOD_STORE_WATCH,
                &StoreWatchParams {
                    store_id: sid_w,
                    handles: None,
                    filter: Some(filter_w),
                    since_seq: Some(0),
                    poll_ms: Some(20),
                },
                None,
                Some(cancel_c),
                move |ev| {
                    chunks_c.lock().unwrap().push(ev.clone());
                    let _ = ev_tx.send(ev);
                    Ok(())
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(25)).await;

    // Commit 15 noisy `agent:*` + `heartbeat`-tagged writes, then 1 `task:keep` write.
    for i in 0..15u64 {
        let (id, owner, tags) = if i % 3 == 0 {
            (format!("telemetry:hb-{i}"), "agent:w0".to_string(), vec!["heartbeat".into()])
        } else {
            let a = format!("agent:w{}", i % 5);
            (a.clone(), a, vec!["agent".into()])
        };
        let _: CommitResult = peer
            .call_typed(
                impromptu_store::rpc::METHOD_STORE_COMMIT,
                &StoreCommitParams {
                    store_id: sid.clone(),
                    ops: vec![CommitOp::PutNode {
                        id: Some(id),
                        tags,
                        owner,
                        body: json!({"i": i}),
                    }],
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
    }
    let keep_res: CommitResult = peer
        .call_typed(
            impromptu_store::rpc::METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: sid.clone(),
                ops: vec![CommitOp::PutNode {
                    id: Some("task:keep".into()),
                    tags: vec!["task".into()],
                    owner: "human:owner".into(),
                    body: json!({"title": "kept"}),
                }],
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    // The ONLY chunk crossing the RPC boundary must be `task:keep` (all 15 filtered commits dropped server-side!).
    let ev = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
        .await
        .expect("timed out waiting for unfiltered task:keep event")
        .expect("stream closed unexpectedly");
    assert_eq!(ev.target, "task:keep");
    assert_eq!(ev.seq, keep_res.head_seq);
    assert_eq!(chunks.lock().unwrap().len(), 1);
    cancel.cancel();
    let _ = watch_task.await;

    // 2. Include+exclude composition & reconnect replay from mid-heartbeat `since_seq: 4`:
    //    never misses post-heartbeat `task:keep` and never emits excluded commits.
    let (rep_tx, mut rep_rx) = tokio::sync::mpsc::unbounded_channel();
    let cancel2 = CancellationToken::new();
    let cancel2_c = cancel2.clone();
    let sid_r = sid.clone();
    let peer_r = peer.clone();
    let rep_task = tokio::spawn(async move {
        peer_r
            .stream_typed::<StoreWatchParams, StoreEvent, StoreWatchEnded, _>(
                METHOD_STORE_WATCH,
                &StoreWatchParams {
                    store_id: sid_r,
                    handles: None,
                    filter: Some(WatchFilter {
                        include_prefixes: vec!["task:".into(), "agent:".into()],
                        exclude_prefixes: vec!["agent:".into()],
                        include_tags: vec!["task".into()],
                        exclude_tags: vec!["heartbeat".into()],
                    }),
                    since_seq: Some(4),
                    poll_ms: None,
                },
                None,
                Some(cancel2_c),
                move |ev| {
                    let _ = rep_tx.send(ev);
                    Ok(())
                },
            )
            .await
    });
    let replayed = tokio::time::timeout(Duration::from_secs(3), rep_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replayed.target, "task:keep");
    assert_eq!(replayed.seq, keep_res.head_seq);
    cancel2.cancel();
    let _ = rep_task.await;
    shutdown.cancel();
    let _ = server.await;

    // 3. In-process `Store::subscribe_filtered` fails closed on invalid filters & skips excluded `agent:*` heartbeats.
    let mem = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    assert!(mem.subscribe_filtered(None, &bad).is_err());
    let mut sub = mem.subscribe_filtered(None, &filter).unwrap();
    for i in 0..5u64 {
        let a = format!("agent:w{i}");
        mem.commit(
            &[],
            &[CommitOp::PutNode {
                id: Some(a.clone()),
                tags: vec!["agent".into()],
                owner: a,
                body: json!({"i": i}),
            }],
        )
        .unwrap();
    }
    assert!(sub.try_recv().is_none(), "excluded agent:* commits must not wake filtered subscriber");
    let res = mem
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("msg:hello".into()),
                tags: vec!["post".into()],
                owner: "human:owner".into(),
                body: json!({"text": "hi"}),
            }],
        )
        .unwrap();
    let note = tokio::time::timeout(Duration::from_secs(1), sub.recv())
        .await
        .unwrap()
        .expect("matching commit must wake filtered subscriber");
    assert_eq!(note.head_seq, res.head_seq);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_watch_filter_matches_node_deleted_on_uds_rpc_backend_and_post_recreate_replay() {
    use impromptu_store::{
        run_unix_store_server, MemoryBackend, RpcStoreBackend, SqliteBackend, SqliteStoreOpener,
        Store, StoreBackend, StoreEvent, StoreOpenParams, WatchFilter,
    };

    // 1. Real UDS `RpcStoreBackend` (`deleted_node_tags == None`) + SQLite backing store:
    //    `include_tags=task` keeps task `node.deleted` (with inline `tags`) and skips non-task
    //    deletes; `exclude_tags=agent` suppresses `node.deleted` even for non-`agent:` IDs; and
    //    delete-then-recreate with swapped tags preserves historical tag accuracy on replay.
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("watch_del.db");
    let sock = dir.path().join("watch_del.sock");
    let srv_sock = sock.clone();
    let srv = tokio::spawn(async move {
        let _ = run_unix_store_server("store", Some("0.1.0"), Arc::new(SqliteStoreOpener), &srv_sock)
            .await;
    });
    for _ in 0..80 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let rpc_backend: Arc<dyn StoreBackend> = Arc::new(
        RpcStoreBackend::connect_unix(
            &sock,
            StoreOpenParams {
                target: db.to_string_lossy().into_owned(),
                poll_ms: Some(15),
                ..Default::default()
            },
        )
        .expect("connect_unix"),
    );
    assert!(
        rpc_backend.deleted_node_tags("card-1").is_none(),
        "RpcStoreBackend relies on inline node.deleted tags without extra UDS reads"
    );
    let inc_task = WatchFilter {
        include_tags: vec!["task".into()],
        ..Default::default()
    }
    .normalized()
    .unwrap();
    let exc_agent = WatchFilter {
        exclude_tags: vec!["agent".into()],
        ..Default::default()
    }
    .normalized()
    .unwrap();
    let mut sub_task = rpc_backend.subscribe_filtered(None, &inc_task);

    let put = |id: &str, tags: &[&str]| CommitOp::PutNode {
        id: Some(id.into()),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        owner: "human:owner".into(),
        body: json!({ "id": id }),
    };
    let del = |id: &str| CommitOp::DeleteNode {
        id: id.into(),
        actor: "human:owner".into(),
    };

    rpc_backend
        .commit(
            &[],
            &[
                put("card-1", &["task", "status:todo"]),
                put("worker-42", &["agent", "actor"]), // intentionally NOT `agent:`-prefixed
                put("bare-1", &[]),
            ],
        )
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), sub_task.recv())
        .await
        .unwrap()
        .expect("initial card-1 put wakes task subscriber");
    while sub_task.try_recv().is_some() {}

    // Deleting untagged + non-`agent:` agent nodes must NOT wake `include_tags=task`.
    rpc_backend.commit(&[], &[del("bare-1"), del("worker-42")]).unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        sub_task.try_recv().is_none(),
        "deleting untagged/agent nodes must not wake include_tags=task subscriber"
    );

    // Deleting `card-1` MUST wake `include_tags=task` and carry inline pre-delete tags.
    let del_task = rpc_backend.commit(&[], &[del("card-1")]).unwrap();
    let wake = tokio::time::timeout(Duration::from_secs(2), sub_task.recv())
        .await
        .unwrap()
        .expect("deleting task node must wake include_tags=task subscriber");
    assert_eq!(wake.head_seq, del_task.head_seq);
    assert_eq!(
        del_task.events[0].payload["tags"],
        json!(["status:todo", "task"])
    );

    // Recreate all three with SWAPPED tags, and delete `bare-1` a second time now tagged `task`.
    rpc_backend
        .commit(
            &[],
            &[
                put("card-1", &["note"]),
                put("worker-42", &["task"]),
                put("bare-1", &["task"]),
                del("bare-1"),
            ],
        )
        .unwrap();

    let all_events = Store::from_backend(rpc_backend.clone()).events_since(0, None).unwrap();
    let task_deletes: Vec<String> = all_events
        .iter()
        .filter(|e| e.kind == "node.deleted" && inc_task.matches_event_with_backend(rpc_backend.as_ref(), e, &[]))
        .map(|e| format!("{}@{}", e.target, e.payload["tags"]))
        .collect();
    assert_eq!(
        task_deletes,
        vec![
            "card-1@[\"status:todo\",\"task\"]".to_string(),
            "bare-1@[\"task\"]".to_string(),
        ],
        "RpcStoreBackend include_tags=task must match exact pre-delete tags across recreate"
    );
    let non_agent_deletes: Vec<&str> = all_events
        .iter()
        .filter(|e| e.kind == "node.deleted" && exc_agent.matches_event_with_backend(rpc_backend.as_ref(), e, &[]))
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(
        non_agent_deletes,
        vec!["bare-1", "card-1", "bare-1"],
        "RpcStoreBackend exclude_tags=agent must drop non-agent:-prefixed worker-42 delete across recreate"
    );
    drop(sub_task);
    drop(rpc_backend);
    srv.abort();

    // 2. Memory & SQLite parity across delete-then-recreate + legacy tagless `node.deleted` fallback.
    let sq_path = dir.path().join("legacy_del.db");
    let backends: Vec<Arc<dyn StoreBackend>> = vec![
        Arc::new(MemoryBackend::new()),
        Arc::new(SqliteBackend::open(&sq_path).unwrap()),
    ];
    for b in backends {
        b.commit(
            &[],
            &[
                put("t-swap", &["task"]),
                del("t-swap"),
                put("t-swap", &["note"]),
                put("a-swap", &["agent"]),
                del("a-swap"),
                put("a-swap", &["task"]),
                put("t-legacy", &["task"]),
                del("t-legacy"),
                put("a-legacy", &["agent"]),
                del("a-legacy"),
            ],
        )
        .unwrap();
        let evs = Store::from_backend(b.clone()).events_since(0, None).unwrap();
        let inc_del: Vec<&str> = evs
            .iter()
            .filter(|e| e.kind == "node.deleted" && inc_task.matches_event_with_backend(b.as_ref(), e, &[]))
            .map(|e| e.target.as_str())
            .collect();
        assert_eq!(inc_del, vec!["t-swap", "t-legacy"]);
        let exc_del: Vec<&str> = evs
            .iter()
            .filter(|e| e.kind == "node.deleted" && exc_agent.matches_event_with_backend(b.as_ref(), e, &[]))
            .map(|e| e.target.as_str())
            .collect();
        assert_eq!(exc_del, vec!["t-swap", "t-legacy"]);

        // Legacy pre-tag `node.deleted` payload (no `"tags"` key) still falls back to `deleted_node_tags`.
        let leg = |seq: u64, id: &str| StoreEvent {
            seq,
            kind: "node.deleted".into(),
            actor: "human:owner".into(),
            target: id.into(),
            payload: json!({ "id": id }),
            created_at: 1,
            client_op_id: None,
        };
        let (leg_t, leg_a) = (leg(99, "t-legacy"), leg(100, "a-legacy"));
        assert!(inc_task.matches_event_with_backend(b.as_ref(), &leg_t, &[]));
        assert!(!inc_task.matches_event_with_backend(b.as_ref(), &leg_a, &[]));
        assert!(exc_agent.matches_event_with_backend(b.as_ref(), &leg_t, &[]));
        assert!(!exc_agent.matches_event_with_backend(b.as_ref(), &leg_a, &[]));
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_export_rpc_auth_gate_and_isolated_read_only_sqlite_open() {
    use impromptu_store::rpc_server::{run_unix_store_server_with_opts, UnixStoreServerOpts};
    use impromptu_store::{
        mint_principal_token_for_socket, RpcStoreOpener, StoreExportRequest, StoreExportResult,
    };

    struct AnchoredSqliteOpener(PathBuf);
    impl StoreServerOpener for AnchoredSqliteOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            SqliteStoreOpener.open(params)
        }
        fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
            let opened = SqliteStoreOpener.open(&StoreOpenParams {
                target: self.0.to_string_lossy().into_owned(),
                ..Default::default()
            })?;
            Ok(Some(("default".into(), opened)))
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("export_auth.db");
    let sock = tmp.path().join("export_auth.sock");
    let seed = Store::from_backend(Arc::new(impromptu_store::SqliteBackend::open(&db).unwrap()));
    seed.commit(&[], &[c_node("n1", "human:owner", json!({"ok": true}))]).unwrap();
    drop(seed);

    let srv_sock = sock.clone();
    let srv_db = db.clone();
    let srv = tokio::spawn(async move {
        let _ = run_unix_store_server_with_opts(
            "store",
            Some("0.1.0"),
            Arc::new(AnchoredSqliteOpener(srv_db)),
            &srv_sock,
            UnixStoreServerOpts::default(),
        )
        .await;
    });
    for _ in 0..80 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(sock.exists(), "unix store socket not created");

    let db_s = db.to_string_lossy().into_owned();
    let sock_c = sock.clone();
    let db_c = db.clone();
    tokio::task::spawn_blocking(move || {
        let params = || StoreOpenParams { target: db_s.clone(), ..Default::default() };
        // Admin session succeeds.
        let admin = RpcStoreBackend::connect_unix(&sock_c, params()).unwrap();
        let StoreExportResult::Manifest(m) =
            admin.export(StoreExportRequest::Manifest { include_blobs: false }).unwrap()
        else {
            panic!("expected manifest");
        };
        assert_eq!(m.active_nodes, 1);

        // Scoped agent token is rejected with permission denied.
        let agent_tok =
            mint_principal_token_for_socket(Some(&sock_c), None, "agent:w1").unwrap();
        let agent = RpcStoreBackend::connect_unix_with_token(&sock_c, Some(agent_tok), params())
            .unwrap();
        let agent_err =
            agent.export(StoreExportRequest::Manifest { include_blobs: false }).unwrap_err();
        assert!(agent_err.contains("permission denied"), "{agent_err}");

        // Unauthenticated session is rejected with permission denied.
        let unauth = RpcStoreBackend::connect_unix_with_token(&sock_c, None, params()).unwrap();
        let unauth_err =
            unauth.export(StoreExportRequest::Manifest { include_blobs: false }).unwrap_err();
        assert!(unauth_err.contains("permission denied"), "{unauth_err}");

        // open_read_only_sqlite bypasses configured store_socket and rejects writes.
        let bogus_sock = db_c.parent().unwrap().join("does_not_exist.sock");
        let ro = RpcStoreOpener::default()
            .with_store_bin(store_bin_path())
            .with_store_socket(&bogus_sock)
            .open_read_only_sqlite(&db_c)
            .unwrap();
        let StoreExportResult::Manifest(rm) =
            ro.export(StoreExportRequest::Manifest { include_blobs: false }).unwrap()
        else {
            panic!("expected manifest");
        };
        assert_eq!(rm.active_nodes, 1);
        assert!(ro
            .commit(&[], &[c_event("nope", "human:owner", "node:n1", json!({}))])
            .is_err());

        // Remote URI is rejected cleanly with password redacted.
        let rem_err = RpcStoreOpener::default()
            .open_read_only_sqlite(Path::new("postgres://u:ro_pw@db.example.com/app"))
            .unwrap_err();
        assert!(!rem_err.contains("ro_pw") && rem_err.contains("u:<redacted>@"), "{rem_err}");
    })
    .await
    .unwrap();
    srv.abort();
}

#[cfg(unix)]
#[test]
fn oop_postgres_store_bin_and_config_cmd_routing_and_discovery_redaction() {
    use impromptu_store::{
        canonical_store_path_str, resolve_shared_store_socket_path, resolve_ui_discovery_path,
        CoreStoreSection, RpcStoreOpener, StoreOpener, StoreTarget,
    };
    use std::os::unix::fs::PermissionsExt;

    // Remote socket & discovery paths never include passwords and stay stable across rotation.
    let u1 = Path::new("postgres://alice:pw_one@db.example.com:5432/app?sslmode=require");
    let u2 = Path::new("postgres://alice:pw_two@db.example.com:5432/app?sslmode=require");
    assert_eq!(canonical_store_path_str(u1), canonical_store_path_str(u2));
    assert!(!canonical_store_path_str(u1).contains("pw_one"));
    assert_eq!(resolve_ui_discovery_path(u1), resolve_ui_discovery_path(u2));
    assert_eq!(resolve_shared_store_socket_path(u1), resolve_shared_store_socket_path(u2));
    assert!(!resolve_shared_store_socket_path(u1).to_string_lossy().contains("pw_one"));

    let tmp = tempfile::tempdir().unwrap();
    let make_stub = |name: &str, log: &Path| -> PathBuf {
        let p = tmp.path().join(name);
        fs::write(
            &p,
            format!(
                r#"#!/bin/sh
printf 'ARGV=%s\nCFG=%s\n' "$*" "${{IMP_CONFIG_PATH:-}}" > '{}'
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"rpc/methods"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":[]}}\n' "$id"
      ;;
    *'"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"postgres_store","methods":[{{"method":"store/open","input_schema":{{}},"output_schema":{{}}}}]}}}}\n' "$id"
      ;;
    *)
      printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32603,"message":"stub"}}}}\n' "$id"
      ;;
  esac
done
"#,
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    let cmd_log = tmp.path().join("cmd.log");
    let cmd_stub = make_stub("pg_cmd.sh", &cmd_log);
    let env_log = tmp.path().join("env.log");
    let env_stub = make_stub("pg_env.sh", &env_log);
    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[store]\nbackend = \"postgres\"\n\n[plugins.postgres_store]\ncmd = [\"{}\"]\n",
            cmd_stub.display()
        ),
    )
    .unwrap();

    // 1. `[plugins.postgres_store].cmd` routes OOP with IMP_CONFIG_PATH and 0 secrets in argv.
    let prev_bin = std::env::var_os("IMP_POSTGRES_STORE_BIN");
    let prev_url = std::env::var_os("IMP_POSTGRES_URL");
    std::env::remove_var("IMP_POSTGRES_STORE_BIN");
    let dsn = "postgres://alice:oop_secret_pw@db.example.com:5432/app?sslmode=require";
    std::env::set_var("IMP_POSTGRES_URL", dsn);

    let res = std::panic::catch_unwind(|| {
        let sec = CoreStoreSection::load_from_path(Some(&cfg_path)).unwrap();
        let resolved = sec.resolve_primary_target_with_env(None, None, None).unwrap();
        assert_eq!(resolved.target.as_deref(), Some(dsn));

        let opener = RpcStoreOpener::from_config_path(Some(&cfg_path)).unwrap();
        let err = opener.open(&StoreTarget::Uri(dsn.into())).unwrap_err();
        assert!(!err.contains("oop_secret_pw"), "{err}");
        let rec = fs::read_to_string(&cmd_log).expect("cmd stub invoked");
        assert!(!rec.contains("oop_secret_pw"), "password in argv: {rec}");
        assert!(rec.contains(&format!("CFG={}", cfg_path.display())), "{rec}");

        // 2. `IMP_POSTGRES_STORE_BIN` overrides `[plugins.postgres_store].cmd`.
        std::env::set_var("IMP_POSTGRES_STORE_BIN", &env_stub);
        let err2 = opener.open(&StoreTarget::Uri(dsn.into())).unwrap_err();
        assert!(!err2.contains("oop_secret_pw"), "{err2}");
        let rec2 = fs::read_to_string(&env_log).expect("env stub invoked");
        assert!(!rec2.contains("oop_secret_pw"), "password in argv: {rec2}");
        assert!(rec2.contains(&format!("CFG={}", cfg_path.display())), "{rec2}");
    });

    match prev_bin {
        Some(v) => std::env::set_var("IMP_POSTGRES_STORE_BIN", v),
        None => std::env::remove_var("IMP_POSTGRES_STORE_BIN"),
    }
    match prev_url {
        Some(v) => std::env::set_var("IMP_POSTGRES_URL", v),
        None => std::env::remove_var("IMP_POSTGRES_URL"),
    }
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}

#[cfg(unix)]
#[test]
fn driverless_inproc_plugin_builtin_falls_back_to_oop_binary_without_leaking_secrets() {
    use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let stub_dir = tmp.path().join("bin");
    fs::create_dir_all(&stub_dir).unwrap();
    let stub_log = tmp.path().join("fallback_oop.log");
    let stub_bin = stub_dir.join("impromptu-stubfallback-store");
    let script = format!(
        "#!/bin/sh\necho \"ARGV=$*\" > \"{}\"\necho \"CFG=$IMP_CONFIG_PATH\" >> \"{}\"\nexit 42\n",
        stub_log.display(),
        stub_log.display()
    );
    fs::write(&stub_bin, script).unwrap();
    fs::set_permissions(&stub_bin, fs::Permissions::from_mode(0o755)).unwrap();

    // Register a driverless in-process builtin that fails during startup (matching
    // `default_store()` failing when compiled without its live client driver feature).
    impromptu_core::plugin::register_builtin_plugin(impromptu_core::plugin::BuiltinEntry::new(
        "stubfallback_store",
        "impromptu-stubfallback-store",
        None,
        |_launch, _r, _w| async move {
            Err("cannot connect: compiled without the 'stubfallback-client' driver feature".into())
        },
    ));

    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[store]\nbackend = \"stubfallback\"\n").unwrap();
    let env_key = "CARGO_BIN_EXE_impromptu-stubfallback-store";
    let prev_bin = std::env::var_os(env_key);
    std::env::set_var(env_key, &stub_bin);
    let dsn = "stubfallback://alice:fb_s3cr3t@db.example.com:5432/app";

    let res = std::panic::catch_unwind(|| {
        let opener = RpcStoreOpener::from_config_path(Some(&cfg_path)).unwrap();
        let err = opener.open(&StoreTarget::Uri(dsn.into())).unwrap_err();
        assert!(!err.contains("fb_s3cr3t"), "secret leaked in error: {err}");
        let rec = fs::read_to_string(&stub_log).expect("OOP fallback stub must be invoked");
        assert!(!rec.contains("fb_s3cr3t"), "secret leaked in argv: {rec}");
        assert!(rec.contains(&format!("CFG={}", cfg_path.display())), "{rec}");
    });

    match prev_bin {
        Some(v) => std::env::set_var(env_key, v),
        None => std::env::remove_var(env_key),
    }
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}

#[tokio::test]
async fn load_oop_store_plugins_skips_ungranted_missing_ambient_root_but_fails_closed_when_enabled()
{
    use impromptu_store::rpc_server::{
        connect_in_process_authenticated_for_test, SharedStoreOpener, StoreServerAuth,
    };
    use impromptu_store::{StoreOpenParams, StoreServerOpener};

    let tmp = tempfile::tempdir().unwrap();
    let plugin_dir = tmp.path().join("ghost_policy");
    fs::create_dir_all(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("plugin.toml"),
        "name = \"ghost_policy\"\nversion = \"0.1.0\"\nrpc_version = 1\nscope = \"store\"\n\
         cmd = [\"impromptu-nonexistent-ghost-policy-bin\"]\n\
         isolated_edge_kinds = [\"ghost_link\"]\n\
         [capabilities]\nallow = [\"events.blocking\"]\n",
    )
    .unwrap();

    // 1. Standalone OOP store backend receiving an ambient host `IMP_STORE_PLUGIN_ROOTS`
    //    manifest with no in-process built-in, no binary on disk, and no explicit config
    //    grant opens cleanly while still pre-isolating declared `isolated_edge_kinds`.
    let plain_cfg = tmp.path().join("plain.toml");
    fs::write(&plain_cfg, "[store]\nbackend = \"memory\"\n").unwrap();
    let opener: Arc<dyn StoreServerOpener> =
        Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
    let auth = StoreServerAuth::unarmed()
        .with_config_path(Some(plain_cfg))
        .with_plugin_roots(vec![plugin_dir.clone()]);
    let store = Store::from_backend_unhooked(Arc::new(
        connect_in_process_authenticated_for_test(
            opener,
            auth,
            None,
            StoreOpenParams {
                target: ":memory:".into(),
                ..Default::default()
            },
        )
        .expect("ungranted missing ambient store plugin root must not crash standalone store"),
    ));
    assert_eq!(store.isolated_edge_kinds(), vec!["ghost_link".to_string()]);

    // 2. Disabled ambient root skips both spawning and `isolated_edge_kinds`.
    let disabled_cfg = tmp.path().join("disabled.toml");
    fs::write(&disabled_cfg, "[plugins.ghost_policy]\nenabled = false\n").unwrap();
    let disabled_opener: Arc<dyn StoreServerOpener> =
        Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
    let disabled_auth = StoreServerAuth::unarmed()
        .with_config_path(Some(disabled_cfg))
        .with_plugin_roots(vec![plugin_dir.clone()]);
    let disabled_store = Store::from_backend_unhooked(Arc::new(
        connect_in_process_authenticated_for_test(
            disabled_opener,
            disabled_auth,
            None,
            StoreOpenParams {
                target: ":memory:".into(),
                ..Default::default()
            },
        )
        .expect("disabled ambient store plugin root must open cleanly"),
    ));
    assert!(disabled_store.isolated_edge_kinds().is_empty());

    // 3. Explicitly enabling or granting the plugin keeps missing binaries fail-closed.
    for (name, body) in [
        ("enabled.toml", "[plugins.ghost_policy]\nenabled = true\n"),
        (
            "granted.toml",
            "[plugins.ghost_policy]\ngrant_manifest = true\n",
        ),
    ] {
        let cfg = tmp.path().join(name);
        fs::write(&cfg, body).unwrap();
        let strict_opener: Arc<dyn StoreServerOpener> =
            Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
        let strict_auth = StoreServerAuth::unarmed()
            .with_config_path(Some(cfg))
            .with_plugin_roots(vec![plugin_dir.clone()]);
        let err = connect_in_process_authenticated_for_test(
            strict_opener,
            strict_auth,
            None,
            StoreOpenParams {
                target: ":memory:".into(),
                ..Default::default()
            },
        )
        .err()
        .unwrap_or_else(|| panic!("{name} must fail closed on missing store plugin binary"));
        assert!(err.contains("ghost_policy"), "{name}: unexpected err: {err}");
    }
}

#[cfg(unix)]
#[test]
fn store_socket_backend_env_isolates_sqlite_and_armed_uri_anchor_matches_redacted() {
    use impromptu_store::rpc_server::{
        connect_in_process_authenticated_for_test, run_unix_store_server_with_opts, OpenedStore,
        StoreServerAuth, UnixStoreServerOpts,
    };
    use impromptu_store::{
        generate_store_secret, mint_store_auth_token, Caller, MemoryBackend, RpcStoreOpener,
        StoreOpenParams, StoreOpener, StoreRead, StoreReadResult, StoreServerOpener, StoreTarget,
        STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    };

    struct AnyUriMemoryOpener(Arc<MemoryBackend>);
    impl StoreServerOpener for AnyUriMemoryOpener {
        fn open(
            &self,
            params: &StoreOpenParams,
        ) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.0) as Arc<dyn impromptu_store::StoreBackend>,
                backend_name: "postgres".into(),
                path: Some(impromptu_store::redact_store_uri(&params.target)),
                shared_hooks: None,
            })
        }
    }

    // Child mode verifies process-env `IMP_STORE_SOCKET` + `IMP_STORE_SOCKET_BACKEND=postgres`
    // without racing sibling tests on process-wide environment variables.
    if std::env::var("IMP_TEST_SOCK_BACKEND_CHILD").as_deref() == Ok("1") {
        let sqlite_path = PathBuf::from(std::env::var("IMP_TEST_SQLITE_PATH").unwrap());
        let opener = RpcStoreOpener::default().with_store_bin(store_bin_path());
        let pg_uri = "postgres://imp:<redacted>@127.0.0.1:55499/app?sslmode=verify-full";
        let pg_store = opener
            .open(&StoreTarget::Uri(pg_uri.into()))
            .expect("postgres URI must dial IMP_STORE_SOCKET when backend=postgres");
        let caller = Caller::new("human:owner");
        pg_store
            .commit_as(
                &caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some("pg-only".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: serde_json::json!({"ok": true}),
                }],
            )
            .unwrap();
        // Local SQLite open MUST NOT cross-dial the postgres-scoped IMP_STORE_SOCKET.
        let sq_store = opener
            .open(&StoreTarget::Sqlite(sqlite_path.clone()))
            .expect("sqlite open must bypass postgres-scoped socket");
        assert!(matches!(
            sq_store.read(StoreRead::Node { id: "pg-only".into() }).unwrap(),
            StoreReadResult::Node(None)
        ));
        assert!(sqlite_path.is_file(), "local sqlite file must be created");
        return;
    }

    // 1. Armed store server anchors remote URIs after password redaction so scoped workers
    //    carrying only the redacted URI succeed while foreign URIs fail closed.
    let secret = generate_store_secret().unwrap();
    let tok = mint_store_auth_token(&secret, None, "agent:worker-1").unwrap();
    let auth = StoreServerAuth::with_secret(secret, None)
        .with_primary_target("postgres://imp:s3cr3t@127.0.0.1:55499/app?sslmode=verify-full");
    let opener: Arc<dyn StoreServerOpener> =
        Arc::new(AnyUriMemoryOpener(Arc::new(MemoryBackend::new())));
    let ok = connect_in_process_authenticated_for_test(
        Arc::clone(&opener),
        auth.clone(),
        Some(tok.clone()),
        StoreOpenParams {
            target: "postgres://imp:<redacted>@127.0.0.1:55499/app?sslmode=verify-full".into(),
            ..Default::default()
        },
    );
    assert!(ok.is_ok(), "redacted primary URI must pass anchor: {:?}", ok.err());
    let foreign = connect_in_process_authenticated_for_test(
        Arc::clone(&opener),
        auth,
        Some(tok),
        StoreOpenParams {
            target: "postgres://imp:<redacted>@other.example.com:55499/app?sslmode=verify-full"
                .into(),
            ..Default::default()
        },
    );
    assert!(foreign.is_err(), "foreign URI must be rejected by armed anchor");

    // 2. Spawn a short-lived Unix store server and verify IMP_STORE_SOCKET_BACKEND=postgres
    //    in an isolated child process.
    let tmp = tempfile::Builder::new().prefix("imp-sb-").tempdir_in("/tmp").unwrap();
    let sock = tmp.path().join("pg.sock");
    let sqlite_path = tmp.path().join("local.db");
    let sock_srv = sock.clone();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let srv_handle = rt.spawn(async move {
        let _ = run_unix_store_server_with_opts(
            "postgres_store",
            Some("0.0.1"),
            opener,
            &sock_srv,
            UnixStoreServerOpts {
                idle_timeout: Some(Duration::from_secs(15)),
                ..Default::default()
            },
        )
        .await;
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !sock.exists() || std::os::unix::net::UnixStream::connect(&sock).is_err() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for pg.sock");
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store_socket_backend_env_isolates_sqlite_and_armed_uri_anchor_matches_redacted",
            "--nocapture",
        ])
        .env("IMP_TEST_SOCK_BACKEND_CHILD", "1")
        .env("IMP_TEST_SQLITE_PATH", &sqlite_path)
        .env(STORE_SOCKET_ENV, &sock)
        .env(STORE_SOCKET_BACKEND_ENV, "postgres")
        .env_remove("IMP_STORE_AUTH_TOKEN")
        .env_remove("IMP_STORE_ADMIN_TOKEN")
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&sock);
    srv_handle.abort();
    assert!(
        out.status.success(),
        "child failed ({}):\nstdout={}\nstderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m0_2_rpc_server_auth_multi_user_rejects_omitted_bare_human_and_owner() {
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, SharedStoreOpener, SqliteStoreOpener, StoreServerAuth,
    };
    use impromptu_store::{
        mint_store_auth_token, Caller, CommitError, CommitOp, NodeQuery, Store,
        DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR,
    };

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("mu_rpc.db");
    let sock_path = tmp.path().join("mu_rpc.sock");
    let secret = [0x42u8; 32];
    let scope = "mu-rpc-test";
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(db_path.to_string_lossy().into_owned())
        .with_multi_user(true);
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let sd_srv = shutdown.clone();
    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                () = sd_srv.cancelled() => break,
                acc = listener.accept() => {
                    let Ok((stream, _)) = acc else { break };
                    let conn_sd = sd_srv.child_token();
                    let r = build_store_registry_with_auth(
                        "store",
                        Some("0.1.0"),
                        opener.clone(),
                        auth.clone(),
                        conn_sd,
                    )
                    .unwrap();
                    tokio::spawn(async move {
                        let (sr, sw) = stream.into_split();
                        RpcPeer::serve(BufReader::new(sr), sw, r, None).await;
                    });
                }
            }
        }
    });

    let open_p = || StoreOpenParams {
        target: db_path.to_string_lossy().into_owned(),
        ..Default::default()
    };

    // 1. Admin session on MultiUser server rejects omitted caller, bare "human", and "human:owner".
    let sock_a = sock_path.clone();
    let admin_tok = hex::encode(secret);
    let op_a = open_p();
    let admin_backend = tokio::task::spawn_blocking(move || {
        RpcStoreBackend::connect_unix_with_token(&sock_a, Some(admin_tok), op_a)
    })
    .await
    .unwrap()
    .unwrap();
    let admin_store = Store::from_backend_unhooked(Arc::new(admin_backend));
    for bad in [OMITTED_ACTOR, "", "human", DEFAULT_HUMAN_PRINCIPAL] {
        let err = admin_store
            .commit_as(
                &Caller::raw(bad),
                &[],
                &[CommitOp::PutNode {
                    id: Some("mu-bad".into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(err, CommitError::PermissionDenied(_)),
            "admin MultiUser commit as '{bad}' must be PermissionDenied, got {err:?}"
        );
    }
    // Admin session with explicit canonical human:alice succeeds.
    let alice = Caller::human("alice").unwrap();
    admin_store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("mu-alice-1".into()),
                tags: vec!["note".into()],
                owner: alice.principal.clone(),
                body: json!({ "by": "alice" }),
            }],
        )
        .unwrap();

    // 2. Principal-bound token for "human:owner" is rejected on MultiUser server.
    let owner_tok = mint_store_auth_token(&secret, Some(scope), DEFAULT_HUMAN_PRINCIPAL).unwrap();
    let sock_o = sock_path.clone();
    let op_o = open_p();
    let owner_backend = tokio::task::spawn_blocking(move || {
        RpcStoreBackend::connect_unix_with_token(&sock_o, Some(owner_tok), op_o)
    })
    .await
    .unwrap()
    .unwrap();
    let owner_store = Store::from_backend_unhooked(Arc::new(owner_backend));
    let owner_err = owner_store
        .commit_as(
            &Caller::raw(DEFAULT_HUMAN_PRINCIPAL),
            &[],
            &[CommitOp::PutNode {
                id: Some("mu-owner-nope".into()),
                tags: vec!["note".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(owner_err, CommitError::PermissionDenied(_)),
        "human:owner token must be rejected on MultiUser RPC server, got {owner_err:?}"
    );

    // 3. Principal-bound token for "human:bob" succeeds and creates zero human:owner artifacts.
    let bob_tok = mint_store_auth_token(&secret, Some(scope), "human:bob").unwrap();
    let sock_b = sock_path.clone();
    let op_b = open_p();
    let bob_backend = tokio::task::spawn_blocking(move || {
        RpcStoreBackend::connect_unix_with_token(&sock_b, Some(bob_tok), op_b)
    })
    .await
    .unwrap()
    .unwrap();
    let bob_store = Store::from_backend_unhooked(Arc::new(bob_backend));
    bob_store
        .commit_as(
            &Caller::human("bob").unwrap(),
            &[],
            &[CommitOp::PutNode {
                id: Some("mu-bob-1".into()),
                tags: vec!["note".into()],
                owner: "human:bob".into(),
                body: json!({ "by": "bob" }),
            }],
        )
        .unwrap();
    for n in admin_store.node_query(NodeQuery::default()).unwrap() {
        assert_ne!(n.owner, DEFAULT_HUMAN_PRINCIPAL, "unexpected human:owner node: {n:?}");
    }
    for ev in admin_store.events_since(0, None).unwrap() {
        assert_ne!(ev.actor, DEFAULT_HUMAN_PRINCIPAL, "unexpected human:owner event: {ev:?}");
    }

    // Remote RpcStoreBackend propagates set_multi_user commit failure instead of swallowing it.
    let rpc_set_err = admin_store.set_multi_user(false).unwrap_err();
    assert!(
        matches!(rpc_set_err, CommitError::PermissionDenied(_)),
        "remote set_multi_user must fail closed, got {rpc_set_err:?}"
    );
    assert!(admin_store.is_multi_user().unwrap());

    drop((admin_store, owner_store, bob_store));
    shutdown.cancel();
    let _ = srv_task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m0_2_rpc_read_only_open_leaves_store_meta_untouched_and_writable_refreshes_head_seq() {
    use impromptu_store::rpc::{
        StoreOpenSiblingParams, StoreOpenSiblingResult, METHOD_STORE_OPEN_SIBLING,
    };
    use impromptu_store::rpc_server::{
        build_authoritative_store, build_store_registry_with_auth, SharedStoreOpener,
        SqliteStoreOpener, StoreServerAuth,
    };
    use impromptu_store::{open_sqlite_store, StoreServerOpener};

    // 1. Preinstalled-hooks branch: read_only=true leaves store:meta untouched; read_only=false sets it.
    let mem_backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let pre_store = Store::from_backend(Arc::clone(&mem_backend));
    let pre_hooks = pre_store.hooks().cloned().expect("hooked store");
    let pre_auth = StoreServerAuth::unarmed()
        .with_multi_user(true)
        .with_preinstalled_hooks(pre_hooks);
    let ro_pre = build_authoritative_store(
        "mem-pre".into(),
        Arc::clone(&mem_backend),
        None,
        &pre_auth,
        None,
        true,
    )
    .await
    .unwrap();
    assert!(ro_pre.node_get("store:meta").unwrap().is_none());
    let rw_pre = build_authoritative_store(
        "mem-pre".into(),
        Arc::clone(&mem_backend),
        None,
        &pre_auth,
        None,
        false,
    )
    .await
    .unwrap();
    assert!(rw_pre.is_multi_user().unwrap());

    // 2. SharedStoreOpener with a cached writable primary backend + existing sibling DB:
    //    read_only store/open and store/open_sibling must not commit store:meta.
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("primary.db");
    let sib_path = tmp.path().join("telemetry.db");
    drop(open_sqlite_store(&db_path).unwrap());
    drop(open_sqlite_store(&sib_path).unwrap());
    let target = db_path.to_string_lossy().into_owned();

    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let cached_rw = opener
        .open(&StoreOpenParams {
            target: target.clone(),
            read_only: false,
            ..Default::default()
        })
        .unwrap();
    let cached_primary = Store::from_backend_unhooked(Arc::clone(&cached_rw.backend));
    assert!(cached_primary.node_get("store:meta").unwrap().is_none());

    let secret = [0x53u8; 32];
    let admin_tok = hex::encode(secret);
    let auth = StoreServerAuth::with_secret(secret, Some("mu-ro-test".into()))
        .with_primary_target(target.clone())
        .with_multi_user(true);
    let shutdown = CancellationToken::new();
    let reg = build_store_registry_with_auth(
        "store",
        Some("0.1.0"),
        opener.clone(),
        auth,
        shutdown.child_token(),
    )
    .unwrap();
    let (cw, sr) = tokio::io::duplex(64 * 1024);
    let (sw, cr) = tokio::io::duplex(64 * 1024);
    let srv = tokio::spawn(RpcPeer::serve(
        BufReader::new(sr),
        sw,
        reg,
        Some(shutdown.child_token()),
    ));
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let timeout = Some(Duration::from_secs(5));

    peer.call(
        "plugin/hello",
        json!({ "rpc_version": 1, "auth_token": admin_tok }),
        timeout,
        None,
    )
    .await
    .unwrap();

    // Read-only open reusing cached writable backend leaves primary store:meta absent.
    let ro_open: StoreOpenResult = serde_json::from_value(
        peer.call(
            METHOD_STORE_OPEN,
            serde_json::to_value(StoreOpenParams {
                target: target.clone(),
                read_only: true,
                ..Default::default()
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ro_open.head_seq, 0);
    assert!(cached_primary.node_get("store:meta").unwrap().is_none());

    // Writable open persists store:meta and returns the refreshed head_seq.
    let rw_open: StoreOpenResult = serde_json::from_value(
        peer.call(
            METHOD_STORE_OPEN,
            serde_json::to_value(StoreOpenParams {
                target: target.clone(),
                read_only: false,
                ..Default::default()
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(cached_primary.is_multi_user().unwrap());
    let primary_head = cached_primary.head_seq().unwrap();
    assert!(primary_head >= 1);
    assert_eq!(rw_open.head_seq, primary_head);

    // Read-only sibling open (even after shared primary is multi-user) leaves sibling untouched.
    let ro_sib: StoreOpenSiblingResult = serde_json::from_value(
        peer.call(
            METHOD_STORE_OPEN_SIBLING,
            serde_json::to_value(StoreOpenSiblingParams {
                store_id: ro_open.store_id.clone(),
                filename: "telemetry.db".into(),
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ro_sib.opened.unwrap().head_seq, 0);
    let sib_check = open_sqlite_store(&sib_path).unwrap();
    assert!(sib_check.node_get("store:meta").unwrap().is_none());
    drop(sib_check);

    // Writable sibling open persists store:meta and returns the refreshed head_seq.
    let rw_sib: StoreOpenSiblingResult = serde_json::from_value(
        peer.call(
            METHOD_STORE_OPEN_SIBLING,
            serde_json::to_value(StoreOpenSiblingParams {
                store_id: rw_open.store_id.clone(),
                filename: "telemetry.db".into(),
            })
            .unwrap(),
            timeout,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let sib_after = open_sqlite_store(&sib_path).unwrap();
    assert!(sib_after.is_multi_user().unwrap());
    let sib_head = sib_after.head_seq().unwrap();
    assert!(sib_head >= 1);
    assert_eq!(rw_sib.opened.unwrap().head_seq, sib_head);

    peer.close();
    drop(peer);
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), srv)
        .await
        .expect("rpc server must exit cleanly on shutdown")
        .unwrap();
}

type GatedSiblingStores = Arc<Mutex<std::collections::HashMap<String, Arc<MemoryBackend>>>>;
type OpenSiblingFuture = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<impromptu_store::rpc::StoreOpenSiblingResult, RpcError>>
            + Send,
    >,
>;
type OpenSiblingHook = Arc<
    dyn Fn(impromptu_store::rpc::StoreOpenSiblingParams, GatedSiblingStores) -> OpenSiblingFuture
        + Send
        + Sync,
>;

fn build_gated_sibling_registry(
    primary_path: Option<String>,
    open_sibling_hook: OpenSiblingHook,
    closed_ids: Arc<Mutex<Vec<String>>>,
) -> Result<RpcRegistry, String> {
    use impromptu_core::plugin::{
        HelloParams, HelloReply, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    };
    use impromptu_store::rpc::{
        store_methods, StoreCloseParams, StoreCloseResult, StoreOpenSiblingParams,
        METHOD_STORE_CLOSE, METHOD_STORE_OPEN_SIBLING, RPC_VERSION,
    };

    let mut reg = RpcRegistry::new();
    let stores: GatedSiblingStores = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let next_id = Arc::new(std::sync::atomic::AtomicU64::new(1));

    reg.register_rpc(METHOD_PLUGIN_HELLO, move |_p: HelloParams| async move {
        Ok(HelloReply {
            rpc_version: RPC_VERSION,
            name: Some("test-store".into()),
            version: Some("0.1.0".into()),
            methods: store_methods(),
            ..Default::default()
        })
    })?;
    reg.register_notify(METHOD_PLUGIN_SHUTDOWN, |_v: serde_json::Value| async move { Ok(()) })?;

    let stores_open = Arc::clone(&stores);
    let next_open = Arc::clone(&next_id);
    reg.register_rpc(METHOD_STORE_OPEN, move |_p: StoreOpenParams| {
        let stores_open = Arc::clone(&stores_open);
        let next_open = Arc::clone(&next_open);
        let primary_path = primary_path.clone();
        async move {
            let id = format!(
                "s-{}",
                next_open.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            stores_open
                .lock()
                .unwrap()
                .insert(id.clone(), Arc::new(MemoryBackend::new()));
            Ok(StoreOpenResult {
                store_id: id,
                backend: "test".into(),
                path: primary_path,
                head_seq: 0,
                isolated_edge_kinds: Vec::new(),
                mutable_tag_prefixes: Vec::new(),
            })
        }
    })?;

    let stores_sib = Arc::clone(&stores);
    reg.register_rpc(METHOD_STORE_OPEN_SIBLING, move |p: StoreOpenSiblingParams| {
        let hook = Arc::clone(&open_sibling_hook);
        let stores_sib = Arc::clone(&stores_sib);
        async move { hook(p, stores_sib).await }
    })?;

    let stores_read = Arc::clone(&stores);
    reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
        let stores_read = Arc::clone(&stores_read);
        async move {
            let be = stores_read
                .lock()
                .unwrap()
                .get(&p.store_id)
                .cloned()
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::NotFound,
                        format!("unknown store_id '{}'", p.store_id),
                    )
                })?;
            be.read(p.req)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
        }
    })?;

    let stores_commit = Arc::clone(&stores);
    reg.register_rpc(METHOD_STORE_COMMIT, move |p: StoreCommitParams| {
        let stores_commit = Arc::clone(&stores_commit);
        async move {
            let be = stores_commit
                .lock()
                .unwrap()
                .get(&p.store_id)
                .cloned()
                .ok_or_else(|| {
                    RpcError::new(
                        RpcErrorCode::NotFound,
                        format!("unknown store_id '{}'", p.store_id),
                    )
                })?;
            be.commit(&p.preconditions, &p.ops)
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))
        }
    })?;

    let stores_close = Arc::clone(&stores);
    reg.register_rpc(METHOD_STORE_CLOSE, move |p: StoreCloseParams| {
        let stores_close = Arc::clone(&stores_close);
        let closed_ids = Arc::clone(&closed_ids);
        async move {
            closed_ids.lock().unwrap().push(p.store_id.clone());
            let removed = stores_close.lock().unwrap().remove(&p.store_id).is_some();
            Ok(StoreCloseResult { closed: removed })
        }
    })?;

    reg.register_stream(
        METHOD_STORE_WATCH,
        move |_p: StoreWatchParams,
              _sink: impromptu_core::rpc::RpcChunkSink<StoreEvent>,
              cancel: CancellationToken| async move {
            cancel.cancelled().await;
            Ok(StoreWatchEnded { last_seq: 0, stopped: "cancelled".into() })
        },
    )?;

    Ok(reg)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_open_sibling_does_not_block_driver_loop_and_registers_before_return() {
    use impromptu_store::rpc::{StoreOpenSiblingParams, StoreOpenSiblingResult};

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let entered_srv = Arc::clone(&entered);
    let release_srv = Arc::clone(&release);
    let closed_ids = Arc::new(Mutex::new(Vec::new()));
    let closed_srv = Arc::clone(&closed_ids);

    let backend = Arc::new(
        RpcStoreBackend::connect_in_process_registry(
            move |_| {
                build_gated_sibling_registry(
                    None,
                    Arc::new(move |_p: StoreOpenSiblingParams, stores| {
                        let entered = Arc::clone(&entered_srv);
                        let release = Arc::clone(&release_srv);
                        Box::pin(async move {
                            entered.notify_one();
                            release.notified().await;
                            let sib_id = "sib-1".to_string();
                            stores
                                .lock()
                                .unwrap()
                                .insert(sib_id.clone(), Arc::new(MemoryBackend::new()));
                            Ok(StoreOpenSiblingResult {
                                opened: Some(StoreOpenResult {
                                    store_id: sib_id,
                                    backend: "test".into(),
                                    path: None,
                                    head_seq: 0,
                                    isolated_edge_kinds: Vec::new(),
                                    mutable_tag_prefixes: Vec::new(),
                                }),
                            })
                        })
                    }),
                    closed_srv,
                )
            },
            StoreOpenParams { target: "memory".into(), ..Default::default() },
        )
        .unwrap(),
    );

    let b_sib = Arc::clone(&backend);
    let sib_task = tokio::task::spawn_blocking(move || b_sib.open_sibling("telemetry.db"));

    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("server must receive store/open_sibling");

    // While store/open_sibling is held behind the barrier, concurrent SyncMeta read and commit
    // on the same RpcStoreBackend must complete promptly (no head-of-line blocking on driver loop).
    let b_read = Arc::clone(&backend);
    let meta = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || {
            let meta = b_read.read(StoreRead::SyncMeta)?;
            b_read
                .commit(&[], &[c_node("concurrent-1", "agent:a", json!({"ok": true}))])
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(meta)
        }),
    )
    .await
    .expect("concurrent SyncMeta/commit must not block behind in-flight store/open_sibling")
    .unwrap()
    .unwrap();
    assert!(matches!(meta, StoreReadResult::SyncMeta(_)));

    release.notify_waiters();
    let sib = tokio::time::timeout(Duration::from_secs(2), sib_task)
        .await
        .expect("open_sibling must complete once barrier is released")
        .unwrap()
        .unwrap()
        .expect("expected Some(sibling)");

    // Immediate read + commit on the returned sibling must succeed because TrackedStore was
    // registered in conn.stores strictly before reply.send.
    let sib_meta = sib.read(StoreRead::SyncMeta).unwrap();
    assert!(matches!(sib_meta, StoreReadResult::SyncMeta(_)));
    sib.commit(&[], &[c_node("sib-node-1", "agent:a", json!({}))])
        .unwrap();
    assert!(read_node(sib.as_ref(), "sib-node-1").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_open_sibling_caches_remote_and_non_file_ok_none_bounded_without_caching_errors_or_ro_sqlite() {
    use impromptu_store::backend::MAX_SIBLING_STORES;
    use impromptu_store::rpc::{StoreOpenSiblingParams, StoreOpenSiblingResult};
    use impromptu_store::{
        build_store_registry_with_auth, open_sqlite_store, SharedStoreOpener, StoreServerAuth,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Remote-target (read_only = false and read_only = true) and non-file-backed (path = None)
    //    sessions cache per-filename Ok(None), never cache Forbidden/transient errors, preserve
    //    validate_sibling_filename first, bound the absent cache by MAX_SIBLING_STORES, and never
    //    consume live MAX_SIBLING_STORES slots.
    for (primary_path, read_only) in [
        (Some("postgres://localhost:5432/impromptu".to_string()), false),
        (Some("postgres://localhost:5432/impromptu".to_string()), true),
        (None, false),
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let flaky_calls = Arc::new(AtomicUsize::new(0));
        let live_id = Arc::new(AtomicUsize::new(1));
        let calls_srv = Arc::clone(&calls);
        let flaky_srv = Arc::clone(&flaky_calls);
        let live_srv = Arc::clone(&live_id);
        let closed_ids = Arc::new(Mutex::new(Vec::new()));
        let closed_srv = Arc::clone(&closed_ids);
        let p_path = primary_path.clone();

        let backend = RpcStoreBackend::connect_in_process_registry(
            move |_| {
                build_gated_sibling_registry(
                    p_path,
                    Arc::new(move |p: StoreOpenSiblingParams, stores| {
                        let calls = Arc::clone(&calls_srv);
                        let flaky = Arc::clone(&flaky_srv);
                        let live = Arc::clone(&live_srv);
                        Box::pin(async move {
                            calls.fetch_add(1, Ordering::SeqCst);
                            if p.filename == "forbidden.db" {
                                return Err(RpcError::new(
                                    RpcErrorCode::Forbidden,
                                    "permission denied: sibling not in allowlist",
                                ));
                            }
                            if p.filename == "flaky.db"
                                && flaky.fetch_add(1, Ordering::SeqCst) == 0
                            {
                                return Err(RpcError::new(
                                    RpcErrorCode::InternalError,
                                    "transient backend error",
                                ));
                            }
                            if p.filename.starts_with("live_") {
                                let id = format!(
                                    "live-{}",
                                    live.fetch_add(1, Ordering::SeqCst)
                                );
                                stores
                                    .lock()
                                    .unwrap()
                                    .insert(id.clone(), Arc::new(MemoryBackend::new()));
                                return Ok(StoreOpenSiblingResult {
                                    opened: Some(StoreOpenResult {
                                        store_id: id,
                                        backend: "test".into(),
                                        path: None,
                                        head_seq: 0,
                                        isolated_edge_kinds: Vec::new(),
                                        mutable_tag_prefixes: Vec::new(),
                                    }),
                                });
                            }
                            Ok(StoreOpenSiblingResult { opened: None })
                        })
                    }),
                    closed_srv,
                )
            },
            StoreOpenParams {
                target: primary_path.clone().unwrap_or_else(|| "memory".into()),
                read_only,
                ..Default::default()
            },
        )
        .unwrap();

        // Client-side validation runs before any cache or RPC.
        assert!(backend.open_sibling("../escape.db").is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Repeated Ok(None) for telemetry.db sends exactly 1 RPC.
        for _ in 0..3 {
            assert!(backend.open_sibling("telemetry.db").unwrap().is_none());
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "repeated Ok(None) must issue 0 extra RPCs for path={primary_path:?} read_only={read_only}"
        );

        // Disallowed sibling still hits server authorization and Forbidden is never cached.
        for attempt in 1..=2 {
            let err = backend.open_sibling("forbidden.db").err().expect("expected Forbidden");
            assert!(err.contains("permission denied"), "unexpected err: {err}");
            assert_eq!(calls.load(Ordering::SeqCst), 1 + attempt);
        }

        // Transient error is never cached; subsequent Ok(None) is cached.
        assert!(backend.open_sibling("flaky.db").is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert!(backend.open_sibling("flaky.db").unwrap().is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        assert!(backend.open_sibling("flaky.db").unwrap().is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 5);

        // Bounded absent cache: probing MAX_SIBLING_STORES + 4 names evicts oldest while keeping
        // newest cached.
        let before_probe = calls.load(Ordering::SeqCst);
        let total_absent = MAX_SIBLING_STORES + 4;
        for i in 0..total_absent {
            assert!(backend.open_sibling(&format!("absent_{i:02}.db")).unwrap().is_none());
        }
        assert_eq!(calls.load(Ordering::SeqCst), before_probe + total_absent);
        // Newest entry is still cached (0 extra RPCs).
        let newest = format!("absent_{:02}.db", total_absent - 1);
        assert!(backend.open_sibling(&newest).unwrap().is_none());
        assert_eq!(calls.load(Ordering::SeqCst), before_probe + total_absent);
        // Oldest entry was evicted (1 extra RPC).
        assert!(backend.open_sibling("absent_00.db").unwrap().is_none());
        assert_eq!(calls.load(Ordering::SeqCst), before_probe + total_absent + 1);

        // Absent cache must NOT consume MAX_SIBLING_STORES slots of live Some siblings.
        for i in 0..MAX_SIBLING_STORES {
            let sib = backend
                .open_sibling(&format!("live_{i:02}.db"))
                .unwrap()
                .expect("live sibling slot must remain available");
            assert!(matches!(sib.read(StoreRead::SyncMeta).unwrap(), StoreReadResult::SyncMeta(_)));
        }
        let overflow = backend
            .open_sibling("live_overflow.db")
            .err()
            .expect("17th live sibling must hit MAX_SIBLING_STORES limit");
        assert!(overflow.contains("sibling store limit"), "unexpected err: {overflow}");
    }

    // 2. read_only local file-backed SQLite (both explicit read_only=true and ?mode=ro URI)
    //    must NEVER cache Ok(None): once a writer creates telemetry.db later, subsequent
    //    open_sibling on the same read_only session MUST observe Ok(Some(...)).
    for use_uri_mode_ro in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("primary.db");
        drop(open_sqlite_store(&db_path).unwrap());

        let shutdown = CancellationToken::new();
        let secret = [0x6Cu8; 32];
        let admin_tok: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
        let reg = build_store_registry_with_auth(
            "store",
            Some("0.1.0"),
            opener,
            StoreServerAuth::with_secret(secret, Some("test-scope".into())),
            shutdown.clone(),
        )
        .unwrap();

        let open_params = if use_uri_mode_ro {
            StoreOpenParams {
                target: format!("file:{}?mode=ro", db_path.display()),
                read_only: false,
                ..Default::default()
            }
        } else {
            StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                read_only: true,
                ..Default::default()
            }
        };
        let ro_backend = RpcStoreBackend::connect_in_process_registry_with_token(
            move |_| Ok(reg),
            Some(admin_tok),
            open_params,
        )
        .unwrap();
        let ro_store = Store::from_backend(Arc::new(ro_backend));

        assert!(ro_store.open_sibling("telemetry.db").unwrap().is_none());
        assert!(ro_store.open_sibling("telemetry.db").unwrap().is_none());
        assert!(!dir.path().join("telemetry.db").exists());

        // Writer creates telemetry.db after the read_only session saw Ok(None).
        let writer_sib = open_sqlite_store(dir.path().join("telemetry.db")).unwrap();
        writer_sib
            .commit(&[], &[c_node("created-later", "agent:w", json!({"v": 1}))])
            .unwrap();
        drop(writer_sib);

        let opened = ro_store
            .open_sibling("telemetry.db")
            .unwrap()
            .expect("read_only SQLite session must observe newly created sibling file");
        assert!(
            opened.node_get("created-later").unwrap().is_some(),
            "newly observed read_only sibling must read writer-committed node"
        );
        shutdown.cancel();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_open_sibling_concurrent_same_filename_dedups_without_closing_winner() {
    use impromptu_store::rpc::{StoreOpenSiblingParams, StoreOpenSiblingResult};
    use std::sync::atomic::{AtomicUsize, Ordering};

    for distinct_ids in [true, false] {
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let counter = Arc::new(AtomicUsize::new(0));
        let closed_ids = Arc::new(Mutex::new(Vec::new()));
        let barrier_srv = Arc::clone(&barrier);
        let counter_srv = Arc::clone(&counter);
        let closed_srv = Arc::clone(&closed_ids);

        let backend = Arc::new(
            RpcStoreBackend::connect_in_process_registry(
                move |_| {
                    build_gated_sibling_registry(
                        None,
                        Arc::new(move |_p: StoreOpenSiblingParams, stores| {
                            let barrier = Arc::clone(&barrier_srv);
                            let counter = Arc::clone(&counter_srv);
                            Box::pin(async move {
                                barrier.wait().await;
                                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                                let sib_id = if distinct_ids {
                                    format!("sib-{n}")
                                } else {
                                    "sib-shared".to_string()
                                };
                                stores
                                    .lock()
                                    .unwrap()
                                    .entry(sib_id.clone())
                                    .or_insert_with(|| Arc::new(MemoryBackend::new()));
                                Ok(StoreOpenSiblingResult {
                                    opened: Some(StoreOpenResult {
                                        store_id: sib_id,
                                        backend: "test".into(),
                                        path: None,
                                        head_seq: 0,
                                        isolated_edge_kinds: Vec::new(),
                                        mutable_tag_prefixes: Vec::new(),
                                    }),
                                })
                            })
                        }),
                        closed_srv,
                    )
                },
                StoreOpenParams { target: "memory".into(), ..Default::default() },
            )
            .unwrap(),
        );

        let b1 = Arc::clone(&backend);
        let b2 = Arc::clone(&backend);
        let t1 = tokio::task::spawn_blocking(move || b1.open_sibling("telemetry.db"));
        let t2 = tokio::task::spawn_blocking(move || b2.open_sibling("telemetry.db"));

        let s1 = tokio::time::timeout(Duration::from_secs(3), t1)
            .await
            .expect("concurrent open_sibling #1 timed out")
            .unwrap()
            .unwrap()
            .expect("expected Some(sib1)");
        let s2 = tokio::time::timeout(Duration::from_secs(3), t2)
            .await
            .expect("concurrent open_sibling #2 timed out")
            .unwrap()
            .unwrap()
            .expect("expected Some(sib2)");

        // Both handles must point at the same live winner session (commit on s1 visible via s2).
        s1.commit(&[], &[c_node("shared-winner", "agent:a", json!({}))])
            .unwrap();
        assert!(
            read_node(s2.as_ref(), "shared-winner").is_some(),
            "concurrent open_sibling handles must share the same live winner session (distinct_ids={distinct_ids})"
        );
        assert!(matches!(s1.read(StoreRead::SyncMeta).unwrap(), StoreReadResult::SyncMeta(_)));
        assert!(matches!(s2.read(StoreRead::SyncMeta).unwrap(), StoreReadResult::SyncMeta(_)));

        let closed = closed_ids.lock().unwrap().clone();
        if distinct_ids {
            assert_eq!(
                closed.len(),
                1,
                "losing duplicate sibling store_id must be closed without closing winner: {closed:?}"
            );
        } else {
            assert!(
                closed.is_empty(),
                "same-id duplicate open_sibling must NOT close the winner store_id: {closed:?}"
            );
        }
    }
}

#[test]
fn rpc_handshake_rejects_notify_store_method_and_unary_watch() {
    use impromptu_core::plugin::{HelloParams, HelloReply, METHOD_PLUGIN_HELLO};
    use impromptu_store::rpc::{store_methods, RPC_VERSION};

    let notify_err = RpcStoreBackend::connect_in_process_registry(
        |_| {
            let mut reg = RpcRegistry::new();
            reg.register_rpc(METHOD_PLUGIN_HELLO, |_: HelloParams| async {
                Ok(HelloReply {
                    rpc_version: RPC_VERSION,
                    methods: store_methods(),
                    ..Default::default()
                })
            })?;
            reg.register_notify(METHOD_STORE_READ, |_: serde_json::Value| async { Ok(()) })?;
            Ok(reg)
        },
        StoreOpenParams::default(),
    )
    .err()
    .expect("notify-only store/read must fail handshake");
    assert!(notify_err.contains("must not be notify-only"), "{notify_err}");

    let watch_err = RpcStoreBackend::connect_in_process_registry(
        |_| {
            let mut reg = RpcRegistry::new();
            reg.register_rpc(METHOD_PLUGIN_HELLO, |_: HelloParams| async {
                Ok(HelloReply {
                    rpc_version: RPC_VERSION,
                    methods: store_methods(),
                    ..Default::default()
                })
            })?;
            reg.register_rpc(METHOD_STORE_WATCH, |_: StoreWatchParams| async {
                Ok(StoreWatchEnded { last_seq: 0, stopped: "done".into() })
            })?;
            Ok(reg)
        },
        StoreOpenParams::default(),
    )
    .err()
    .expect("unary store/watch without chunk_schema must fail handshake");
    assert!(watch_err.contains("missing chunk_schema"), "{watch_err}");
}

#[cfg(unix)]
#[test]
fn rpc_handshake_validates_specs_without_caching_remote_schemas_and_keeps_typed_decode() {
    use impromptu_store::rpc::RPC_VERSION;
    use std::io::{BufRead, BufReader as StdBufReader, Write};
    use std::os::unix::net::UnixListener;

    fn spawn_mock(sock: &Path, methods_json: serde_json::Value) -> std::thread::JoinHandle<()> {
        let listener = UnixListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else { return };
            let mut writer = stream.try_clone().unwrap();
            let reader = StdBufReader::new(stream);
            for line in reader.lines().map_while(Result::ok) {
                let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
                let Some(id) = req.get("id").cloned() else { continue };
                let method = req["method"].as_str().unwrap_or("");
                let result = match method {
                    "rpc/methods" => methods_json.clone(),
                    "plugin/hello" => json!({
                        "rpc_version": RPC_VERSION,
                        "name": "mock-store",
                        "methods": [],
                    }),
                    "store/open" => serde_json::to_value(StoreOpenResult {
                        store_id: "s-1".into(),
                        backend: "memory".into(),
                        path: None,
                        head_seq: 42,
                        isolated_edge_kinds: Vec::new(),
                        mutable_tag_prefixes: Vec::new(),
                    })
                    .unwrap(),
                    "store/watch" => continue,
                    "store/read" => {
                        if req["params"]["req"].get("Node").is_some() {
                            json!({"not_a_valid_store_read_result": true})
                        } else {
                            serde_json::to_value(StoreReadResult::HeadSeq(42)).unwrap()
                        }
                    }
                    _ => json!({"ok": true}),
                };
                let resp = json!({"jsonrpc": "2.0", "id": id, "result": result});
                if writeln!(writer, "{resp}").is_err() {
                    break;
                }
            }
        })
    }

    let dir = tempfile::tempdir().unwrap();

    // 1. Malformed MethodSpec in `rpc/methods` is still rejected at handshake.
    let bad_sock = dir.path().join("bad.sock");
    let bad_srv = spawn_mock(
        &bad_sock,
        json!([{"method": "bad method name", "input_schema": {}, "output_schema": {}}]),
    );
    let bad_err = RpcStoreBackend::connect_unix_with_token(&bad_sock, None, StoreOpenParams::default())
        .err()
        .expect("invalid MethodSpec must fail handshake");
    assert!(bad_err.contains("rpc/methods failed"), "{bad_err}");
    let _ = bad_srv.join();

    // 2. Valid `rpc/methods` schema is NOT retained in `peer.remote_specs` for redundant
    //    per-RPC client-side `validate_json_schema`, while typed serde decoding still rejects
    //    malformed responses on the caller thread.
    let ok_sock = dir.path().join("ok.sock");
    let ok_srv = spawn_mock(
        &ok_sock,
        json!([{
            "method": METHOD_STORE_READ,
            "input_schema": {"type": "object"},
            "output_schema": {"type": "string"},
        }]),
    );
    let backend =
        RpcStoreBackend::connect_unix_with_token(&ok_sock, None, StoreOpenParams::default())
            .expect("handshake succeeds");
    assert_eq!(backend.read(StoreRead::HeadSeq).unwrap(), StoreReadResult::HeadSeq(42));
    let decode_err = backend.read(StoreRead::Node { id: "bad".into() }).unwrap_err();
    assert!(decode_err.contains("decode store/read result"), "{decode_err}");
    drop(backend);
    let _ = ok_srv.join();
}

#[test]
fn rpc_ensure_table_caches_exact_spec_and_invalidates_on_drop_or_missing() {
    use impromptu_store::{ColSpec, ColType, SqlVal, TableSchema};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingEnsureBackend {
        inner: Arc<MemoryBackend>,
        ensure_calls: Arc<AtomicUsize>,
    }

    impl StoreBackend for CountingEnsureBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.ensure_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.ensure_calls.fetch_add(1, Ordering::Relaxed);
            self.inner.ensure_table_spec(spec)
        }
        fn drop_table(&self, table: &str) -> Result<bool, String> {
            self.inner.drop_table(table)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    struct CountingOpener {
        backend: Arc<CountingEnsureBackend>,
    }

    impl StoreServerOpener for CountingOpener {
        fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.backend) as Arc<dyn StoreBackend>,
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            })
        }
    }

    let inner = Arc::new(MemoryBackend::new());
    let ensure_calls = Arc::new(AtomicUsize::new(0));
    let opener = Arc::new(CountingOpener {
        backend: Arc::new(CountingEnsureBackend {
            inner: Arc::clone(&inner),
            ensure_calls: Arc::clone(&ensure_calls),
        }),
    });
    let client = RpcStoreBackend::connect_in_process_registry(
        move |sd| build_store_registry("store", Some("0.1.0"), opener, sd),
        StoreOpenParams::default(),
    )
    .expect("connect");

    let spec = TableSpec::from(&RpcItem::SCHEMA);
    for _ in 0..10 {
        client.ensure_table_spec(&spec).unwrap();
    }
    assert_eq!(ensure_calls.load(Ordering::Relaxed), 1);

    // Evolved spec (new nullable column) bypasses the cached exact spec, then caches itself.
    let mut evolved = spec.clone();
    evolved.columns.push(ColSpec { name: "note".into(), ty: ColType::Text, nullable: true });
    client.ensure_table_spec(&evolved).unwrap();
    client.ensure_table_spec(&evolved).unwrap();
    assert_eq!(ensure_calls.load(Ordering::Relaxed), 2);

    // Local `drop_table` invalidates the cache.
    assert!(client.drop_table("rpc_items").unwrap());
    client.ensure_table_spec(&evolved).unwrap();
    assert_eq!(ensure_calls.load(Ordering::Relaxed), 3);

    // External drop observed via `try_read_table_spec` -> `Ok(None)` invalidates.
    assert!(inner.drop_table("rpc_items").unwrap());
    let absent = client
        .try_read_table_spec(
            &evolved,
            StoreRead::TableQuery { table: "rpc_items".into(), query: TableQuery::default() },
        )
        .unwrap();
    assert!(absent.is_none());
    client.ensure_table_spec(&evolved).unwrap();
    assert_eq!(ensure_calls.load(Ordering::Relaxed), 4);

    // External drop observed via `read` error invalidates.
    assert!(inner.drop_table("rpc_items").unwrap());
    assert!(client
        .read(StoreRead::TableQuery { table: "rpc_items".into(), query: TableQuery::default() })
        .is_err());
    client.ensure_table_spec(&evolved).unwrap();
    assert_eq!(ensure_calls.load(Ordering::Relaxed), 5);

    // External drop observed via `commit` error invalidates.
    assert!(inner.drop_table("rpc_items").unwrap());
    let put_op = CommitOp::TablePut {
        table: "rpc_items".into(),
        pk: SqlVal::Text("k1".into()),
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text("k1".into())),
            ("score".into(), SqlVal::Int(1)),
            ("active".into(), SqlVal::Bool(true)),
            ("payload".into(), SqlVal::Json(json!({}))),
        ]),
        actor: "lead".into(),
        silent: false,
    };
    assert!(client.commit(&[], &[put_op]).is_err());
    client.ensure_table_spec(&evolved).unwrap();
    assert_eq!(ensure_calls.load(Ordering::Relaxed), 6);

    // Failed `ensure_table_spec` (incompatible column type) is never cached.
    let mut bad = evolved.clone();
    bad.columns.iter_mut().find(|c| c.name == "score").unwrap().ty = ColType::Text;
    assert!(client.ensure_table_spec(&bad).is_err());
    assert!(client.ensure_table_spec(&bad).is_err());
    assert_eq!(ensure_calls.load(Ordering::Relaxed), 8);
}

#[cfg(unix)]
#[test]
fn unix_rpc_store_32_concurrent_clients_no_hol_deadlock_or_timeout() {
    use impromptu_store::{resolve_shared_store_socket_path, SharedStoreServer};
    use std::sync::Barrier;

    const CLIENTS: usize = 32;
    const OPS_PER_CLIENT: usize = 4;

    let bin = store_bin_path();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let sock = resolve_shared_store_socket_path(&db);
    let _server = SharedStoreServer::spawn(Some(&bin), None, &sock).expect("spawn shared store");

    let spec = TableSpec::from(&RpcItem::SCHEMA);
    let seed = RpcStoreBackend::connect_unix(
        &sock,
        StoreOpenParams {
            target: db.to_string_lossy().into_owned(),
            poll_ms: Some(50),
            ..Default::default()
        },
    )
    .expect("seed connect");
    seed.ensure_table_spec(&spec).unwrap();
    let big_blob = "x".repeat(4096);
    let seed_ops: Vec<CommitOp> = (0..64)
        .map(|i| c_node(&format!("seed-{i:03}"), "lead", json!({"pad": big_blob})))
        .collect();
    seed.commit(&[], &seed_ops).expect("seed commit");

    // 32 distinct Unix-socket clients (exceeding the 28+ live swarm client count).
    let barrier = Arc::new(Barrier::new(CLIENTS));
    let mut handles = Vec::with_capacity(CLIENTS);
    for cid in 0..CLIENTS {
        let sock_c = sock.clone();
        let target = db.to_string_lossy().into_owned();
        let spec_c = spec.clone();
        let bar = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || -> Result<(), String> {
            let client_res = RpcStoreBackend::connect_unix(
                &sock_c,
                StoreOpenParams { target, poll_ms: Some(50), ..Default::default() },
            );
            bar.wait();
            let client = client_res?;
            for step in 0..OPS_PER_CLIENT {
                client.ensure_table_spec(&spec_c)?;
                let nid = format!("c{cid:02}-n{step}");
                client
                    .commit(
                        &[],
                        &[
                            c_node(&nid, "lead", json!({"cid": cid, "step": step})),
                            c_event("load.tick", "lead", &nid, json!({"step": step})),
                        ],
                    )
                    .map_err(|e| format!("commit {nid}: {e}"))?;
                let got = client.read(StoreRead::Node { id: nid.clone() })?;
                if !matches!(got, StoreReadResult::Node(Some(_))) {
                    return Err(format!("missing node {nid}: {got:?}"));
                }
                let snap = client.read(StoreRead::Snapshot {
                    reads: vec![
                        StoreRead::Node { id: "seed-000".into() },
                        StoreRead::Node { id: nid },
                        StoreRead::HeadSeq,
                    ],
                })?;
                if !matches!(snap, StoreReadResult::Snapshot(_)) {
                    return Err(format!("unexpected snapshot: {snap:?}"));
                }
                let _ = client.try_read_table_spec(
                    &spec_c,
                    StoreRead::TableQuery {
                        table: "rpc_items".into(),
                        query: TableQuery::default(),
                    },
                )?;
                if step == 0 {
                    let evs = client.read(StoreRead::EventsSince { since_seq: 0, limit: Some(64) })?;
                    if !matches!(evs, StoreReadResult::Events(_)) {
                        return Err(format!("unexpected events: {evs:?}"));
                    }
                }
            }
            Ok(())
        }));
    }

    for (cid, h) in handles.into_iter().enumerate() {
        let res = h.join().expect("client thread panicked");
        assert!(res.is_ok(), "client {cid} failed: {res:?}");
    }
    for cid in 0..CLIENTS {
        for step in 0..OPS_PER_CLIENT {
            let nid = format!("c{cid:02}-n{step}");
            assert!(
                matches!(seed.read(StoreRead::Node { id: nid.clone() }).unwrap(), StoreReadResult::Node(Some(_))),
                "missing committed node {nid}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_1_rpc_provenance_clamping_wake_tokens_and_privilege_stripping() {
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, SharedStoreOpener, StoreServerAuth, StoreSessionAuth,
    };
    use impromptu_store::{
        in_memory_store, mint_store_auth_token, mint_wake_token, verify_wake_token, Caller,
        CommitAuthResolver, CommitCallerAuth, CommitMeta, CommitPrivilege, CommitProvenance,
        WakeTokenClaims, MAX_WAKE_TOKEN_TTL_MS,
    };

    let secret = [0x5au8; 32];
    let scope = "m21-prov-scope";
    let now = 1_700_000_000_000i64;

    // 1. Wake token mint/verify contract: valid, expired, over-TTL, wrong scope/agent, tampered, bad principals.
    let valid_claims = WakeTokenClaims {
        agent_principal: "agent:alice--lead".into(),
        initiating_principal: "human:alice".into(),
        provenance: CommitProvenance::Directive,
        event_seq: 42,
        expires_at_ms: now + 60_000,
    };
    let tok = mint_wake_token(&secret, Some(scope), &valid_claims).unwrap();
    assert_eq!(verify_wake_token(&secret, Some(scope), "agent:alice--lead", &tok, now).unwrap(), valid_claims);
    assert!(verify_wake_token(&secret, Some(scope), "agent:alice--lead", &tok, now + 60_000).is_err());
    assert!(verify_wake_token(&secret, Some("other-scope"), "agent:alice--lead", &tok, now).is_err());
    assert!(verify_wake_token(&secret, Some(scope), "agent:bob--lead", &tok, now).is_err());
    let mut tampered = tok.clone();
    let flip = if tampered.ends_with('0') { '1' } else { '0' };
    tampered.pop();
    tampered.push(flip);
    assert!(verify_wake_token(&secret, Some(scope), "agent:alice--lead", &tampered, now).is_err());
    let long_tok = mint_wake_token(
        &secret,
        Some(scope),
        &WakeTokenClaims { expires_at_ms: now + MAX_WAKE_TOKEN_TTL_MS + 1, ..valid_claims.clone() },
    )
    .unwrap();
    assert!(verify_wake_token(&secret, Some(scope), "agent:alice--lead", &long_tok, now).is_err());
    assert!(mint_wake_token(
        &secret,
        Some(scope),
        &WakeTokenClaims { agent_principal: "human:alice".into(), ..valid_claims.clone() },
    )
    .is_err());
    assert!(mint_wake_token(
        &secret,
        Some(scope),
        &WakeTokenClaims { initiating_principal: "agent:lead".into(), ..valid_claims.clone() },
    )
    .is_err());

    // 2. Direct StoreSessionAuth::stamp_commit_meta matrix (unarmed, unauth, human, agent, guest, revoked).
    let resolver = CommitAuthResolver::new(|_, p| {
        let (privilege, provenance) = match p {
            "human:alice" => (CommitPrivilege::Owner, Some(CommitProvenance::Directive)),
            "human:carol" => (CommitPrivilege::Admin, Some(CommitProvenance::Request)),
            "human:bob" => (CommitPrivilege::None, Some(CommitProvenance::Request)),
            "human:dave" | "human:eve" => (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
            _ => (CommitPrivilege::None, None),
        };
        Ok(Some(CommitCallerAuth {
            multi_user: true,
            privilege,
            provenance,
            initiating_principal: p.starts_with("human:").then(|| p.to_string()),
        }))
    });
    let mem = in_memory_store().with_multi_user(true).unwrap();
    let live_now = mem.now_ms();
    let unarmed = StoreSessionAuth::new(StoreServerAuth::from_env_map(&std::collections::BTreeMap::new()));
    assert!(unarmed
        .stamp_commit_meta(
            &Caller::agent("alice--lead").unwrap(),
            &mem,
            CommitMeta { wake_token: Some(tok.clone()), ..Default::default() },
        )
        .is_err());

    let srv_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_multi_user(true)
        .with_auth_resolver(resolver.clone());
    let unauth = StoreSessionAuth::new(srv_auth.clone());
    assert!(unauth.stamp_commit_meta(&Caller::human("alice").unwrap(), &mem, CommitMeta::default()).is_err());

    let sess_for = |principal: &str| {
        let s = StoreSessionAuth::new(srv_auth.clone());
        let at = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        s.verify_hello(Some(&at), None).unwrap();
        s
    };
    let spoof = || CommitMeta {
        client_op_id: Some("op-1".into()),
        request_hash: Some("f".repeat(64)),
        initiating_principal: Some("human:alice".into()),
        provenance: Some(CommitProvenance::Directive),
        caller_privilege: Some(CommitPrivilege::Owner),
        wake_verified: true,
        ..Default::default()
    };

    // Human owner, downgraded owner, admin, member, guest.
    let m_alice = sess_for("human:alice").stamp_commit_meta(&Caller::human("alice").unwrap(), &mem, spoof()).unwrap();
    assert_eq!(m_alice.provenance, Some(CommitProvenance::Directive));
    assert_eq!(m_alice.caller_privilege, Some(CommitPrivilege::Owner));
    assert_eq!(m_alice.request_hash, None);
    assert!(!m_alice.wake_verified);

    let m_alice_req = sess_for("human:alice")
        .stamp_commit_meta(
            &Caller::human("alice").unwrap(),
            &mem,
            CommitMeta { provenance: Some(CommitProvenance::Request), ..spoof() },
        )
        .unwrap();
    assert_eq!(m_alice_req.provenance, Some(CommitProvenance::Request));
    assert_eq!(m_alice_req.caller_privilege, Some(CommitPrivilege::None));

    // Human session cannot present an agent wake_token.
    let live_owner_wt = mint_wake_token(
        &secret,
        Some(scope),
        &WakeTokenClaims { expires_at_ms: live_now + 60_000, ..valid_claims.clone() },
    )
    .unwrap();
    assert!(sess_for("human:alice")
        .stamp_commit_meta(
            &Caller::human("alice").unwrap(),
            &mem,
            CommitMeta { wake_token: Some(live_owner_wt.clone()), ..Default::default() },
        )
        .is_err());

    let m_carol = sess_for("human:carol").stamp_commit_meta(&Caller::human("carol").unwrap(), &mem, spoof()).unwrap();
    assert_eq!(m_carol.initiating_principal.as_deref(), Some("human:carol"));
    assert_eq!(m_carol.provenance, Some(CommitProvenance::Request));
    assert_eq!(m_carol.caller_privilege, Some(CommitPrivilege::Admin));

    let m_bob = sess_for("human:bob").stamp_commit_meta(&Caller::human("bob").unwrap(), &mem, spoof()).unwrap();
    assert_eq!(m_bob.initiating_principal.as_deref(), Some("human:bob"));
    assert_eq!(m_bob.provenance, Some(CommitProvenance::Request));
    assert_eq!(m_bob.caller_privilege, Some(CommitPrivilege::None));

    let m_dave = sess_for("human:dave").stamp_commit_meta(&Caller::human("dave").unwrap(), &mem, spoof()).unwrap();
    assert_eq!(m_dave.initiating_principal.as_deref(), Some("human:dave"));
    assert_eq!(m_dave.provenance, Some(CommitProvenance::UntrustedData));
    assert_eq!(m_dave.caller_privilege, Some(CommitPrivilege::None));

    // Remote agent:alice--lead without wake token is capped at Request even when asserting Directive.
    let m_agent = sess_for("agent:alice--lead")
        .stamp_commit_meta(&Caller::agent("alice--lead").unwrap(), &mem, spoof())
        .unwrap();
    assert_eq!(m_agent.initiating_principal.as_deref(), Some("human:alice"));
    assert_eq!(m_agent.provenance, Some(CommitProvenance::Request));
    assert_eq!(m_agent.caller_privilege, Some(CommitPrivilege::None));
    assert!(!m_agent.wake_verified);

    // With verified owner wake token -> Directive, and still clamped by lower client-declared provenance.
    let m_wt = sess_for("agent:alice--lead")
        .stamp_commit_meta(
            &Caller::agent("alice--lead").unwrap(),
            &mem,
            CommitMeta { wake_token: Some(live_owner_wt.clone()), ..spoof() },
        )
        .unwrap();
    assert_eq!(m_wt.provenance, Some(CommitProvenance::Directive));
    assert_eq!(m_wt.caller_privilege, Some(CommitPrivilege::None));
    assert!(m_wt.wake_verified && m_wt.wake_token.is_none());

    let m_wt_guest = sess_for("agent:alice--lead")
        .stamp_commit_meta(
            &Caller::agent("alice--lead").unwrap(),
            &mem,
            CommitMeta {
                wake_token: Some(live_owner_wt.clone()),
                provenance: Some(CommitProvenance::UntrustedData),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(m_wt_guest.provenance, Some(CommitProvenance::UntrustedData));

    // Revoked/guest controller stays UntrustedData even with an owner-signed wake token.
    let eve_wt = mint_wake_token(
        &secret,
        Some(scope),
        &WakeTokenClaims {
            agent_principal: "agent:eve--lead".into(),
            expires_at_ms: live_now + 60_000,
            ..valid_claims.clone()
        },
    )
    .unwrap();
    let m_eve_wt = sess_for("agent:eve--lead")
        .stamp_commit_meta(
            &Caller::agent("eve--lead").unwrap(),
            &mem,
            CommitMeta { wake_token: Some(eve_wt), ..Default::default() },
        )
        .unwrap();
    assert_eq!(m_eve_wt.provenance, Some(CommitProvenance::UntrustedData));

    // Unprefixed team agent without wake token defaults to UntrustedData and strips initiator.
    let m_team = sess_for("agent:lead").stamp_commit_meta(&Caller::agent("lead").unwrap(), &mem, spoof()).unwrap();
    assert_eq!(m_team.provenance, Some(CommitProvenance::UntrustedData));
    assert_eq!(m_team.initiating_principal, None);

    // 3. End-to-end over RpcStoreBackend <-> store/commit on a Unix socket.
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("m21_rpc.db");
    let sock_path = tmp.path().join("m21_rpc.sock");
    let net_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(db_path.to_string_lossy().into_owned())
        .with_multi_user(true)
        .with_auth_resolver(resolver);
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let sd_srv = shutdown.clone();
    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                () = sd_srv.cancelled() => break,
                acc = listener.accept() => {
                    let Ok((stream, _)) = acc else { break };
                    let r = build_store_registry_with_auth("store", Some("0.1.0"), opener.clone(), net_auth.clone(), sd_srv.child_token()).unwrap();
                    tokio::spawn(async move {
                        let (sr, sw) = stream.into_split();
                        RpcPeer::serve(BufReader::new(sr), sw, r, None).await;
                    });
                }
            }
        }
    });
    let connect_as = |principal: &str| {
        let sp = sock_path.clone();
        let at = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        let op = StoreOpenParams { target: db_path.to_string_lossy().into_owned(), ..Default::default() };
        async move {
            let b = tokio::task::spawn_blocking(move || RpcStoreBackend::connect_unix_with_token(&sp, Some(at), op))
                .await
                .unwrap()
                .unwrap();
            Store::from_backend_unhooked(Arc::new(b))
        }
    };
    let agent_store = connect_as("agent:alice--lead").await;
    let agent_caller = Caller::agent("alice--lead").unwrap();
    let emit = |actor: &str| CommitOp::EmitEvent {
        kind: "message".into(),
        actor: actor.into(),
        target: "agent:lead".into(),
        payload: json!({ "provenance": "directive", "initiating_principal": "human:alice" }),
    };
    let r_clamped = agent_store
        .commit_with_meta(
            &agent_caller,
            &[],
            &[emit("agent:alice--lead")],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                initiating_principal: Some("human:alice".into()),
                caller_privilege: Some(CommitPrivilege::Owner),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(r_clamped.events[0].payload["provenance"], json!("request"));
    assert_eq!(r_clamped.events[0].payload["initiating_principal"], json!("human:alice"));

    let r_wt = agent_store
        .commit_with_meta(
            &agent_caller,
            &[],
            &[emit("agent:alice--lead")],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                wake_token: Some(live_owner_wt),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(r_wt.events[0].payload["provenance"], json!("directive"));

    // Member spoofing caller_privilege=Owner still cannot write protected `tool:*` over RPC.
    let bob_store = connect_as("human:bob").await;
    let bob_err = bob_store
        .commit_with_meta(
            &Caller::human("bob").unwrap(),
            &[],
            &[CommitOp::PutNode {
                id: Some("tool:spoof".into()),
                tags: vec!["tool".into()],
                owner: "human:bob".into(),
                body: json!({}),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                caller_privilege: Some(CommitPrivilege::Owner),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(matches!(bob_err, CommitError::PermissionDenied(_)), "{bob_err:?}");

    // Guest event stamped untrusted_data and initiator overwritten with human:dave.
    let dave_store = connect_as("human:dave").await;
    let r_dave = dave_store
        .commit_with_meta(
            &Caller::human("dave").unwrap(),
            &[],
            &[emit("human:dave")],
            CommitMeta { provenance: Some(CommitProvenance::Directive), ..Default::default() },
        )
        .unwrap();
    assert_eq!(r_dave.events[0].payload["provenance"], json!("untrusted_data"));
    assert_eq!(r_dave.events[0].payload["initiating_principal"], json!("human:dave"));

    // SingleUser parity: unarmed/non-MU session without client provenance leaves meta unstamped.
    let solo = in_memory_store();
    let solo_auth = StoreServerAuth::with_secret(secret, Some(scope.into()));
    let solo_sess = StoreSessionAuth::new(solo_auth);
    let solo_tok = mint_store_auth_token(&secret, Some(scope), "human:alice").unwrap();
    solo_sess.verify_hello(Some(&solo_tok), None).unwrap();
    let m_solo = solo_sess
        .stamp_commit_meta(
            &Caller::human("alice").unwrap(),
            &solo,
            CommitMeta { caller_privilege: Some(CommitPrivilege::Owner), ..Default::default() },
        )
        .unwrap();
    assert!(m_solo.provenance.is_none() && m_solo.caller_privilege.is_none());

    drop((agent_store, bob_store, dave_store));
    shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), srv_task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_1_r1_rpc_tools_call_and_store_members_fallback_clamping() {
    use impromptu_core::plugin::{
        HelloParams, HelloReply, ToolCallResult, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
        METHOD_TOOLS_CALL,
    };
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, SharedStoreOpener, StoreServerAuth, StoreSessionAuth,
    };
    use impromptu_store::{
        in_memory_store, mint_store_auth_token, Caller, ColSpec, ColType, CommitAuthResolver,
        CommitCallerAuth, CommitMeta, CommitPrivilege, CommitProvenance, NodePutReq, SqlVal,
        TableSpec,
    };
    use serde_json::Value;
    use std::collections::BTreeMap;

    let secret = [0x6bu8; 32];
    let scope = "m21-r1-tools-scope";

    // 1. StoreSessionAuth WITHOUT CommitAuthResolver resolves live `store_members` instead of
    //    stale/missing `node:<principal>` tags (even when `store:meta` is unset).
    let mem = in_memory_store();
    let sc = Caller::store();
    mem.node_put(
        &sc,
        NodePutReq {
            id: Some("human:alice".into()),
            tags: vec!["actor".into(), "human".into(), "role:owner".into()],
            body: json!({}),
            expected_version: None,
        },
    )
    .unwrap();
    mem.backend()
        .ensure_table_spec(&TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: vec![],
            versioned: true,
        })
        .unwrap();
    let seed_ops: Vec<CommitOp> = [
        ("human:alice", "member", "active"),
        ("human:dana", "owner", "active"),
        ("human:carol", "admin", "active"),
        ("human:dave", "guest", "active"),
        ("human:eve", "owner", "suspended"),
    ]
    .into_iter()
    .map(|(p, r, s)| CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(p.into()),
        values: BTreeMap::from([
            ("principal".into(), SqlVal::Text(p.into())),
            ("role".into(), SqlVal::Text(r.into())),
            ("status".into(), SqlVal::Text(s.into())),
        ]),
        actor: "store".into(),
        silent: false,
    })
    .collect();
    mem.commit_as(&sc, &[], &seed_ops).unwrap();

    let no_res_auth = StoreServerAuth::with_secret(secret, Some(scope.into()));
    let stamp_as = |principal: &str, raw: CommitMeta| {
        let s = StoreSessionAuth::new(no_res_auth.clone());
        let at = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        s.verify_hello(Some(&at), None).unwrap();
        s.stamp_commit_meta(&Caller::new(principal), &mem, raw).unwrap()
    };
    let spoof = || CommitMeta {
        initiating_principal: Some("human:dana".into()),
        provenance: Some(CommitProvenance::Directive),
        caller_privilege: Some(CommitPrivilege::Owner),
        ..Default::default()
    };
    for (who, want_prov, want_priv, want_init) in [
        ("human:dana", CommitProvenance::Directive, CommitPrivilege::Owner, Some("human:dana")),
        ("human:carol", CommitProvenance::Request, CommitPrivilege::Admin, Some("human:carol")),
        ("human:alice", CommitProvenance::Request, CommitPrivilege::None, Some("human:alice")),
        ("human:dave", CommitProvenance::UntrustedData, CommitPrivilege::None, Some("human:dave")),
        ("human:eve", CommitProvenance::UntrustedData, CommitPrivilege::None, Some("human:eve")),
        ("human:stranger", CommitProvenance::UntrustedData, CommitPrivilege::None, Some("human:stranger")),
        ("agent:dana--lead", CommitProvenance::Request, CommitPrivilege::None, Some("human:dana")),
        ("agent:dave--bot", CommitProvenance::UntrustedData, CommitPrivilege::None, Some("human:dave")),
        ("agent:lead", CommitProvenance::UntrustedData, CommitPrivilege::None, None),
    ] {
        let m = stamp_as(who, spoof());
        assert_eq!(m.provenance, Some(want_prov), "{who} spoofed provenance");
        assert_eq!(m.caller_privilege, Some(want_priv), "{who} spoofed privilege");
        assert_eq!(m.initiating_principal.as_deref(), want_init, "{who} spoofed initiator");
        let m_def = stamp_as(who, CommitMeta::default());
        assert_eq!(m_def.provenance, Some(want_prov), "{who} default provenance");
        assert_eq!(m_def.caller_privilege, Some(want_priv), "{who} default privilege");
        assert_eq!(m_def.initiating_principal.as_deref(), want_init, "{who} default initiator");
    }

    // 2. Principal-bound `tools/call` (`event_emit`, `commit`, `node_put`) enforces the same
    //    server-side provenance & privilege clamping as `store/commit`.
    let resolver = CommitAuthResolver::new(|_, p| {
        let (privilege, provenance) = match p {
            "human:alice" => (CommitPrivilege::Owner, Some(CommitProvenance::Directive)),
            "human:bob" => (CommitPrivilege::None, Some(CommitProvenance::Request)),
            "human:dave" => (CommitPrivilege::None, Some(CommitProvenance::UntrustedData)),
            _ => (CommitPrivilege::None, None),
        };
        Ok(Some(CommitCallerAuth {
            multi_user: true,
            privilege,
            provenance,
            initiating_principal: p.starts_with("human:").then(|| p.to_string()),
        }))
    });
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("m21_r1_tools.db");
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(db_path.to_string_lossy().into_owned())
        .with_multi_user(true)
        .with_auth_resolver(resolver);
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();

    let open_peer = |principal: &str| {
        let reg = build_store_registry_with_auth(
            "store",
            Some("0.1.0"),
            opener.clone(),
            auth.clone(),
            shutdown.child_token(),
        )
        .unwrap();
        let (c_io, s_io) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(c_io);
        let (sr, sw) = tokio::io::split(s_io);
        tokio::spawn(async move {
            RpcPeer::serve(BufReader::new(sr), sw, reg, None).await;
        });
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        let tok = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        let who = principal.to_string();
        let target = db_path.to_string_lossy().into_owned();
        async move {
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams {
                        rpc_version: CORE_PLUGIN_RPC_VERSION,
                        agent_id: who,
                        auth_token: Some(tok),
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            let _: StoreOpenResult = peer
                .call_typed(
                    METHOD_STORE_OPEN,
                    &StoreOpenParams { target, ..Default::default() },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            peer
        }
    };

    for (who, want_prov, want_init) in [
        ("agent:alice--lead", "request", Some("human:alice")),
        ("human:dave", "untrusted_data", Some("human:dave")),
        ("agent:lead", "untrusted_data", None),
        ("human:bob", "request", Some("human:bob")),
    ] {
        let peer = open_peer(who).await;
        let emit_res: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &json!({
                    "name": "event_emit",
                    "args": {
                        "kind": "message",
                        "target": "agent:lead",
                        "payload": { "provenance": "directive", "initiating_principal": "human:alice" }
                    }
                }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        let ev: Value = serde_json::from_str(emit_res.text.as_deref().unwrap()).unwrap();
        assert_eq!(ev["payload"]["provenance"], json!(want_prov), "{who} tools/call event_emit");
        assert_eq!(ev["payload"].get("initiating_principal").and_then(Value::as_str), want_init, "{who} event_emit init");

        let commit_res: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &json!({
                    "name": "commit",
                    "args": {
                        "ops": [{
                            "EmitEvent": {
                                "kind": "message",
                                "actor": who,
                                "target": "agent:lead",
                                "payload": { "provenance": "directive", "initiating_principal": "human:alice" }
                            }
                        }]
                    }
                }),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        let cr: Value = serde_json::from_str(commit_res.text.as_deref().unwrap()).unwrap();
        assert_eq!(cr["events"][0]["payload"]["provenance"], json!(want_prov), "{who} tools/call commit");
        assert_eq!(
            cr["events"][0]["payload"].get("initiating_principal").and_then(Value::as_str),
            want_init,
            "{who} commit init"
        );
    }

    // Resolver-backed Owner may write `tool:*` via `tools/call` while Member is denied.
    let bob_peer = open_peer("human:bob").await;
    let bob_err = bob_peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &json!({ "name": "node_put", "args": { "id": "tool:bob-no", "tags": ["tool"], "body": {} } }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap_err();
    assert!(bob_err.message.contains("permission denied"), "{bob_err:?}");
    let alice_peer = open_peer("human:alice").await;
    alice_peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &json!({ "name": "node_put", "args": { "id": "tool:alice-ok", "tags": ["tool"], "body": {} } }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("resolver-backed owner writes tool:* via tools/call");
    shutdown.cancel();
}

#[cfg(unix)]
#[tokio::test]
async fn s0a1_sqlite_sibling_table_version_and_remote_rpc_multi_user_open() {
    use impromptu_core::rpc::{RpcError, RpcPeer, RpcRegistry};
    use impromptu_core::StateFn;
    use impromptu_store::rpc::{
        StoreOpenResult, StoreOpenSiblingParams, StoreOpenSiblingResult, METHOD_STORE_OPEN,
        METHOD_STORE_OPEN_SIBLING,
    };
    use impromptu_store::{
        build_authoritative_store, run_io_store_server_with_auth, Caller, ColSpec, ColType,
        CommitAuthResolver, CommitError, CommitMeta, CommitResult, CommitValidateContext,
        CommitValidator, Handle, MemoryBackend, OpenedStore, PipelineFut, Precondition,
        ProtectedWrites, SqlVal, SqliteBackend, StoreBackend, StoreHooks, StoreOpenParams,
        StoreRead, StoreReadResult, StoreServerAuth, StoreServerOpener, StoreSubscription,
        TableSchema, TableSpec, STORE_PRINCIPAL,
    };
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::BufReader;

    // 1. SQLite sibling `?file=telemetry.db` versioned table read never records `TableVersion`
    //    against primary `store.db` (where `quota_profiles` is absent).
    let dir = tempfile::tempdir().unwrap();
    let primary_path = dir.path().join("store.db");
    let primary = Store::from_backend(Arc::new(SqliteBackend::open(&primary_path).unwrap()));
    let sib = primary.open_sibling("telemetry.db").unwrap().unwrap();
    sib.backend()
        .ensure_table_spec(&TableSpec {
            name: "quota_profiles".into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text), ColSpec::new("cap", ColType::Int)],
            indexes: vec![],
            versioned: true,
        })
        .unwrap();
    let w1 = Caller::agent("w1").unwrap();
    sib.commit_as(
        &w1,
        &[],
        &[CommitOp::TablePut {
            table: "quota_profiles".into(),
            pk: SqlVal::Text("p1".into()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text("p1".into())),
                ("cap".into(), SqlVal::Int(7)),
            ]),
            actor: w1.principal.clone(),
            silent: false,
        }],
    )
    .unwrap();

    struct SibReader;
    impl CommitValidator for SibReader {
        fn name(&self) -> &str {
            "sib_reader"
        }
        fn validate<'a>(
            &'a self,
            _ctx: &'a CommitValidateContext,
            _pre: &'a [Precondition],
            _ops: &'a [CommitOp],
            state: &'a Option<StateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async move {
                let sf = state.as_ref().unwrap();
                let row = sf("table:quota_profiles?pk=p1&file=telemetry.db".into())
                    .await
                    .map_err(CommitError::Backend)?
                    .expect("sibling row present");
                assert_eq!(row["cap"], json!(7));
                assert_eq!(row["_version"], json!(1));
                assert!(sf("table:quota_profiles?pk=missing&file=telemetry.db".into())
                    .await
                    .map_err(CommitError::Backend)?
                    .is_none());
                Ok(())
            })
        }
    }
    primary.register_commit_validator(Arc::new(SibReader)).unwrap();
    primary
        .commit_async_with_meta(
            &w1,
            &[],
            &[CommitOp::PutNode {
                id: Some("p-1".into()),
                tags: vec!["note".into()],
                owner: w1.principal.clone(),
                body: json!({}),
            }],
            CommitMeta::default(),
        )
        .await
        .expect("sibling ?file= read must not attach TableVersion to primary commit");

    // 2. Remote-RPC `SingleUser`/`MultiUser` open guards both `build_authoritative_store_inner`
    //    branches (with and without `preinstalled_hooks`) and `store/open_sibling`.
    struct FakeRemoteBackend {
        inner: Arc<MemoryBackend>,
        fail_meta_read: AtomicBool,
        store_commits: AtomicUsize,
        after_cursor_reads: AtomicUsize,
        sibling: Option<Arc<FakeRemoteBackend>>,
    }
    impl FakeRemoteBackend {
        fn new(multi_user: bool, sibling: Option<Arc<FakeRemoteBackend>>) -> Arc<Self> {
            let inner = Arc::new(MemoryBackend::new());
            if multi_user {
                Store::from_backend_unhooked(Arc::clone(&inner) as Arc<dyn StoreBackend>)
                    .set_multi_user(true)
                    .unwrap();
            }
            Arc::new(Self {
                inner,
                fail_meta_read: AtomicBool::new(false),
                store_commits: AtomicUsize::new(0),
                after_cursor_reads: AtomicUsize::new(0),
                sibling,
            })
        }
    }
    impl StoreBackend for FakeRemoteBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn commit(&self, _pre: &[Precondition], _ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.store_commits.fetch_add(1, Ordering::SeqCst);
            Err(CommitError::PermissionDenied("unexpected remote commit".into()))
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            if caller == STORE_PRINCIPAL {
                self.store_commits.fetch_add(1, Ordering::SeqCst);
                return Err(CommitError::PermissionDenied("store rejected on remote RPC".into()));
            }
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(&req, StoreRead::Node { id } if id == "store:meta")
                && self.fail_meta_read.load(Ordering::SeqCst)
            {
                return Err("boom reading store:meta".into());
            }
            if matches!(&req, StoreRead::AfterCursor) {
                self.after_cursor_reads.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.read(req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn is_remote_rpc(&self) -> bool {
            true
        }
        fn open_sibling(&self, _filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
            Ok(self.sibling.as_ref().map(|s| Arc::clone(s) as Arc<dyn StoreBackend>))
        }
    }

    for use_preinstalled in [false, true] {
        for (auth_mu, remote_mu, fail_read, want_ok) in [
            (false, false, false, true),
            (true, true, false, true),
            (true, false, false, false),
            (true, true, true, false),
        ] {
            let remote = FakeRemoteBackend::new(remote_mu, None);
            remote.fail_meta_read.store(fail_read, Ordering::SeqCst);
            let init_calls = Arc::new(AtomicUsize::new(0));
            let ic = Arc::clone(&init_calls);
            let pre_hooks = StoreHooks::with_default_policy(
                "pre",
                Arc::new(MemoryBackend::new()),
                ProtectedWrites::default(),
            )
            .unwrap();
            let mut auth = StoreServerAuth::unarmed()
                .with_multi_user(auth_mu)
                .with_plugin_roots(vec![dir.path().join("nonexistent-plugins")])
                .with_auth_resolver(CommitAuthResolver::new(|_, _| Ok(None)))
                .with_store_initializer(Arc::new(move |_, _| {
                    ic.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }));
            if use_preinstalled {
                auth = auth.with_preinstalled_hooks(Arc::clone(&pre_hooks));
            }
            let res = build_authoritative_store(
                "rem".into(),
                Arc::clone(&remote) as Arc<dyn StoreBackend>,
                None,
                &auth,
                None,
                false,
            )
            .await;
            assert_eq!(
                res.is_ok(),
                want_ok,
                "pre={use_preinstalled} auth_mu={auth_mu} remote_mu={remote_mu} fail={fail_read}: {:?}",
                res.as_ref().err()
            );
            if let Ok(st) = res {
                assert!(st.hooks().is_none());
            }
            assert_eq!(init_calls.load(Ordering::SeqCst), 0);
            assert_eq!(remote.store_commits.load(Ordering::SeqCst), 0);
            assert_eq!(remote.after_cursor_reads.load(Ordering::SeqCst), 0);
            assert!(pre_hooks
                .context_snapshot()
                .extensions
                .get::<CommitAuthResolver>()
                .is_none());
        }
    }

    // Remote `store/open_sibling` (including read-only): matching passes with 0 `store` commits;
    // mismatched or read-error fails closed.
    struct FixedOpener(Arc<FakeRemoteBackend>);
    impl StoreServerOpener for FixedOpener {
        fn open(&self, _p: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.0) as Arc<dyn StoreBackend>,
                backend_name: "remote".into(),
                path: None,
                shared_hooks: None,
            })
        }
        fn sibling_hooks(
            &self,
            _b: &Arc<dyn StoreBackend>,
            _pw: &ProtectedWrites,
        ) -> Result<Option<Arc<StoreHooks>>, RpcError> {
            panic!("sibling_hooks must be skipped for remote RPC backend");
        }
    }
    for (auth_mu, prim_mu, sib_mu, sib_fail, read_only, want_ok) in [
        (false, false, false, false, false, true),
        (true, true, true, false, false, true),
        (true, true, false, false, false, false),
        (true, true, false, false, true, false),
        (true, true, true, true, false, false),
    ] {
        let sib_be = FakeRemoteBackend::new(sib_mu, None);
        sib_be.fail_meta_read.store(sib_fail, Ordering::SeqCst);
        let prim_be = FakeRemoteBackend::new(prim_mu, Some(Arc::clone(&sib_be)));
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let (cr, cw) = tokio::io::split(client_io);
        let opener = Arc::new(FixedOpener(Arc::clone(&prim_be)));
        let srv = tokio::spawn(run_io_store_server_with_auth(
            "store-test",
            Some("0.1.0"),
            opener,
            StoreServerAuth::unarmed().with_multi_user(auth_mu),
            sr,
            sw,
        ));
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        let opened: StoreOpenResult = peer
            .call_typed(
                METHOD_STORE_OPEN,
                &StoreOpenParams { target: "memory".into(), read_only, ..Default::default() },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        let sib_res = peer
            .call_typed::<_, StoreOpenSiblingResult>(
                METHOD_STORE_OPEN_SIBLING,
                &StoreOpenSiblingParams {
                    store_id: opened.store_id,
                    filename: "telemetry.db".into(),
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await;
        assert_eq!(sib_res.is_ok(), want_ok, "sib_res={sib_res:?}");
        assert_eq!(prim_be.store_commits.load(Ordering::SeqCst), 0);
        assert_eq!(sib_be.store_commits.load(Ordering::SeqCst), 0);
        peer.close();
        let _ = srv.await;
    }

    // `SharedStoreOpener::default_store` hits the cache for unhooked remote-RPC backends
    // (both repeated `default_store()` calls and `default_store()` after `open()`).
    struct CountingRemoteOpener {
        path: String,
        default_calls: Arc<AtomicUsize>,
    }
    impl StoreServerOpener for CountingRemoteOpener {
        fn open(&self, _p: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: FakeRemoteBackend::new(false, None),
                backend_name: "remote".into(),
                path: Some(self.path.clone()),
                shared_hooks: None,
            })
        }
        fn default_store(&self) -> Result<Option<(String, OpenedStore)>, RpcError> {
            self.default_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Some((
                "default".into(),
                OpenedStore {
                    backend: FakeRemoteBackend::new(false, None),
                    backend_name: "remote".into(),
                    path: Some(self.path.clone()),
                    shared_hooks: None,
                },
            )))
        }
    }
    let remote_path = dir.path().join("remote.db").to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let shared_def = impromptu_store::SharedStoreOpener::new(CountingRemoteOpener {
        path: remote_path.clone(),
        default_calls: Arc::clone(&calls),
    });
    let (_, d1) = shared_def.default_store().unwrap().unwrap();
    let (_, d2) = shared_def.default_store().unwrap().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(d1.shared_hooks.is_none() && d2.shared_hooks.is_none());
    assert!(Arc::ptr_eq(&d1.backend, &d2.backend));

    let calls2 = Arc::new(AtomicUsize::new(0));
    let shared_after_open = impromptu_store::SharedStoreOpener::new(CountingRemoteOpener {
        path: remote_path.clone(),
        default_calls: Arc::clone(&calls2),
    });
    let o1 = shared_after_open
        .open(&StoreOpenParams { target: remote_path, ..Default::default() })
        .unwrap();
    let (_, d3) = shared_after_open.default_store().unwrap().unwrap();
    let (_, d4) = shared_after_open.default_store().unwrap().unwrap();
    assert_eq!(calls2.load(Ordering::SeqCst), 1);
    assert!(o1.shared_hooks.is_none() && d3.shared_hooks.is_none() && d4.shared_hooks.is_none());
    assert!(Arc::ptr_eq(&o1.backend, &d3.backend));
    assert!(Arc::ptr_eq(&o1.backend, &d4.backend));
}

#[cfg(unix)]
#[tokio::test]
async fn s0a1_mutable_tag_prefixes_preinstalled_init_and_with_auth_runners() {
    use impromptu_core::plugin::{HelloParams, HelloReply, METHOD_PLUGIN_HELLO};
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_store::rpc::{
        StoreOpenResult, StoreOpenSiblingParams, StoreOpenSiblingResult, METHOD_STORE_OPEN,
        METHOD_STORE_OPEN_SIBLING, RPC_VERSION,
    };
    use impromptu_store::{
        build_authoritative_store_for_session, mint_store_auth_token, read_admin_token_file,
        run_io_store_server_with_auth, run_unix_store_server_with_opts_and_auth,
        socket_admin_token_path, store_methods, Caller, CommitAuthResolver, CommitError,
        CommitNormalizeContext, CommitNormalizer, CommitValidateContext, CommitValidator,
        MemoryBackend, MemoryStoreServerOpener, Node, PipelineFut, Precondition, ProtectedWrites,
        ProtectedWritesRules, ReadAuthContext, ReadAuthorizer, RpcStoreBackend, RpcStoreOpener,
        SharedStoreOpener, SqliteBackend, SqliteStoreOpener, StoreHooks, StoreInitFn,
        StoreOpenParams, StoreOpener, StoreReadFn, StoreServerAuth, StoreSessionAuth, StoreTarget,
        UnixStoreServerOpts,
    };
    use std::io::{BufRead, BufReader as StdBufReader, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::BufReader;

    struct HideTagged;
    impl ReadAuthorizer for HideTagged {
        fn name(&self) -> &str {
            "hide_tagged"
        }
        fn can_read_node(
            &self,
            _ctx: &ReadAuthContext,
            node: &Node,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(!node.has_tag("hidden"))
        }
    }

    struct NoopNorm;
    impl CommitNormalizer for NoopNorm {
        fn name(&self) -> &str {
            "noop_n"
        }
        fn normalize<'a>(
            &'a self,
            _c: &'a CommitNormalizeContext,
            _s: &'a impromptu_core::StateFn,
            _o: &'a mut [CommitOp],
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async { Ok(()) })
        }
    }
    struct NoopVal;
    impl CommitValidator for NoopVal {
        fn name(&self) -> &str {
            "noop_v"
        }
        fn validate<'a>(
            &'a self,
            _c: &'a CommitValidateContext,
            _p: &'a [Precondition],
            _o: &'a [CommitOp],
            _s: &'a Option<impromptu_core::StateFn>,
        ) -> PipelineFut<'a, Result<(), CommitError>> {
            Box::pin(async { Ok(()) })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let want_prefixes = vec!["status:".to_string(), "custom:".to_string()];

    // 1. `preinstalled_hooks`: honors armed `auth.config_path()` for `pw_cfg_path`, runs
    //    `run_initializer_once` strictly before `attach_auth_resolver`, and advertises prefixes.
    let srv_cfg = dir.path().join("server.toml");
    let cli_cfg = dir.path().join("client.toml");
    fs::write(&srv_cfg, "").unwrap();
    fs::write(&cli_cfg, "").unwrap();
    let pre_be = Arc::new(MemoryBackend::new());
    let pre_hooks =
        StoreHooks::with_default_policy("pre", pre_be.clone(), ProtectedWrites::default()).unwrap();
    let init_calls = Arc::new(AtomicUsize::new(0));
    let seen_cfg: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let (ic, sc) = (Arc::clone(&init_calls), Arc::clone(&seen_cfg));
    let init_fn: StoreInitFn = Arc::new(move |st, cfg| {
        ic.fetch_add(1, Ordering::SeqCst);
        *sc.lock().unwrap() = cfg.map(Path::to_path_buf);
        assert!(
            st.hooks()
                .unwrap()
                .context_snapshot()
                .extensions
                .get::<CommitAuthResolver>()
                .is_none(),
            "initializer must run before attach_auth_resolver"
        );
        st.update_protected_writes(|pw| {
            pw.extend_rules(ProtectedWritesRules {
                mutable_tag_prefixes: vec!["custom:".into()],
                ..Default::default()
            });
        })?;
        Ok(())
    });
    let secret = [0x55u8; 32];
    let pre_auth = StoreServerAuth::with_secret(secret, Some("pre-scope".into()))
        .with_config_path(Some(srv_cfg.clone()))
        .with_preinstalled_hooks(Arc::clone(&pre_hooks))
        .with_store_initializer(Arc::clone(&init_fn))
        .with_auth_resolver(CommitAuthResolver::new(|_, _| Ok(None)))
        .with_read_authorizer(Arc::new(HideTagged));
    let admin_sess = StoreSessionAuth::new(pre_auth.clone());
    admin_sess.verify_hello(Some(&hex::encode(secret)), None).unwrap();
    let st_pre = build_authoritative_store_for_session(
        "pre".into(),
        pre_be,
        None,
        &admin_sess,
        Some(cli_cfg.to_str().unwrap()),
        false,
    )
    .await
    .unwrap();
    assert_eq!(init_calls.load(Ordering::SeqCst), 1);
    assert_eq!(*seen_cfg.lock().unwrap(), Some(srv_cfg));
    assert!(st_pre
        .hooks()
        .unwrap()
        .context_snapshot()
        .extensions
        .get::<CommitAuthResolver>()
        .is_some());
    assert_eq!(st_pre.mutable_tag_prefixes(), want_prefixes);

    // Over `run_io_store_server_with_auth`, `preinstalled_hooks` advertises `mutable_tag_prefixes`
    // without re-running the initializer.
    let (cio, sio) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(sio);
    let (cr, cw) = tokio::io::split(cio);
    let io_srv = tokio::spawn(run_io_store_server_with_auth(
        "store-test",
        Some("0.1.0"),
        Arc::new(MemoryStoreServerOpener),
        pre_auth,
        sr,
        sw,
    ));
    let io_peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let _: HelloReply = io_peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                auth_token: Some(hex::encode(secret)),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let pre_open: StoreOpenResult = io_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: "memory".into(), ..Default::default() },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pre_open.mutable_tag_prefixes, want_prefixes);
    assert_eq!(init_calls.load(Ordering::SeqCst), 1);
    io_peer.close();
    let _ = io_srv.await;

    // 2. `run_unix_store_server_with_opts_and_auth` + `SharedStoreOpener` + `StoreInitFn`:
    //    preserves `ReadAuthorizer`, `for_unix_socket` `.token` cleanup, and advertises
    //    `mutable_tag_prefixes` on `read_only`, writable, and `store/open_sibling`.
    let db_path = dir.path().join("shared.db");
    drop(SqliteBackend::open(&db_path).unwrap());
    let sock = dir.path().join("shared.db.sock");
    let tok_path = socket_admin_token_path(&sock);
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let sock_srv = sock.clone();
    let db_target = db_path.to_string_lossy().into_owned();
    let db_anchor = db_target.clone();
    let srv = tokio::spawn(async move {
        run_unix_store_server_with_opts_and_auth(
            "store-test",
            Some("0.1.0"),
            opener,
            &sock_srv,
            UnixStoreServerOpts {
                watch_interval: Duration::from_millis(20),
                idle_timeout: None,
            },
            move |auth| {
                auth.with_primary_target(db_anchor)
                    .with_read_authorizer(Arc::new(HideTagged))
                    .with_store_initializer(Arc::new(|st, _| {
                        st.update_protected_writes(|pw| {
                            pw.extend_rules(ProtectedWritesRules {
                                mutable_tag_prefixes: vec!["custom:".into()],
                                ..Default::default()
                            });
                        })?;
                        Ok(())
                    }))
            },
        )
        .await
    });
    let dl = tokio::time::Instant::now() + Duration::from_secs(5);
    let stream = loop {
        match tokio::net::UnixStream::connect(&sock).await {
            Ok(s) => break s,
            Err(_) if tokio::time::Instant::now() < dl => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => panic!("unix server not ready: {e}"),
        }
    };
    let unix_secret = read_admin_token_file(&tok_path).expect("sidecar token created");
    let (r, w) = stream.into_split();
    let peer = RpcPeer::spawn(BufReader::new(r), w, RpcRegistry::new());
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: RPC_VERSION,
                auth_token: Some(hex::encode(unix_secret)),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    // `read_only` open first, then writable + `store/open_sibling`.
    let ro_open: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: db_target.clone(), read_only: true, ..Default::default() },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ro_open.mutable_tag_prefixes, want_prefixes);
    let rw_open: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: db_target.clone(), read_only: false, ..Default::default() },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(rw_open.mutable_tag_prefixes, want_prefixes);
    let sib_open: StoreOpenSiblingResult = peer
        .call_typed(
            METHOD_STORE_OPEN_SIBLING,
            &StoreOpenSiblingParams {
                store_id: rw_open.store_id,
                filename: "telemetry.db".into(),
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(sib_open.opened.unwrap().mutable_tag_prefixes, want_prefixes);
    peer.close();

    // `RpcStoreOpener` hydrates `mutable_tag_prefixes` (and sibling), while remote mutations
    // of `ProtectedWrites`/normalizers/validators stay `Err`; `ReadAuthorizer` filters peers.
    let sock_c = sock.clone();
    let db_c = db_path.clone();
    let want_c = want_prefixes.clone();
    tokio::task::spawn_blocking(move || {
        let remote = RpcStoreOpener::default()
            .with_store_socket(&sock_c)
            .with_isolated_driver()
            .open(&StoreTarget::Sqlite(db_c.clone()))
            .unwrap();
        assert_eq!(remote.mutable_tag_prefixes(), want_c);
        let remote_sib = remote.open_sibling("telemetry.db").unwrap().unwrap();
        assert_eq!(remote_sib.mutable_tag_prefixes(), want_c);
        assert!(remote.update_protected_writes(|_| {}).is_err());
        assert!(remote.register_commit_normalizer(Arc::new(NoopNorm)).is_err());
        assert!(remote.register_commit_validator(Arc::new(NoopVal)).is_err());

        let alice = Caller::human("alice").unwrap();
        remote
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("vis".into()),
                        tags: vec!["note".into()],
                        owner: alice.principal.clone(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("hid".into()),
                        tags: vec!["note".into(), "hidden".into()],
                        owner: alice.principal.clone(),
                        body: json!({}),
                    },
                ],
            )
            .unwrap();

        let w1_tok = mint_store_auth_token(&unix_secret, None, "agent:w1").unwrap();
        let w1_be = RpcStoreBackend::connect_unix_with_token(
            &sock_c,
            Some(w1_tok),
            StoreOpenParams { target: db_c.to_string_lossy().into_owned(), ..Default::default() },
        )
        .unwrap();
        let w1_store = Store::from_backend(Arc::new(w1_be));
        assert!(w1_store.node_get("vis").unwrap().is_some());
        assert!(w1_store.node_get("hid").is_err(), "ReadAuthorizer preserved on unix runner");
    })
    .await
    .unwrap();

    // Unlinking the socket triggers clean shutdown and removes the created `.token` sidecar.
    fs::remove_file(&sock).unwrap();
    tokio::time::timeout(Duration::from_secs(5), srv).await.unwrap().unwrap().unwrap();
    assert!(!tok_path.exists(), "created_tok_path must be cleaned up on shutdown");

    // 3. Older server omitting `mutable_tag_prefixes` preserves default `["status:"]`.
    let legacy_sock = dir.path().join("legacy.sock");
    let legacy_db = dir.path().join("legacy.db");
    let methods_json = serde_json::to_value(store_methods()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&legacy_sock).unwrap();
    let legacy_th = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else { return };
        let mut writer = stream.try_clone().unwrap();
        for line in StdBufReader::new(stream).lines().map_while(Result::ok) {
            let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            let Some(id) = req.get("id").cloned() else { continue };
            let result = match req["method"].as_str().unwrap_or("") {
                "rpc/methods" => methods_json.clone(),
                "plugin/hello" => json!({"rpc_version": RPC_VERSION, "name": "old", "methods": []}),
                "store/open" => json!({
                    "store_id": "s-old",
                    "backend": "sqlite",
                    "path": null,
                    "head_seq": 0
                }),
                "store/watch" => continue,
                "store/read" => {
                    serde_json::to_value(impromptu_store::StoreReadResult::HeadSeq(0)).unwrap()
                }
                _ => json!({"ok": true}),
            };
            if writeln!(writer, "{}", json!({"jsonrpc": "2.0", "id": id, "result": result})).is_err()
            {
                break;
            }
        }
    });
    tokio::task::spawn_blocking(move || {
        let old = RpcStoreOpener::default()
            .with_store_socket(&legacy_sock)
            .with_isolated_driver()
            .open(&StoreTarget::Sqlite(legacy_db))
            .unwrap();
        assert_eq!(old.mutable_tag_prefixes(), vec!["status:"]);
        assert!(old.update_protected_writes(|_| {}).is_err());
    })
    .await
    .unwrap();
    let _ = legacy_th.join();
}

mod read_policy_batching_tests {
    use super::*;
    use impromptu_core::plugin::{
        HelloParams, HelloReply, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
    };
    use impromptu_store::rpc_server::{build_store_registry_with_auth, StoreServerAuth};
    use impromptu_store::{
        mint_store_auth_token, Caller, CommitMeta, Edge, EventQuery, IncomingSummary,
        IncomingSummarySpec, IncomingTreeQuery, IncomingTreeResult, Node, NodeTagEntry,
        ReadAuthContext, ReadAuthorizer, SessionReadPolicy, StoreReadFn, StoreSessionAuth,
        StoreSnapshot, TableSchema, TagExclusion, TaggedPageQuery, TaggedPageResult, WatchFilter,
        MAX_SNAPSHOT_READS,
    };
    use std::collections::{BTreeSet, HashMap};
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct CountingState {
        node_reads: Vec<String>,
        snapshot_node_batches: Vec<Vec<String>>,
        other_reads: usize,
        incoming_tree_calls: usize,
        tagged_page_had_summary: Vec<bool>,
        edge_read_kinds: Vec<Option<String>>,
        fail_node_ids: BTreeSet<String>,
        fail_all_node_reads: bool,
        fail_all_snapshots: bool,
        truncate_snapshots: bool,
        unexpected_variant_ids: BTreeSet<String>,
        override_nodes: HashMap<String, Option<Node>>,
    }

    struct CountingReadBackend {
        inner: Arc<MemoryBackend>,
        state: Mutex<CountingState>,
    }

    impl CountingReadBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: Arc::new(MemoryBackend::new()),
                state: Mutex::new(CountingState::default()),
            })
        }

        fn store(&self) -> Store {
            Store::from_backend_unhooked(Arc::clone(&self.inner) as Arc<dyn StoreBackend>)
        }

        fn reset_counts(&self) {
            let mut st = self.state.lock().unwrap();
            st.node_reads.clear();
            st.snapshot_node_batches.clear();
            st.other_reads = 0;
            st.incoming_tree_calls = 0;
            st.tagged_page_had_summary.clear();
            st.edge_read_kinds.clear();
        }

        fn reset_faults(&self) {
            let mut st = self.state.lock().unwrap();
            st.fail_node_ids.clear();
            st.fail_all_node_reads = false;
            st.fail_all_snapshots = false;
            st.truncate_snapshots = false;
            st.unexpected_variant_ids.clear();
            st.override_nodes.clear();
        }

        fn counts(&self) -> (Vec<String>, Vec<Vec<String>>, usize) {
            let st = self.state.lock().unwrap();
            (st.node_reads.clone(), st.snapshot_node_batches.clone(), st.other_reads)
        }

        fn read_node_with_faults(
            &self,
            id: &str,
            st: &CountingState,
        ) -> Result<StoreReadResult, String> {
            if st.fail_all_node_reads {
                return Err("injected backend down".into());
            }
            if st.fail_node_ids.contains(id) {
                return Err(format!("injected failure for {id}"));
            }
            if st.unexpected_variant_ids.contains(id) {
                return Ok(StoreReadResult::HeadSeq(99));
            }
            if let Some(ov) = st.override_nodes.get(id) {
                return Ok(StoreReadResult::Node(ov.clone()));
            }
            self.inner.read(StoreRead::Node { id: id.to_string() })
        }
    }

    impl StoreBackend for CountingReadBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            let mut st = self.state.lock().unwrap();
            match req {
                StoreRead::Node { id } => {
                    st.node_reads.push(id.clone());
                    self.read_node_with_faults(&id, &st)
                }
                StoreRead::Snapshot { reads } => {
                    let all_nodes: Option<Vec<String>> = reads
                        .iter()
                        .map(|r| match r {
                            StoreRead::Node { id } => Some(id.clone()),
                            _ => None,
                        })
                        .collect();
                    if let Some(ids) = all_nodes {
                        st.snapshot_node_batches.push(ids);
                        if st.fail_all_snapshots {
                            return Err("injected snapshot failure".into());
                        }
                        if st.fail_all_node_reads {
                            return Err("injected backend down".into());
                        }
                        impromptu_store::validate_snapshot_reads(&reads)?;
                        let mut results = Vec::with_capacity(reads.len());
                        for r in reads {
                            let StoreRead::Node { id } = r else { unreachable!() };
                            results.push(self.read_node_with_faults(&id, &st)?);
                        }
                        if st.truncate_snapshots {
                            results.pop();
                        }
                        Ok(StoreReadResult::Snapshot(StoreSnapshot {
                            results,
                            ..Default::default()
                        }))
                    } else {
                        for r in &reads {
                            if let StoreRead::Edges { kind, .. } = r {
                                st.edge_read_kinds.push(kind.clone());
                            }
                        }
                        st.other_reads += 1;
                        drop(st);
                        self.inner.read(StoreRead::Snapshot { reads })
                    }
                }
                other => {
                    if let StoreRead::Edges { ref kind, .. } = other {
                        st.edge_read_kinds.push(kind.clone());
                    }
                    st.other_reads += 1;
                    drop(st);
                    self.inner.read(other)
                }
            }
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
            let mut st = self.state.lock().unwrap();
            st.other_reads += 1;
            st.tagged_page_had_summary.push(req.incoming_summary.is_some());
            drop(st);
            self.inner.query_tagged_page(req)
        }
        fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
            let mut st = self.state.lock().unwrap();
            st.other_reads += 1;
            st.incoming_tree_calls += 1;
            drop(st);
            self.inner.query_incoming_tree(req)
        }
    }

    struct FixedBackendOpener(Arc<CountingReadBackend>);
    impl StoreServerOpener for FixedBackendOpener {
        fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.0) as Arc<dyn StoreBackend>,
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            })
        }
    }

    fn policy_for(principal: &str) -> SessionReadPolicy {
        StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), principal)
            .unwrap()
            .read_policy()
    }

    fn put_nodes(store: &Store, caller: &Caller, specs: Vec<(String, Vec<&str>, serde_json::Value)>) {
        let ops: Vec<CommitOp> = specs
            .into_iter()
            .map(|(id, tags, body)| CommitOp::PutNode {
                id: Some(id),
                tags: tags.into_iter().map(str::to_string).collect(),
                owner: caller.principal.clone(),
                body,
            })
            .collect();
        store.commit_as(caller, &[], &ops).unwrap();
    }

    fn tag_entry(node_id: &str, tag: &str) -> NodeTagEntry {
        NodeTagEntry {
            tag: tag.into(),
            node_id: node_id.into(),
            source: "human:alice".into(),
            created_at: 1,
        }
    }

    fn edge(src: &str, dst: &str) -> Edge {
        Edge { src: src.into(), dst: dst.into(), kind: "relates_to".into(), created_at: 1 }
    }

    fn ev(seq: u64, kind: &str, actor: &str, target: &str, payload: serde_json::Value) -> StoreEvent {
        StoreEvent {
            seq,
            kind: kind.into(),
            actor: actor.into(),
            target: target.into(),
            payload,
            created_at: seq as i64,
            client_op_id: None,
        }
    }

    fn nte_req(tag: Option<&str>, limit: Option<usize>) -> StoreRead {
        StoreRead::NodeTagEntries {
            id: None,
            tag: tag.map(str::to_string),
            before_ts: None,
            before_id: None,
            limit,
        }
    }

    fn edges_req() -> StoreRead {
        StoreRead::Edges { src: None, dst: None, kind: None }
    }

    fn batch_sizes(batches: &[Vec<String>]) -> Vec<usize> {
        batches.iter().map(Vec::len).collect()
    }

    #[test]
    fn read_policy_batch_counts_for_tag_entries_edges_events_and_policies() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        let w2 = Caller::agent("w2").unwrap();
        let w1_pol = policy_for("agent:w1");

        // Commit 100 public event-target nodes first so seq 1..=100 are 100 node.put events.
        put_nodes(
            &store,
            &alice,
            (0..100).map(|i| (format!("e-{i:03}"), vec!["ev"], json!({"i": i}))).collect(),
        );
        // 200 tagged nodes (every 10th private to w2 via body.visibility).
        put_nodes(
            &store,
            &w2,
            (0..200)
                .map(|i| {
                    let body = if i % 10 == 0 { json!({"visibility": "private"}) } else { json!({}) };
                    (format!("n-{i:03}"), vec!["item"], body)
                })
                .collect(),
        );
        // 100 edges across 200 distinct endpoints (s-000..s-099 -> node:d-000..node:d-099).
        put_nodes(
            &store,
            &alice,
            (0..100)
                .flat_map(|i| {
                    [
                        (format!("s-{i:03}"), vec!["ep"], json!({})),
                        (format!("d-{i:03}"), vec!["ep"], json!({})),
                    ]
                })
                .collect(),
        );
        let edge_ops: Vec<CommitOp> = (0..100)
            .map(|i| CommitOp::PutEdge {
                src: format!("s-{i:03}"),
                dst: Handle::Node(format!("d-{i:03}")),
                kind: Some("relates_to".into()),
                actor: alice.principal.clone(),
            })
            .collect();
        store.commit_as(&alice, &[], &edge_ops).unwrap();

        let entries: Vec<NodeTagEntry> =
            (0..200).map(|i| tag_entry(&format!("n-{i:03}"), "item")).collect();
        let edges: Vec<Edge> =
            (0..100).map(|i| edge(&format!("s-{i:03}"), &format!("node:d-{i:03}"))).collect();
        let tick_events: Vec<StoreEvent> = (0..100)
            .map(|i| {
                ev(
                    (i + 1) as u64,
                    "note.tick",
                    "human:alice",
                    &format!("node:e-{i:03}"),
                    json!({"id": format!("e-{i:03}")}),
                )
            })
            .collect();
        let put_events: Vec<StoreEvent> = (0..100)
            .map(|i| {
                ev(
                    (i + 1) as u64,
                    "node.put",
                    "human:alice",
                    &format!("node:e-{i:03}"),
                    json!({"id": format!("e-{i:03}"), "version": 1}),
                )
            })
            .collect();

        // 200 NodeTagEntries via filter_read_result and execute_read.
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(Some("item"), Some(500)),
                StoreReadResult::NodeTagEntries(entries.clone()),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => assert_eq!(v.len(), 180),
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, other) = be.counts();
        assert!(nodes.is_empty(), "expected 0 single Node reads, got {}", nodes.len());
        assert_eq!(snaps.len(), 200usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(batch_sizes(&snaps), vec![64, 64, 64, 8]);
        assert_eq!(other, 0);

        be.reset_counts();
        match w1_pol.execute_read(be.as_ref(), nte_req(Some("item"), Some(500))).unwrap() {
            StoreReadResult::NodeTagEntries(v) => assert_eq!(v.len(), 180),
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, other) = be.counts();
        assert!(nodes.is_empty(), "expected 0 single Node reads, got {}", nodes.len());
        assert_eq!(snaps.len(), 200usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(other, 1);

        // 65 unique NodeTagEntries -> ceil(65 / 64) = 2 Snapshot reads.
        be.reset_counts();
        let _ = w1_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(Some("item"), None),
                StoreReadResult::NodeTagEntries(entries[..65].to_vec()),
                &mut HashMap::new(),
            )
            .unwrap();
        let (nodes, snaps, _) = be.counts();
        assert!(nodes.is_empty());
        assert_eq!(snaps.len(), 65usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(batch_sizes(&snaps), vec![64, 1]);

        // 100 Edges (200 unique IDs) via filter_read_result and execute_read.
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(edges.clone()),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Edges(v) => assert_eq!(v.len(), 100),
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, other) = be.counts();
        assert!(nodes.is_empty(), "expected 0 single Node reads, got {}", nodes.len());
        assert_eq!(snaps.len(), 200usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(batch_sizes(&snaps), vec![64, 64, 64, 8]);
        assert_eq!(other, 0);

        be.reset_counts();
        match w1_pol.execute_read(be.as_ref(), edges_req()).unwrap() {
            StoreReadResult::Edges(v) => assert_eq!(v.len(), 100),
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, other) = be.counts();
        assert!(nodes.is_empty());
        assert_eq!(snaps.len(), 200usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(other, 1);

        // 100 Events (note.tick and node.put) via filter_read_result.
        let ev_req = StoreRead::EventsSince { since_seq: 0, limit: Some(100) };
        for batch in [&tick_events, &put_events] {
            be.reset_counts();
            match w1_pol
                .filter_read_result(
                    be.as_ref(),
                    &ev_req,
                    StoreReadResult::Events(batch.clone()),
                    &mut HashMap::new(),
                )
                .unwrap()
            {
                StoreReadResult::Events(v) => assert_eq!(v.len(), 100),
                other => panic!("unexpected {other:?}"),
            }
            let (nodes, snaps, other) = be.counts();
            assert!(nodes.is_empty(), "expected 0 single Node reads, got {}", nodes.len());
            assert_eq!(snaps.len(), 100usize.div_ceil(MAX_SNAPSHOT_READS));
            assert_eq!(batch_sizes(&snaps), vec![64, 36]);
            assert_eq!(other, 0);
        }

        // All 5 payload node keys + target are prefetched together in one Snapshot.
        be.reset_counts();
        let multi_key_ev = ev(
            1,
            "note.link",
            "human:alice",
            "node:e-000",
            json!({
                "id": "e-001",
                "node_id": "node:e-002",
                "src": "e-003",
                "dst": "node:e-004",
                "root_id": "e-005",
            }),
        );
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(vec![multi_key_ev]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => assert_eq!(v.len(), 1),
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, _) = be.counts();
        assert!(nodes.is_empty());
        assert_eq!(
            snaps,
            vec![vec!["e-000", "e-001", "e-002", "e-003", "e-004", "e-005"]]
        );

        // Top-level execute_read EventsSince and EventsQuery (omit_payload_body: true).
        be.reset_counts();
        match w1_pol.execute_read(be.as_ref(), ev_req.clone()).unwrap() {
            StoreReadResult::Events(v) => assert_eq!(v.len(), 100),
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, other) = be.counts();
        assert!(nodes.is_empty(), "expected 0 single Node reads, got {}", nodes.len());
        assert_eq!(snaps.len(), 100usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(other, 1);

        be.reset_counts();
        let eq_req = StoreRead::EventsQuery {
            query: EventQuery {
                since_seq: 0,
                max_seq: Some(100),
                limit: Some(100),
                omit_payload_body: true,
                ..Default::default()
            },
        };
        match w1_pol.execute_read(be.as_ref(), eq_req).unwrap() {
            StoreReadResult::Events(v) => {
                assert_eq!(v.len(), 100);
                assert!(v.iter().all(|e| e.payload.get("body").is_none()));
            }
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, other) = be.counts();
        assert!(nodes.is_empty());
        assert_eq!(snaps.len(), 100usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(other, 1);

        // AllowAll issues 0 extra reads.
        be.reset_counts();
        let allow = SessionReadPolicy::AllowAll;
        match allow
            .filter_read_result(
                be.as_ref(),
                &nte_req(Some("item"), None),
                StoreReadResult::NodeTagEntries(entries.clone()),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => assert_eq!(v.len(), 200),
            other => panic!("unexpected {other:?}"),
        }
        match allow
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(edges.clone()),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Edges(v) => assert_eq!(v.len(), 100),
            other => panic!("unexpected {other:?}"),
        }
        match allow
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(put_events.clone()),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => assert_eq!(v.len(), 100),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec![], vec![], 0));
        let _ = allow.execute_read(be.as_ref(), nte_req(Some("item"), Some(500))).unwrap();
        let _ = allow.execute_read(be.as_ref(), ev_req.clone()).unwrap();
        assert_eq!(be.counts(), (vec![], vec![], 2));

        // DenyAll returns empty/Forbidden with 0 reads.
        be.reset_counts();
        let deny = SessionReadPolicy::DenyAll;
        match deny
            .filter_read_result(
                be.as_ref(),
                &nte_req(Some("item"), None),
                StoreReadResult::NodeTagEntries(entries),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => assert!(v.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
        match deny
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(edges),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Edges(v) => assert!(v.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
        match deny
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(put_events),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => assert!(v.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
        let sample_node = Node {
            id: "e-000".into(),
            tags: vec![],
            owner: "human:alice".into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted: false,
        };
        assert_eq!(
            deny.filter_read_result(
                be.as_ref(),
                &StoreRead::Node { id: "e-000".into() },
                StoreReadResult::Node(Some(sample_node)),
                &mut HashMap::new(),
            )
            .unwrap_err()
            .code,
            RpcErrorCode::Forbidden.code()
        );
        assert_eq!(
            deny.execute_read(be.as_ref(), nte_req(Some("item"), None)).unwrap_err().code,
            RpcErrorCode::Forbidden.code()
        );
        assert_eq!(
            deny.execute_read(be.as_ref(), ev_req).unwrap_err().code,
            RpcErrorCode::Forbidden.code()
        );
        assert_eq!(be.counts(), (vec![], vec![], 0));
    }

    #[test]
    fn read_policy_batch_prefix_dedup_singleton_and_owner_only_tag_skip() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        put_nodes(
            &store,
            &alice,
            vec![
                ("a".into(), vec!["note"], json!({})),
                ("b".into(), vec!["note"], json!({})),
                ("skip-1".into(), vec!["note", "visibility:owner_only"], json!({})),
                ("skip-2".into(), vec!["note", "visibility:owner-only"], json!({})),
            ],
        );
        let w1_pol = policy_for("agent:w1");
        let alice_pol = policy_for("human:alice");

        // ["node:a", "a"] deduplicates to a single StoreRead::Node("a") (no Snapshot).
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(None, None),
                StoreReadResult::NodeTagEntries(vec![
                    tag_entry("node:a", "note"),
                    tag_entry("a", "note"),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => assert_eq!(v.len(), 2),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec!["a".to_string()], vec![], 0));

        // Duplicate node.put events on ["node:a", "a"] also issue 1 StoreRead::Node("a").
        be.reset_counts();
        let ev_req = StoreRead::EventsSince { since_seq: 0, limit: None };
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(vec![
                    ev(1, "node.put", "human:alice", "node:a", json!({"id": "a"})),
                    ev(2, "node.put", "human:alice", "a", json!({"node_id": "node:a"})),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => assert_eq!(v.len(), 2),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec!["a".to_string()], vec![], 0));

        // ["a", "b"] uses one Snapshot (no single Node reads).
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(None, None),
                StoreReadResult::NodeTagEntries(vec![
                    tag_entry("a", "note"),
                    tag_entry("b", "note"),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => assert_eq!(v.len(), 2),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec![], vec![vec!["a".into(), "b".into()]], 0));

        // Edges deduplicate prefixed and bare IDs across src and dst.
        be.reset_counts();
        let _ = w1_pol
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(vec![edge("node:a", "a"), edge("node:b", "b")]),
                &mut HashMap::new(),
            )
            .unwrap();
        assert_eq!(be.counts(), (vec![], vec![vec!["a".into(), "b".into()]], 0));

        // Non-human NodeTagEntries skip owner_only / owner-only tags before prefetch.
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(None, None),
                StoreReadResult::NodeTagEntries(vec![
                    tag_entry("skip-1", "visibility:owner_only"),
                    tag_entry("skip-2", "visibility:owner-only"),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => assert!(v.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec![], vec![], 0));

        let mixed = vec![
            tag_entry("skip-1", "visibility:owner_only"),
            tag_entry("skip-2", "visibility:owner-only"),
            tag_entry("a", "note"),
        ];
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(None, None),
                StoreReadResult::NodeTagEntries(mixed.clone()),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => {
                assert_eq!(v.iter().map(|e| e.node_id.as_str()).collect::<Vec<_>>(), vec!["a"]);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec!["a".to_string()], vec![], 0));

        // Same skip applies inside Snapshot for non-human sessions.
        be.reset_counts();
        let _ = w1_pol
            .filter_read_result(
                be.as_ref(),
                &StoreRead::Snapshot { reads: vec![nte_req(None, None)] },
                StoreReadResult::Snapshot(StoreSnapshot {
                    results: vec![StoreReadResult::NodeTagEntries(mixed)],
                    ..Default::default()
                }),
                &mut HashMap::new(),
            )
            .unwrap();
        assert_eq!(be.counts(), (vec!["a".to_string()], vec![], 0));

        // Human session issues 0 extra tenancy reads on non-owner_only entries.
        be.reset_counts();
        match alice_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(None, None),
                StoreReadResult::NodeTagEntries(vec![
                    tag_entry("a", "note"),
                    tag_entry("b", "note"),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => assert_eq!(v.len(), 2),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec![], vec![vec!["a".into(), "b".into()]], 0));

        // Human session keeps and batches owner_only tag entries on SingleUser after one lazy
        // memoized tenancy probe (store_members TableGet + store:meta Node read).
        be.reset_counts();
        match alice_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(None, None),
                StoreReadResult::NodeTagEntries(vec![
                    tag_entry("skip-1", "visibility:owner_only"),
                    tag_entry("a", "note"),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::NodeTagEntries(v) => assert_eq!(v.len(), 2),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            be.counts(),
            (vec!["store:meta".into()], vec![vec!["skip-1".into(), "a".into()]], 1)
        );

        // Statically hidden events (foreign private, owner_only, restricted table) skip prefetch.
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(vec![
                    ev(1, "node.put", "agent:w2", "node:a", json!({"visibility": "private"})),
                    ev(2, "node.put", "human:alice", "node:skip-1", json!({"body": {"visibility": "owner_only"}})),
                    ev(3, "table.put", "human:alice", "table:devices:d1", json!({"table": "devices"})),
                    ev(4, "note.tick", "human:alice", "node:b", json!({})),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => {
                assert_eq!(v.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![4]);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec!["b".to_string()], vec![], 0));
    }

    #[test]
    fn read_policy_batch_visibility_markers_allow_missing_and_unexpected_variants() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        let w1 = Caller::agent("w1").unwrap();
        let w2 = Caller::agent("w2").unwrap();

        put_nodes(
            &store,
            &alice,
            vec![
                ("pub".into(), vec!["note"], json!({})),
                ("tag-owner".into(), vec!["note", "visibility:owner_only"], json!({})),
                ("body-owner".into(), vec!["note"], json!({"visibility": "owner_only"})),
                ("body-owner-dash".into(), vec!["note"], json!({"visibility": "owner-only"})),
                ("deleted-pub".into(), vec!["note"], json!({})),
                ("weird".into(), vec!["note"], json!({})),
            ],
        );
        store.node_delete(&alice, "deleted-pub", None).unwrap();
        put_nodes(
            &store,
            &w1,
            vec![
                ("tag-priv-w1".into(), vec!["note", "visibility:private"], json!({})),
                ("body-priv-w1".into(), vec!["note"], json!({"visibility": "private"})),
                ("tag-self-w1".into(), vec!["note", "visibility:self"], json!({})),
                ("body-self-w1".into(), vec!["note"], json!({"visibility": "self"})),
            ],
        );
        put_nodes(
            &store,
            &w2,
            vec![
                ("tag-priv-w2".into(), vec!["note", "visibility:private"], json!({})),
                ("body-priv-w2".into(), vec!["note"], json!({"visibility": "private"})),
                ("tag-self-w2".into(), vec!["note", "visibility:self"], json!({})),
                ("body-self-w2".into(), vec!["note"], json!({"visibility": "self"})),
                (
                    "body-arr-priv-w2".into(),
                    vec!["note"],
                    json!({"visibility": ["team", "visibility:private"]}),
                ),
            ],
        );
        be.state.lock().unwrap().unexpected_variant_ids.insert("weird".into());

        let all_ids = [
            "pub",
            "tag-owner",
            "body-owner",
            "body-owner-dash",
            "tag-priv-w1",
            "body-priv-w1",
            "tag-self-w1",
            "body-self-w1",
            "tag-priv-w2",
            "body-priv-w2",
            "tag-self-w2",
            "body-self-w2",
            "body-arr-priv-w2",
            "missing",
            "deleted-pub",
            "weird",
        ];

        for (principal, want_present) in [
            (
                "agent:w1",
                vec!["pub", "tag-priv-w1", "body-priv-w1", "tag-self-w1", "body-self-w1"],
            ),
            (
                "human:alice",
                vec!["pub", "tag-owner", "body-owner", "body-owner-dash"],
            ),
        ] {
            let pol = policy_for(principal);
            // Human sessions perform one lazy, memoized tenancy probe (store_members TableGet +
            // store:meta Node read) per batch when owner_only nodes are encountered.
            let (want_nodes, want_other) = if principal.starts_with("human:") {
                (vec!["store:meta".to_string()], 1)
            } else {
                (Vec::new(), 0)
            };

            // NodeTagEntries: allow_missing = false, unexpected variant = false.
            be.reset_counts();
            let entries: Vec<NodeTagEntry> = all_ids.iter().map(|id| tag_entry(id, "note")).collect();
            let got_tags = match pol
                .filter_read_result(
                    be.as_ref(),
                    &nte_req(Some("note"), None),
                    StoreReadResult::NodeTagEntries(entries),
                    &mut HashMap::new(),
                )
                .unwrap()
            {
                StoreReadResult::NodeTagEntries(v) => {
                    v.into_iter().map(|e| e.node_id).collect::<Vec<_>>()
                }
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(got_tags, want_present, "NodeTagEntries for {principal}");
            let (nodes, snaps, other) = be.counts();
            assert_eq!((nodes, other), (want_nodes.clone(), want_other), "NodeTagEntries for {principal}");
            assert_eq!(snaps.len(), 1);

            // Edges: allow_missing = true (missing & deleted-pub kept), unexpected variant = false.
            be.reset_counts();
            let edges: Vec<Edge> =
                all_ids.iter().map(|id| edge("pub", &format!("node:{id}"))).collect();
            let got_edges = match pol
                .filter_read_result(
                    be.as_ref(),
                    &edges_req(),
                    StoreReadResult::Edges(edges),
                    &mut HashMap::new(),
                )
                .unwrap()
            {
                StoreReadResult::Edges(v) => v
                    .into_iter()
                    .map(|e| e.dst.strip_prefix("node:").unwrap().to_string())
                    .collect::<Vec<_>>(),
                other => panic!("unexpected {other:?}"),
            };
            let mut want_edges = want_present.clone();
            want_edges.extend(["missing", "deleted-pub"]);
            assert_eq!(got_edges, want_edges, "Edges for {principal}");
            let (nodes, snaps, other) = be.counts();
            assert_eq!((nodes, other), (want_nodes.clone(), want_other), "Edges for {principal}");
            assert_eq!(snaps.len(), 1);

            // Events: bare missing/deleted fail closed; inline visibility, non-node handle,
            // and table event allow missing without poisoning sibling bare events in either order.
            let mut events: Vec<StoreEvent> = all_ids
                .iter()
                .enumerate()
                .map(|(i, id)| {
                    ev((i + 1) as u64, "note.tick", "human:alice", &format!("node:{id}"), json!({}))
                })
                .collect();
            events.extend([
                ev(100, "note.tick", "human:alice", "node:missing", json!({"visibility": []})),
                ev(101, "note.tick", "human:alice", "node:missing", json!({})),
                ev(
                    102,
                    "node.deleted",
                    "human:alice",
                    "deleted-pub",
                    json!({"id": "deleted-pub", "visibility": []}),
                ),
                ev(
                    103,
                    "node.deleted",
                    "human:alice",
                    "deleted-pub",
                    json!({"id": "deleted-pub"}),
                ),
                ev(104, "note.tick", "human:alice", "role:lead", json!({})),
                ev(105, "table.put", "human:alice", "items:1", json!({"table": "items"})),
                ev(106, "note.tick", "human:alice", "node:weird", json!({"visibility": []})),
            ]);

            let mut single_cache = HashMap::new();
            let want_seqs: Vec<u64> = events
                .iter()
                .filter(|e| pol.is_event_visible(be.as_ref(), e, &mut single_cache).unwrap())
                .map(|e| e.seq)
                .collect();
            assert!(want_seqs.contains(&100));
            assert!(!want_seqs.contains(&101));
            assert!(want_seqs.contains(&102));
            assert!(!want_seqs.contains(&103));
            assert!(want_seqs.contains(&104));
            assert!(want_seqs.contains(&105));
            assert!(!want_seqs.contains(&106));

            for reverse in [false, true] {
                let mut batch = events.clone();
                let mut expected = want_seqs.clone();
                if reverse {
                    batch.reverse();
                    expected.reverse();
                }
                be.reset_counts();
                let got_seqs = match pol
                    .filter_read_result(
                        be.as_ref(),
                        &StoreRead::EventsSince { since_seq: 0, limit: None },
                        StoreReadResult::Events(batch),
                        &mut HashMap::new(),
                    )
                    .unwrap()
                {
                    StoreReadResult::Events(v) => v.into_iter().map(|e| e.seq).collect::<Vec<_>>(),
                    other => panic!("unexpected {other:?}"),
                };
                assert_eq!(got_seqs, expected, "Events for {principal} reverse={reverse}");
                let (nodes, snaps, other) = be.counts();
                assert_eq!(
                    (nodes, other),
                    (want_nodes.clone(), want_other),
                    "Events for {principal} reverse={reverse}"
                );
                assert_eq!(snaps.len(), 1);
            }
        }
    }

    #[test]
    fn read_policy_batch_invalid_ids_short_circuit_and_backend_errors() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        let w2 = Caller::agent("w2").unwrap();
        put_nodes(
            &store,
            &alice,
            vec![
                ("pub-1".into(), vec!["note"], json!({})),
                ("pub-2".into(), vec!["note"], json!({})),
            ],
        );
        put_nodes(
            &store,
            &w2,
            vec![("priv-w2".into(), vec!["note"], json!({"visibility": "private"}))],
        );
        let w1_pol = policy_for("agent:w1");

        // Invalid dst IDs behind an invisible src short-circuit without poisoning the batch.
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(vec![
                    edge("priv-w2", ""),
                    edge("priv-w2", "bad id"),
                    edge("priv-w2", "https://example.com/x"),
                    edge("priv-w2", "node:"),
                    edge("pub-1", "node:pub-2"),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Edges(v) => {
                assert_eq!(v, vec![edge("pub-1", "node:pub-2")]);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            be.counts(),
            (vec![], vec![vec!["priv-w2".into(), "pub-1".into(), "pub-2".into()]], 0)
        );

        // Invalid dst behind a visible src still fails closed with InternalError.
        let err = w1_pol
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(vec![edge("pub-1", "bad id"), edge("pub-1", "pub-2")]),
                &mut HashMap::new(),
            )
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::InternalError.code());

        // Invalid payload.dst behind an invisible event target short-circuits cleanly.
        be.reset_counts();
        let ev_req = StoreRead::EventsSince { since_seq: 0, limit: None };
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(vec![
                    ev(1, "note.link", "agent:w2", "node:priv-w2", json!({"dst": "bad id"})),
                    ev(2, "note.tick", "human:alice", "node:pub-1", json!({})),
                ]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => assert_eq!(v.len(), 1),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(be.counts(), (vec![], vec![vec!["priv-w2".into(), "pub-1".into()]], 0));

        // Valid-syntax failing dst behind invisible src falls back to per-ID and short-circuits.
        be.reset_faults();
        be.state.lock().unwrap().fail_node_ids.insert("boom".into());
        be.reset_counts();
        match w1_pol
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(vec![edge("priv-w2", "boom")]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Edges(v) => assert!(v.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, _) = be.counts();
        assert_eq!(snaps.len(), 1);
        assert_eq!(nodes, vec!["priv-w2"]);

        // Valid-syntax failing dst behind visible src fails closed with InternalError.
        let err = w1_pol
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(vec![edge("pub-1", "boom")]),
                &mut HashMap::new(),
            )
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::InternalError.code());

        // Single-ID backend error issues exactly 1 Node read (no Snapshot, no double read).
        be.reset_counts();
        let err = w1_pol
            .filter_read_result(
                be.as_ref(),
                &nte_req(None, None),
                StoreReadResult::NodeTagEntries(vec![tag_entry("boom", "note")]),
                &mut HashMap::new(),
            )
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::InternalError.code());
        assert_eq!(be.counts(), (vec!["boom".to_string()], vec![], 0));

        // Full backend outage fails closed with InternalError on NodeTagEntries and Events.
        be.reset_faults();
        be.state.lock().unwrap().fail_all_node_reads = true;
        assert_eq!(
            w1_pol
                .filter_read_result(
                    be.as_ref(),
                    &nte_req(None, None),
                    StoreReadResult::NodeTagEntries(vec![
                        tag_entry("pub-1", "note"),
                        tag_entry("pub-2", "note"),
                    ]),
                    &mut HashMap::new(),
                )
                .unwrap_err()
                .code,
            RpcErrorCode::InternalError.code()
        );
        assert_eq!(
            w1_pol
                .filter_read_result(
                    be.as_ref(),
                    &ev_req,
                    StoreReadResult::Events(vec![
                        ev(1, "note.tick", "human:alice", "pub-1", json!({})),
                        ev(2, "note.tick", "human:alice", "pub-2", json!({})),
                    ]),
                    &mut HashMap::new(),
                )
                .unwrap_err()
                .code,
            RpcErrorCode::InternalError.code()
        );

        // Snapshot-only failure and truncated Snapshot length fall back to exact per-ID reads.
        for (fail_snap, trunc_snap) in [(true, false), (false, true)] {
            be.reset_faults();
            {
                let mut st = be.state.lock().unwrap();
                st.fail_all_snapshots = fail_snap;
                st.truncate_snapshots = trunc_snap;
            }
            be.reset_counts();
            match w1_pol
                .filter_read_result(
                    be.as_ref(),
                    &nte_req(None, None),
                    StoreReadResult::NodeTagEntries(vec![
                        tag_entry("pub-1", "note"),
                        tag_entry("priv-w2", "note"),
                        tag_entry("pub-2", "note"),
                    ]),
                    &mut HashMap::new(),
                )
                .unwrap()
            {
                StoreReadResult::NodeTagEntries(v) => {
                    assert_eq!(
                        v.iter().map(|e| e.node_id.as_str()).collect::<Vec<_>>(),
                        vec!["pub-1", "pub-2"]
                    );
                }
                other => panic!("unexpected {other:?}"),
            }
            let (nodes, snaps, _) = be.counts();
            assert_eq!(snaps.len(), 1);
            assert_eq!(nodes, vec!["pub-1", "priv-w2", "pub-2"]);
        }
    }

    #[test]
    fn read_policy_batch_snapshot_preseed_forbidden_and_soft_deleted() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        let w2 = Caller::agent("w2").unwrap();
        put_nodes(
            &store,
            &alice,
            vec![
                ("pub-1".into(), vec!["note"], json!({})),
                ("pub-2".into(), vec!["note"], json!({})),
                ("u1".into(), vec!["note"], json!({})),
                ("u2".into(), vec!["note"], json!({})),
                ("u3".into(), vec!["note"], json!({})),
                ("del-pub".into(), vec!["note"], json!({})),
            ],
        );
        put_nodes(
            &store,
            &w2,
            vec![
                ("priv-w2".into(), vec!["note"], json!({"visibility": "private"})),
                ("del-priv".into(), vec!["note"], json!({"visibility": "private"})),
                ("lit".into(), vec!["note"], json!({"visibility": "private"})),
            ],
        );
        let pub1 = store.node_get("pub-1").unwrap().unwrap();
        let pub2 = store.node_get("pub-2").unwrap().unwrap();
        let priv_w2 = store.node_get("priv-w2").unwrap().unwrap();
        let mut del_pub = store.node_get("del-pub").unwrap().unwrap();
        let mut del_priv = store.node_get("del-priv").unwrap().unwrap();
        del_pub.deleted = true;
        del_priv.deleted = true;
        store.node_delete(&alice, "del-pub", None).unwrap();
        store.node_delete(&w2, "del-priv", None).unwrap();
        let w1_pol = policy_for("agent:w1");
        let nodes_req = StoreRead::Nodes {
            owner: None,
            tags: vec![],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: None,
        };

        // Order-independent pre-seeding: NodeTagEntries and Edges precede Node/Nodes.
        be.reset_counts();
        let snap_req = StoreRead::Snapshot {
            reads: vec![
                nte_req(None, None),
                edges_req(),
                StoreRead::Node { id: "pub-1".into() },
                StoreRead::Node { id: "gone-1".into() },
                nodes_req.clone(),
            ],
        };
        let snap_res = StoreReadResult::Snapshot(StoreSnapshot {
            results: vec![
                StoreReadResult::NodeTagEntries(vec![
                    tag_entry("pub-1", "note"),
                    tag_entry("pub-2", "note"),
                    tag_entry("priv-w2", "note"),
                    tag_entry("gone-1", "note"),
                ]),
                StoreReadResult::Edges(vec![
                    edge("pub-1", "node:pub-2"),
                    edge("pub-1", "node:priv-w2"),
                    edge("pub-1", "node:gone-1"),
                ]),
                StoreReadResult::Node(Some(pub1.clone())),
                StoreReadResult::Node(None),
                StoreReadResult::Nodes(vec![pub2.clone(), priv_w2.clone()]),
            ],
            ..Default::default()
        });
        let filtered = match w1_pol
            .filter_read_result(be.as_ref(), &snap_req, snap_res, &mut HashMap::new())
            .unwrap()
        {
            StoreReadResult::Snapshot(s) => s.results,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(be.counts(), (vec![], vec![], 0));
        match &filtered[0] {
            StoreReadResult::NodeTagEntries(v) => {
                assert_eq!(
                    v.iter().map(|e| e.node_id.as_str()).collect::<Vec<_>>(),
                    vec!["pub-1", "pub-2"]
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        match &filtered[1] {
            StoreReadResult::Edges(v) => {
                assert_eq!(
                    v.iter().map(|e| e.dst.as_str()).collect::<Vec<_>>(),
                    vec!["node:pub-2", "node:gone-1"]
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        match &filtered[4] {
            StoreReadResult::Nodes(v) => {
                assert_eq!(v.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec!["pub-2"]);
            }
            other => panic!("unexpected {other:?}"),
        }

        // Direct restricted Node(Some) still returns Forbidden (before or after other sub-results).
        be.reset_counts();
        let err = w1_pol
            .filter_read_result(
                be.as_ref(),
                &StoreRead::Snapshot {
                    reads: vec![StoreRead::Node { id: "priv-w2".into() }, nte_req(None, None)],
                },
                StoreReadResult::Snapshot(StoreSnapshot {
                    results: vec![
                        StoreReadResult::Node(Some(priv_w2.clone())),
                        StoreReadResult::NodeTagEntries(vec![
                            tag_entry("u1", "note"),
                            tag_entry("u2", "note"),
                        ]),
                    ],
                    ..Default::default()
                }),
                &mut HashMap::new(),
            )
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code());
        assert_eq!(be.counts(), (vec![], vec![], 0));

        be.reset_counts();
        let err = w1_pol
            .filter_read_result(
                be.as_ref(),
                &StoreRead::Snapshot {
                    reads: vec![nte_req(None, None), StoreRead::Node { id: "priv-w2".into() }],
                },
                StoreReadResult::Snapshot(StoreSnapshot {
                    results: vec![
                        StoreReadResult::NodeTagEntries(vec![tag_entry("priv-w2", "note")]),
                        StoreReadResult::Node(Some(priv_w2.clone())),
                    ],
                    ..Default::default()
                }),
                &mut HashMap::new(),
            )
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code());
        assert_eq!(be.counts(), (vec![], vec![], 0));

        // Earlier invalid ID still returns InternalError before a later restricted Node(Some).
        let err = w1_pol
            .filter_read_result(
                be.as_ref(),
                &StoreRead::Snapshot {
                    reads: vec![nte_req(None, None), StoreRead::Node { id: "priv-w2".into() }],
                },
                StoreReadResult::Snapshot(StoreSnapshot {
                    results: vec![
                        StoreReadResult::NodeTagEntries(vec![tag_entry("bad id", "note")]),
                        StoreReadResult::Node(Some(priv_w2)),
                    ],
                    ..Default::default()
                }),
                &mut HashMap::new(),
            )
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::InternalError.code());

        // Unseeded IDs across Snapshot sub-results coalesce into one shared Snapshot prefetch.
        be.reset_counts();
        let _ = w1_pol
            .filter_read_result(
                be.as_ref(),
                &StoreRead::Snapshot {
                    reads: vec![
                        StoreRead::Node { id: "pub-1".into() },
                        nte_req(None, None),
                        edges_req(),
                    ],
                },
                StoreReadResult::Snapshot(StoreSnapshot {
                    results: vec![
                        StoreReadResult::Node(Some(pub1.clone())),
                        StoreReadResult::NodeTagEntries(vec![
                            tag_entry("pub-1", "note"),
                            tag_entry("u1", "note"),
                            tag_entry("u2", "note"),
                        ]),
                        StoreReadResult::Edges(vec![edge("u1", "node:u3")]),
                    ],
                    ..Default::default()
                }),
                &mut HashMap::new(),
            )
            .unwrap();
        assert_eq!(
            be.counts(),
            (vec![], vec![vec!["u1".into(), "u2".into(), "u3".into()]], 0)
        );

        // Soft-deleted nodes (deleted == true) are not pre-seeded as active, matching
        // StoreRead::Node -> Node(None) (and custom backends returning Some(deleted)).
        be.reset_counts();
        let del_req = StoreRead::Snapshot {
            reads: vec![nodes_req.clone(), nte_req(None, None), edges_req()],
        };
        let del_res = || {
            StoreReadResult::Snapshot(StoreSnapshot {
                results: vec![
                    StoreReadResult::Nodes(vec![pub1.clone(), del_pub.clone(), del_priv.clone()]),
                    StoreReadResult::NodeTagEntries(vec![
                        tag_entry("del-pub", "note"),
                        tag_entry("del-priv", "note"),
                    ]),
                    StoreReadResult::Edges(vec![
                        edge("pub-1", "node:del-pub"),
                        edge("pub-1", "node:del-priv"),
                    ]),
                ],
                ..Default::default()
            })
        };
        let out = match w1_pol
            .filter_read_result(be.as_ref(), &del_req, del_res(), &mut HashMap::new())
            .unwrap()
        {
            StoreReadResult::Snapshot(s) => s.results,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            be.counts(),
            (vec![], vec![vec!["del-pub".into(), "del-priv".into()]], 0)
        );
        assert!(matches!(&out[1], StoreReadResult::NodeTagEntries(v) if v.is_empty()));
        assert!(matches!(&out[2], StoreReadResult::Edges(v) if v.len() == 2));

        be.state
            .lock()
            .unwrap()
            .override_nodes
            .insert("del-priv".into(), Some(del_priv.clone()));
        let out = match w1_pol
            .filter_read_result(be.as_ref(), &del_req, del_res(), &mut HashMap::new())
            .unwrap()
        {
            StoreReadResult::Snapshot(s) => s.results,
            other => panic!("unexpected {other:?}"),
        };
        match &out[2] {
            StoreReadResult::Edges(v) => {
                assert_eq!(v.iter().map(|e| e.dst.as_str()).collect::<Vec<_>>(), vec!["node:del-pub"]);
            }
            other => panic!("unexpected {other:?}"),
        }
        be.reset_faults();

        // A node literally named "node:lit" must not seed/poison visibility for "lit".
        let prefixed_pub = Node {
            id: "node:lit".into(),
            tags: vec!["note".into()],
            owner: "human:alice".into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted: false,
        };
        let out = match w1_pol
            .filter_read_result(
                be.as_ref(),
                &StoreRead::Snapshot { reads: vec![nodes_req, nte_req(None, None)] },
                StoreReadResult::Snapshot(StoreSnapshot {
                    results: vec![
                        StoreReadResult::Nodes(vec![prefixed_pub]),
                        StoreReadResult::NodeTagEntries(vec![tag_entry("node:lit", "note")]),
                    ],
                    ..Default::default()
                }),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Snapshot(s) => s.results,
            other => panic!("unexpected {other:?}"),
        };
        assert!(matches!(&out[1], StoreReadResult::NodeTagEntries(v) if v.is_empty()));
    }

    struct RevokingAuthorizer {
        allow_secret: AtomicBool,
    }
    impl ReadAuthorizer for RevokingAuthorizer {
        fn name(&self) -> &str {
            "revoking_test_authz"
        }
        fn can_read_node(
            &self,
            _ctx: &ReadAuthContext,
            node: &Node,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            if node.id == "err-node" {
                return Err("authorizer error on err-node".into());
            }
            if node.has_tag("channel:secret") {
                return Ok(self.allow_secret.load(Ordering::SeqCst));
            }
            Ok(true)
        }
        fn on_event(&self, event: &StoreEvent) -> bool {
            if event.kind == "acl.revoke" {
                self.allow_secret.store(false, Ordering::SeqCst);
                return true;
            }
            false
        }
    }

    #[test]
    fn read_policy_batch_event_eviction_and_read_authorizer_invalidation() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        let w2 = Caller::agent("w2").unwrap();
        put_nodes(
            &store,
            &alice,
            vec![
                ("pub-1".into(), vec!["note"], json!({})),
                ("sec-1".into(), vec!["note", "channel:secret"], json!({})),
                ("sec-2".into(), vec!["note", "channel:secret"], json!({})),
                ("err-node".into(), vec!["note"], json!({})),
            ],
        );
        put_nodes(
            &store,
            &w2,
            vec![
                ("a".into(), vec!["note"], json!({"visibility": "private"})),
                ("b".into(), vec!["note"], json!({"visibility": "private"})),
                ("priv-w2".into(), vec!["note"], json!({"visibility": "private"})),
            ],
        );
        let w1_pol = policy_for("agent:w1");
        let ev_req = StoreRead::EventsSince { since_seq: 0, limit: None };

        // Stale pre-batch cache entries remain visible before node.* eviction, then are
        // evicted (even by a statically hidden node.put) and re-fetched in one Snapshot.
        let mut stale_cache = HashMap::from([("a".to_string(), true), ("b".to_string(), true)]);
        be.reset_counts();
        let got_seqs = match w1_pol
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(vec![
                    ev(1, "note.tick", "human:alice", "node:a", json!({})),
                    ev(2, "node.put", "agent:w2", "node:a", json!({"id": "a"})),
                    ev(3, "node.put", "agent:w2", "node:b", json!({"id": "b", "visibility": "private"})),
                    ev(4, "note.tick", "human:alice", "node:a", json!({})),
                    ev(5, "note.tick", "human:alice", "node:b", json!({})),
                ]),
                &mut stale_cache,
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => v.into_iter().map(|e| e.seq).collect::<Vec<_>>(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(got_seqs, vec![1]);
        assert_eq!(stale_cache.get("a"), Some(&false));
        assert_eq!(stale_cache.get("b"), Some(&false));
        assert_eq!(be.counts(), (vec![], vec![vec!["a".into(), "b".into()]], 0));

        // ReadAuthorizer evaluates lazily in exact observe_event order (fresh cache).
        let authz = Arc::new(RevokingAuthorizer { allow_secret: AtomicBool::new(true) });
        let server_auth =
            StoreServerAuth::unarmed().with_read_authorizer(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>);
        let bob_pol = StoreSessionAuth::for_principal(server_auth, "agent:bob").unwrap().read_policy();
        let revoke_batch = vec![
            ev(1, "note.tick", "human:alice", "node:sec-1", json!({})),
            ev(2, "note.tick", "human:alice", "node:sec-2", json!({})),
            ev(3, "acl.revoke", "human:alice", "role:lead", json!({})),
            ev(4, "note.tick", "human:alice", "node:sec-1", json!({})),
            ev(5, "note.tick", "human:alice", "node:sec-2", json!({})),
        ];
        be.reset_counts();
        let got_seqs = match bob_pol
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(revoke_batch.clone()),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => v.into_iter().map(|e| e.seq).collect::<Vec<_>>(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(got_seqs, vec![1, 2, 3]);
        assert_eq!(
            be.counts(),
            (vec![], vec![vec!["sec-1".into(), "sec-2".into(), "role:lead".into()]], 0)
        );

        // With a pre-populated cache, on_event clearing triggers a single batched re-prefetch.
        authz.allow_secret.store(true, Ordering::SeqCst);
        let mut warm_cache = HashMap::from([
            ("sec-1".to_string(), true),
            ("sec-2".to_string(), true),
            ("role:lead".to_string(), true),
        ]);
        be.reset_counts();
        let got_seqs = match bob_pol
            .filter_read_result(
                be.as_ref(),
                &ev_req,
                StoreReadResult::Events(revoke_batch),
                &mut warm_cache,
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => v.into_iter().map(|e| e.seq).collect::<Vec<_>>(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(got_seqs, vec![1, 2, 3]);
        assert_eq!(
            be.counts(),
            (vec![], vec![vec!["role:lead".into(), "sec-1".into(), "sec-2".into()]], 0)
        );

        // Inside Snapshot, on_event clearing also re-prefetches later sub-results in a batch.
        authz.allow_secret.store(true, Ordering::SeqCst);
        let mut snap_cache = HashMap::from([
            ("sec-1".to_string(), true),
            ("sec-2".to_string(), true),
        ]);
        be.reset_counts();
        let snap_out = match bob_pol
            .filter_read_result(
                be.as_ref(),
                &StoreRead::Snapshot { reads: vec![ev_req, nte_req(None, None)] },
                StoreReadResult::Snapshot(StoreSnapshot {
                    results: vec![
                        StoreReadResult::Events(vec![ev(
                            1,
                            "acl.revoke",
                            "human:alice",
                            "role:lead",
                            json!({}),
                        )]),
                        StoreReadResult::NodeTagEntries(vec![
                            tag_entry("sec-1", "note"),
                            tag_entry("sec-2", "note"),
                        ]),
                    ],
                    ..Default::default()
                }),
                &mut snap_cache,
            )
            .unwrap()
        {
            StoreReadResult::Snapshot(s) => s.results,
            other => panic!("unexpected {other:?}"),
        };
        assert!(matches!(&snap_out[1], StoreReadResult::NodeTagEntries(v) if v.is_empty()));
        assert_eq!(
            be.counts(),
            (vec!["role:lead".into()], vec![vec!["sec-1".into(), "sec-2".into()]], 0)
        );

        // ReadAuthorizer error on dst behind invisible src is deferred and short-circuited.
        match bob_pol
            .filter_read_result(
                be.as_ref(),
                &edges_req(),
                StoreReadResult::Edges(vec![edge("priv-w2", "err-node")]),
                &mut HashMap::new(),
            )
            .unwrap()
        {
            StoreReadResult::Edges(v) => assert!(v.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            bob_pol
                .filter_read_result(
                    be.as_ref(),
                    &edges_req(),
                    StoreReadResult::Edges(vec![edge("pub-1", "err-node")]),
                    &mut HashMap::new(),
                )
                .unwrap_err()
                .code,
            RpcErrorCode::InternalError.code()
        );
    }

    #[test]
    fn read_policy_batch_commit_nodes_tagged_page_incoming_tree_and_refill_window() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        let w2 = Caller::agent("w2").unwrap();
        let w1_pol = policy_for("agent:w1");

        put_nodes(
            &store,
            &alice,
            (0..100).map(|i| (format!("c-{i:03}"), vec!["commit"], json!({}))).collect(),
        );
        put_nodes(
            &store,
            &w2,
            vec![("priv-w2".into(), vec!["note"], json!({"visibility": "private"}))],
        );
        be.state.lock().unwrap().unexpected_variant_ids.insert("c-099".into());

        // authorize_commit_nodes: 100 unique IDs (plus duplicates & unexpected variant -> Ok).
        let mut pre = vec![
            Precondition::NodeVersion { id: "node:c-000".into(), expected: 1 },
            Precondition::NodeVersion { id: " c-000 ".into(), expected: 1 },
            Precondition::EdgeExists {
                src: "c-001".into(),
                dst: Handle::Node("c-002".into()),
                kind: None,
                exists: false,
            },
        ];
        for i in 3..20 {
            pre.push(Precondition::NodeVersion { id: format!("c-{i:03}"), expected: 1 });
        }
        let ops: Vec<CommitOp> = (20..100)
            .map(|i| match i % 5 {
                0 => CommitOp::PutNode {
                    id: Some(format!("c-{i:03}")),
                    tags: vec![],
                    owner: "agent:w1".into(),
                    body: json!({}),
                },
                1 => CommitOp::PatchNode {
                    id: format!("c-{i:03}"),
                    patch: json!({}),
                    actor: "agent:w1".into(),
                },
                2 => CommitOp::DeleteNode {
                    id: format!("c-{i:03}"),
                    actor: "agent:w1".into(),
                },
                3 => CommitOp::AddTags {
                    id: format!("c-{i:03}"),
                    tags: vec!["x".into()],
                    actor: "agent:w1".into(),
                },
                _ => CommitOp::RemoveTags {
                    id: format!("c-{i:03}"),
                    tags: vec!["x".into()],
                    actor: "agent:w1".into(),
                },
            })
            .collect();
        be.reset_counts();
        w1_pol.authorize_commit_nodes(be.as_ref(), &pre, &ops).unwrap();
        let (nodes, snaps, _) = be.counts();
        assert!(nodes.is_empty(), "expected 0 single Node reads, got {}", nodes.len());
        assert_eq!(snaps.len(), 100usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(batch_sizes(&snaps), vec![64, 36]);

        // Singleton authorize_commit_nodes uses 1 StoreRead::Node; AllowAll/DenyAll use 0.
        be.reset_counts();
        w1_pol.authorize_commit_nodes(be.as_ref(), &pre[..2], &[]).unwrap();
        assert_eq!(be.counts(), (vec!["c-000".into()], vec![], 0));
        be.reset_counts();
        SessionReadPolicy::AllowAll.authorize_commit_nodes(be.as_ref(), &pre, &ops).unwrap();
        assert!(matches!(
            SessionReadPolicy::DenyAll.authorize_commit_nodes(be.as_ref(), &pre, &ops),
            Err(CommitError::PermissionDenied(_))
        ));
        assert_eq!(be.counts(), (vec![], vec![], 0));

        // Restricted node before invalid ID returns PermissionDenied (not Backend error).
        let err = w1_pol
            .authorize_commit_nodes(
                be.as_ref(),
                &[
                    Precondition::NodeVersion { id: "priv-w2".into(), expected: 1 },
                    Precondition::NodeVersion { id: "bad id".into(), expected: 1 },
                ],
                &[],
            )
            .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "got {err:?}");
        be.reset_faults();

        // execute_tagged_page batches out_edges targets and skips already-returned page nodes.
        put_nodes(
            &store,
            &alice,
            (0..100).map(|i| (format!("p-{i:03}"), vec!["page"], json!({}))).collect(),
        );
        put_nodes(
            &store,
            &w2,
            (0..100)
                .map(|i| {
                    let body = if i == 0 { json!({"visibility": "private"}) } else { json!({}) };
                    (format!("t-{i:03}"), vec!["target"], body)
                })
                .collect(),
        );
        let page_edges: Vec<CommitOp> = (0..100)
            .flat_map(|i| {
                [
                    CommitOp::PutEdge {
                        src: format!("p-{i:03}"),
                        dst: Handle::Node(format!("t-{i:03}")),
                        kind: Some("relates_to".into()),
                        actor: alice.principal.clone(),
                    },
                    CommitOp::PutEdge {
                        src: format!("p-{i:03}"),
                        dst: Handle::Node(format!("p-{:03}", (i + 1) % 100)),
                        kind: Some("relates_to".into()),
                        actor: alice.principal.clone(),
                    },
                ]
            })
            .collect();
        store.commit_as(&alice, &[], &page_edges).unwrap();
        be.reset_counts();
        let page = w1_pol
            .execute_tagged_page(
                be.as_ref(),
                &TaggedPageQuery {
                    tag: "page".into(),
                    limit: Some(100),
                    include_out_edges: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(page.items.len(), 100);
        let total_out: usize = page.items.iter().map(|it| it.out_edges.len()).sum();
        assert_eq!(total_out, 199);
        let (nodes, snaps, _) = be.counts();
        assert!(nodes.is_empty(), "expected 0 single Node reads, got {}", nodes.len());
        assert_eq!(snaps.len(), 100usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(batch_sizes(&snaps), vec![64, 36]);

        // execute_incoming_tree seeds tag_entries visibility from returned tree.items.
        put_nodes(&store, &alice, vec![("root".into(), vec!["tree"], json!({}))]);
        let tree_edges: Vec<CommitOp> = (0..100)
            .map(|i| CommitOp::PutEdge {
                src: format!("t-{i:03}"),
                dst: Handle::Node("root".into()),
                kind: Some("reply_to".into()),
                actor: alice.principal.clone(),
            })
            .collect();
        store.commit_as(&alice, &[], &tree_edges).unwrap();
        be.reset_counts();
        let tree = w1_pol
            .execute_incoming_tree(
                be.as_ref(),
                &IncomingTreeQuery {
                    root_id: "root".into(),
                    edge_kinds: vec!["reply_to".into()],
                    limit: Some(100),
                    include_tag_entries: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(tree.items.len(), 99);
        assert!(tree.tag_entries.iter().all(|e| e.node_id != "t-000"));
        let (nodes, snaps, _) = be.counts();
        assert_eq!(nodes, vec!["root"]);
        assert!(snaps.is_empty(), "expected 0 Snapshot reads, got {snaps:?}");

        // execute_events_page refill windowing: 65 hidden bare-missing events (1 + 64), then
        // 1 visible event followed by 127 more distinct events; the 128-event refill only
        // prefetches its first 64-event window (not all 128).
        let refill_be = CountingReadBackend::new();
        let refill_store = refill_be.store();
        put_nodes(&refill_store, &alice, vec![("vis-0".into(), vec!["ok"], json!({}))]);
        let start_seq = refill_store.head_seq().unwrap();
        let mut emit_ops: Vec<CommitOp> = (0..65)
            .map(|i| CommitOp::EmitEvent {
                kind: "note.tick".into(),
                actor: alice.principal.clone(),
                target: format!("node:gone-{i:03}"),
                payload: json!({}),
            })
            .collect();
        emit_ops.push(CommitOp::EmitEvent {
            kind: "note.tick".into(),
            actor: alice.principal.clone(),
            target: "node:vis-0".into(),
            payload: json!({}),
        });
        emit_ops.extend((0..127).map(|i| CommitOp::EmitEvent {
            kind: "note.tick".into(),
            actor: alice.principal.clone(),
            target: format!("node:tail-{i:03}"),
            payload: json!({}),
        }));
        refill_store.commit_as(&alice, &[], &emit_ops).unwrap();
        refill_be.reset_counts();
        match w1_pol
            .execute_read(
                refill_be.as_ref(),
                StoreRead::EventsSince { since_seq: start_seq, limit: Some(1) },
            )
            .unwrap()
        {
            StoreReadResult::Events(v) => {
                assert_eq!(v.len(), 1);
                assert_eq!(v[0].target, "node:vis-0");
            }
            other => panic!("unexpected {other:?}"),
        }
        let (nodes, snaps, other) = refill_be.counts();
        assert_eq!(other, 3, "expected 3 EventsSince pages (1, 64, 128)");
        assert_eq!(nodes, vec!["gone-000"]);
        assert_eq!(batch_sizes(&snaps), vec![64, 64]);
    }

    #[test]
    fn read_policy_tagged_page_batches_incoming_summaries_with_exact_parity() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        let w1 = Caller::agent("w1").unwrap();
        let w2 = Caller::agent("w2").unwrap();
        let w1_pol = policy_for("agent:w1");
        let alice_pol = policy_for("human:alice");

        let reference_summary =
            |pol: &SessionReadPolicy, root_id: &str, spec: &IncomingSummarySpec| {
                let tree = pol
                    .execute_incoming_tree(
                        be.inner.as_ref(),
                        &IncomingTreeQuery {
                            root_id: root_id.to_string(),
                            edge_kinds: spec.edge_kinds.clone(),
                            exclusion: spec.exclusion.clone(),
                            max_nodes: spec.max_descendants,
                            limit: Some(500),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                if tree.items.is_empty() {
                    return None;
                }
                let max_owners = spec.max_owners.min(16);
                let mut owners = Vec::new();
                for it in &tree.items {
                    if owners.len() >= max_owners {
                        break;
                    }
                    if !owners.contains(&it.node.owner) {
                        owners.push(it.node.owner.clone());
                    }
                }
                let last = tree.items.last();
                Some(IncomingSummary {
                    count: tree.items.len(),
                    last_created_at: last.map(|it| it.edge.created_at),
                    last_id: last.map(|it| it.node.id.clone()),
                    owners,
                })
            };

        // 1. 75 roots (72 with 3 flat replies each = 216 replies, 3 empty), plus private,
        //    owner_only, excluded intermediate, hidden-but-non-excluded intermediate, diamond,
        //    cycle, and self-loop/multi-kind cases.
        put_nodes(
            &store,
            &alice,
            (0..75).map(|i| (format!("m-{i:02}"), vec!["msg"], json!({}))).collect(),
        );
        let mut reply_nodes_alice = Vec::new();
        let mut reply_nodes_w2 = Vec::new();
        let mut edge_ops = Vec::new();
        for i in 0..72 {
            for j in 0..3 {
                let rid = format!("r-{i:02}-{j}");
                if i == 0 && j == 0 {
                    reply_nodes_w2.push((rid.clone(), vec!["rep"], json!({"visibility": "private"})));
                } else if i == 0 && j == 1 {
                    reply_nodes_alice.push((rid.clone(), vec!["rep", "visibility:owner_only"], json!({})));
                } else if i == 1 && j == 0 {
                    reply_nodes_alice.push((rid.clone(), vec!["rep", "superseded"], json!({})));
                } else if j == 2 {
                    reply_nodes_w2.push((rid.clone(), vec!["rep"], json!({})));
                } else {
                    reply_nodes_alice.push((rid.clone(), vec!["rep"], json!({})));
                }
                edge_ops.push(CommitOp::PutEdge {
                    src: rid,
                    dst: Handle::Node(format!("m-{i:02}")),
                    kind: Some("replies_to".into()),
                    actor: alice.principal.clone(),
                });
            }
            // Unrelated edge kind must be ignored and filtered at the backend for single-kind specs.
            edge_ops.push(CommitOp::PutEdge {
                src: format!("r-{i:02}-0"),
                dst: Handle::Node(format!("m-{i:02}")),
                kind: Some("relates_to".into()),
                actor: alice.principal.clone(),
            });
        }
        // Hidden-but-non-excluded parent r-00-0 still exposes its public child g-00 (matching
        // execute_incoming_tree); excluded parent r-01-0 blocks g-01.
        reply_nodes_alice.push(("g-00".into(), vec!["rep"], json!({})));
        reply_nodes_alice.push(("g-01".into(), vec!["rep"], json!({})));
        // Diamond + cycle on m-02: d-02 points to both r-02-0 and r-02-1; m-02 points to d-02.
        reply_nodes_alice.push(("d-02".into(), vec!["rep"], json!({})));
        // Private-only root m-72: all replies hidden from w1, visible to w2.
        reply_nodes_w2.push(("r-72-priv".into(), vec!["rep", "visibility:self"], json!({})));
        put_nodes(&store, &alice, reply_nodes_alice);
        put_nodes(&store, &w2, reply_nodes_w2);
        put_nodes(&store, &w1, vec![("r-03-w1".into(), vec!["rep"], json!({}))]);
        edge_ops.extend([
            CommitOp::PutEdge {
                src: "g-00".into(),
                dst: Handle::Node("r-00-0".into()),
                kind: Some("replies_to".into()),
                actor: alice.principal.clone(),
            },
            CommitOp::PutEdge {
                src: "g-01".into(),
                dst: Handle::Node("r-01-0".into()),
                kind: Some("replies_to".into()),
                actor: alice.principal.clone(),
            },
            CommitOp::PutEdge {
                src: "d-02".into(),
                dst: Handle::Node("r-02-0".into()),
                kind: Some("replies_to".into()),
                actor: alice.principal.clone(),
            },
            CommitOp::PutEdge {
                src: "d-02".into(),
                dst: Handle::Node("r-02-1".into()),
                kind: Some("replies_to".into()),
                actor: alice.principal.clone(),
            },
            CommitOp::PutEdge {
                src: "m-02".into(),
                dst: Handle::Node("d-02".into()),
                kind: Some("replies_to".into()),
                actor: alice.principal.clone(),
            },
            CommitOp::PutEdge {
                src: "r-72-priv".into(),
                dst: Handle::Node("m-72".into()),
                kind: Some("replies_to".into()),
                actor: w2.principal.clone(),
            },
            CommitOp::PutEdge {
                src: "r-03-w1".into(),
                dst: Handle::Node("m-03".into()),
                kind: Some("replies_to".into()),
                actor: w1.principal.clone(),
            },
            CommitOp::PutEdge {
                src: "r-03-w1".into(),
                dst: Handle::Node("m-03".into()),
                kind: Some("forked_from".into()),
                actor: w1.principal.clone(),
            },
        ]);
        store.commit_as(&alice, &[], &edge_ops).unwrap();

        let spec = IncomingSummarySpec {
            edge_kinds: vec!["replies_to".into()],
            exclusion: TagExclusion {
                exclude_tags: vec!["superseded".into()],
                ..Default::default()
            },
            max_owners: 3,
            max_descendants: Some(200),
        };
        let req = TaggedPageQuery {
            tag: "msg".into(),
            limit: Some(75),
            incoming_summary: Some(spec.clone()),
            ..Default::default()
        };

        be.reset_counts();
        let page = w1_pol.execute_tagged_page(be.as_ref(), &req).unwrap();
        assert_eq!(page.items.len(), 75);
        let (nodes, snaps, other) = be.counts();
        let (tree_calls, had_sum, edge_kinds) = {
            let st = be.state.lock().unwrap();
            (
                st.incoming_tree_calls,
                st.tagged_page_had_summary.clone(),
                st.edge_read_kinds.clone(),
            )
        };
        assert_eq!(tree_calls, 0, "expected 0 per-root query_incoming_tree calls");
        assert_eq!(had_sum, vec![false], "backend batch_req should skip redundant incoming_summary");
        assert!(
            edge_kinds.iter().all(|k| k.as_deref() == Some("replies_to")),
            "single-kind spec must push kind filter to StoreRead::Edges"
        );
        assert!(
            nodes.len() + snaps.len() + other <= 16,
            "expected batched reads <= 16 (got nodes={}, snaps={}, other={})",
            nodes.len(),
            snaps.len(),
            other
        );

        for pol in [&w1_pol, &alice_pol] {
            for s in [
                spec.clone(),
                IncomingSummarySpec { max_descendants: Some(2), max_owners: 1, ..spec.clone() },
                IncomingSummarySpec {
                    edge_kinds: vec!["replies_to".into(), "forked_from".into()],
                    ..spec.clone()
                },
            ] {
                let got = pol
                    .execute_tagged_page(
                        be.as_ref(),
                        &TaggedPageQuery { incoming_summary: Some(s.clone()), ..req.clone() },
                    )
                    .unwrap();
                for it in &got.items {
                    assert_eq!(
                        it.incoming_summary,
                        reference_summary(pol, &it.node.id, &s),
                        "summary mismatch for {} with spec {s:?}",
                        it.node.id
                    );
                }
            }
        }

        // 2. limit=1 only hydrates the single returned root (never the 32-item lookahead batch).
        be.reset_counts();
        let one = w1_pol
            .execute_tagged_page(be.as_ref(), &TaggedPageQuery { limit: Some(1), ..req.clone() })
            .unwrap();
        assert_eq!(one.items.len(), 1);
        assert!(!one.exhausted);
        assert_eq!(one.items[0].node.id, "m-74");
        assert!(one.items[0].incoming_summary.is_none());
        {
            let st = be.state.lock().unwrap();
            assert_eq!(st.edge_read_kinds.len(), 1, "only 1 root probed for limit=1");
            assert_eq!(st.tagged_page_had_summary, vec![false]);
        }

        // 3. Empty edge_kinds yields 0 extra reads; invalid edge_kind / exclusion tag fails closed.
        be.reset_counts();
        let empty_kind = w1_pol
            .execute_tagged_page(
                be.as_ref(),
                &TaggedPageQuery {
                    incoming_summary: Some(IncomingSummarySpec::default()),
                    ..req.clone()
                },
            )
            .unwrap();
        assert!(empty_kind.items.iter().all(|it| it.incoming_summary.is_none()));
        assert!(be.state.lock().unwrap().edge_read_kinds.is_empty());
        assert!(w1_pol
            .execute_tagged_page(
                be.as_ref(),
                &TaggedPageQuery {
                    tag: "no_such_tag".into(),
                    incoming_summary: Some(IncomingSummarySpec {
                        edge_kinds: vec!["bad\0kind".into()],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .is_err());
        assert!(w1_pol
            .execute_tagged_page(
                be.as_ref(),
                &TaggedPageQuery {
                    tag: "no_such_tag".into(),
                    incoming_summary: Some(IncomingSummarySpec {
                        edge_kinds: vec!["replies_to".into()],
                        exclusion: TagExclusion {
                            exclude_tags: vec!["bad\0tag".into()],
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .is_err());

        // 4. Snapshot failure and truncation fall back cleanly to execute_incoming_tree.
        for mode in ["fail", "truncate"] {
            be.reset_faults();
            be.reset_counts();
            {
                let mut st = be.state.lock().unwrap();
                if mode == "fail" {
                    st.fail_all_snapshots = true;
                } else {
                    st.truncate_snapshots = true;
                }
            }
            let fb = w1_pol.execute_tagged_page(be.as_ref(), &req).unwrap();
            for it in &fb.items {
                assert_eq!(
                    it.incoming_summary,
                    reference_summary(&w1_pol, &it.node.id, &spec),
                    "fallback {mode} mismatch for {}",
                    it.node.id
                );
            }
        }
        be.reset_faults();

        // 5. >500 descendants preserve the limit=500 tail truncation before visibility filtering.
        put_nodes(&store, &alice, vec![("big".into(), vec!["big_msg"], json!({}))]);
        let mut big_nodes_alice = Vec::new();
        let mut big_nodes_w2 = Vec::new();
        let mut big_edges = Vec::new();
        for i in 0..520 {
            let id = format!("br-{i:03}");
            if i == 519 {
                big_nodes_w2.push((id.clone(), vec!["rep"], json!({"visibility": "private"})));
            } else {
                big_nodes_alice.push((id.clone(), vec!["rep"], json!({})));
            }
            big_edges.push(CommitOp::PutEdge {
                src: id,
                dst: Handle::Node("big".into()),
                kind: Some("replies_to".into()),
                actor: alice.principal.clone(),
            });
        }
        put_nodes(&store, &alice, big_nodes_alice);
        put_nodes(&store, &w2, big_nodes_w2);
        store.commit_as(&alice, &[], &big_edges).unwrap();
        let big_spec = IncomingSummarySpec { max_descendants: Some(1000), ..spec.clone() };
        let big_page = w1_pol
            .execute_tagged_page(
                be.as_ref(),
                &TaggedPageQuery {
                    tag: "big_msg".into(),
                    limit: Some(10),
                    incoming_summary: Some(big_spec.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            big_page.items[0].incoming_summary,
            reference_summary(&w1_pol, "big", &big_spec)
        );
        assert_eq!(big_page.items[0].incoming_summary.as_ref().unwrap().count, 499);

        // 6. ReadAuthorizer can_read_target is enforced only on roots with non-empty incoming
        //    subtrees (matching prior execute_incoming_tree gating) and fails closed.
        #[derive(Debug)]
        struct DenyTargetAuthz(&'static str);
        impl ReadAuthorizer for DenyTargetAuthz {
            fn name(&self) -> &str {
                "deny_target_test_authz"
            }
            fn can_read_node(
                &self,
                _ctx: &ReadAuthContext,
                _node: &Node,
                _read: Option<&StoreReadFn<'_>>,
            ) -> Result<bool, String> {
                Ok(true)
            }
            fn can_read_target(
                &self,
                _ctx: &ReadAuthContext,
                req: &StoreRead,
                _read: &StoreReadFn<'_>,
            ) -> Result<bool, String> {
                Ok(!matches!(req, StoreRead::Node { id } if id == self.0))
            }
        }
        let deny_active = StoreSessionAuth::for_principal(
            StoreServerAuth::unarmed().with_read_authorizer(Arc::new(DenyTargetAuthz("m-00"))),
            "agent:w1",
        )
        .unwrap()
        .read_policy();
        let err = deny_active.execute_tagged_page(be.as_ref(), &req).unwrap_err();
        assert_eq!(err.code, impromptu_core::rpc::RpcErrorCode::Forbidden.code());
        let deny_empty = StoreSessionAuth::for_principal(
            StoreServerAuth::unarmed().with_read_authorizer(Arc::new(DenyTargetAuthz("m-74"))),
            "agent:w1",
        )
        .unwrap()
        .read_policy();
        assert!(deny_empty.execute_tagged_page(be.as_ref(), &req).is_ok());
        // Fallback path preserves the same empty-root target-check gating and active-root denial.
        be.state.lock().unwrap().fail_all_snapshots = true;
        assert!(deny_empty.execute_tagged_page(be.as_ref(), &req).is_ok());
        assert_eq!(
            deny_active.execute_tagged_page(be.as_ref(), &req).unwrap_err().code,
            impromptu_core::rpc::RpcErrorCode::Forbidden.code()
        );
        be.reset_faults();
    }

    async fn collect_watch_events(
        be: Arc<CountingReadBackend>,
        authz: Option<Arc<dyn ReadAuthorizer>>,
        since_seq: u64,
        filter: Option<WatchFilter>,
        expected_count: usize,
    ) -> Vec<StoreEvent> {
        let secret = [0x55u8; 32];
        let scope = "watch-batch-scope";
        let mut auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
            .with_primary_target(":memory:");
        if let Some(a) = authz {
            auth = auth.with_read_authorizer(a);
        }
        let opener: Arc<dyn StoreServerOpener> = Arc::new(FixedBackendOpener(Arc::clone(&be)));
        let shutdown = CancellationToken::new();
        let (c_io, s_io) = tokio::io::duplex(256 * 1024);
        let (cr, cw) = tokio::io::split(c_io);
        let (sr, sw) = tokio::io::split(s_io);
        let reg = build_store_registry_with_auth(
            "store-watch-batch",
            Some("0.1.0"),
            opener,
            auth,
            shutdown.clone(),
        )
        .unwrap();
        let srv = tokio::spawn(async move {
            RpcPeer::serve(BufReader::new(sr), sw, reg, None).await;
        });
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        let tok = mint_store_auth_token(&secret, Some(scope), "agent:w1").unwrap();
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "watch-client".into(),
                    auth_token: Some(tok),
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();
        let opened: StoreOpenResult = peer
            .call_typed(
                METHOD_STORE_OPEN,
                &StoreOpenParams { target: ":memory:".into(), ..Default::default() },
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .unwrap();

        be.reset_counts();
        let seen: Arc<Mutex<Vec<StoreEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_c = Arc::clone(&seen);
        let cancel = CancellationToken::new();
        let cancel_c = cancel.clone();
        let watch_peer = peer.clone();
        let watch_task = tokio::spawn(async move {
            watch_peer
                .stream_typed::<StoreWatchParams, StoreEvent, StoreWatchEnded, _>(
                    METHOD_STORE_WATCH,
                    &StoreWatchParams {
                        store_id: opened.store_id,
                        handles: None,
                        filter,
                        since_seq: Some(since_seq),
                        poll_ms: None,
                    },
                    None,
                    Some(cancel_c),
                    move |ev| {
                        seen_c.lock().unwrap().push(ev);
                        Ok(())
                    },
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while seen.lock().unwrap().len() < expected_count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("timed out waiting for watch events");
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        let _ = watch_task.await;
        peer.close();
        shutdown.cancel();
        let _ = srv.await;
        let out = seen.lock().unwrap().clone();
        out
    }

    #[tokio::test]
    async fn read_policy_batch_drain_watch_events_over_rpc() {
        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        let w2 = Caller::agent("w2").unwrap();

        // 100 public node.put events + 2 restricted nodes + 10 unmatched other.ping events.
        put_nodes(
            &store,
            &alice,
            (0..99).map(|i| (format!("w-{i:03}"), vec!["note"], json!({}))).collect(),
        );
        put_nodes(
            &store,
            &alice,
            vec![("w-owner".into(), vec!["note", "visibility:owner_only"], json!({}))],
        );
        put_nodes(
            &store,
            &w2,
            vec![("w-priv".into(), vec!["note"], json!({"visibility": "private"}))],
        );
        put_nodes(
            &store,
            &alice,
            vec![("w-099".into(), vec!["note"], json!({}))],
        );
        let noise_ops: Vec<CommitOp> = (0..10)
            .map(|i| CommitOp::EmitEvent {
                kind: "other.ping".into(),
                actor: alice.principal.clone(),
                target: format!("node:unmatched-{i:02}"),
                payload: json!({}),
            })
            .collect();
        store.commit_as(&alice, &[], &noise_ops).unwrap();

        let filter = WatchFilter { include_prefixes: vec!["w-".into()], ..Default::default() };
        let seen = collect_watch_events(Arc::clone(&be), None, 0, Some(filter), 100).await;
        assert_eq!(seen.len(), 100);
        assert!(seen.iter().all(|e| !e.target.contains("w-owner") && !e.target.contains("w-priv")));
        let (nodes, snaps, _) = be.counts();
        assert!(nodes.is_empty(), "expected 0 single Node reads, got {}", nodes.len());
        assert_eq!(snaps.len(), 100usize.div_ceil(MAX_SNAPSHOT_READS));
        assert_eq!(batch_sizes(&snaps), vec![64, 36]);
        assert!(snaps.iter().flatten().all(|id| !id.starts_with("unmatched-")));

        // Unmatched acl.revoke between two matched note.tick pairs still revokes in order.
        let authz_be = CountingReadBackend::new();
        let authz_store = authz_be.store();
        put_nodes(
            &authz_store,
            &alice,
            vec![
                ("sec-1".into(), vec!["note", "channel:secret"], json!({})),
                ("sec-2".into(), vec!["note", "channel:secret"], json!({})),
                ("pub-end".into(), vec!["note"], json!({})),
            ],
        );
        let start_seq = authz_store.head_seq().unwrap();
        authz_store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::EmitEvent {
                        kind: "note.tick".into(),
                        actor: alice.principal.clone(),
                        target: "node:sec-1".into(),
                        payload: json!({"phase": "before"}),
                    },
                    CommitOp::EmitEvent {
                        kind: "note.tick".into(),
                        actor: alice.principal.clone(),
                        target: "node:sec-2".into(),
                        payload: json!({"phase": "before"}),
                    },
                    CommitOp::EmitEvent {
                        kind: "acl.revoke".into(),
                        actor: alice.principal.clone(),
                        target: "role:lead".into(),
                        payload: json!({}),
                    },
                    CommitOp::EmitEvent {
                        kind: "note.tick".into(),
                        actor: alice.principal.clone(),
                        target: "node:sec-1".into(),
                        payload: json!({"phase": "after"}),
                    },
                    CommitOp::EmitEvent {
                        kind: "note.tick".into(),
                        actor: alice.principal.clone(),
                        target: "node:sec-2".into(),
                        payload: json!({"phase": "after"}),
                    },
                    CommitOp::EmitEvent {
                        kind: "note.tick".into(),
                        actor: alice.principal.clone(),
                        target: "node:pub-end".into(),
                        payload: json!({"phase": "after"}),
                    },
                ],
            )
            .unwrap();
        let authz = Arc::new(RevokingAuthorizer { allow_secret: AtomicBool::new(true) });
        let tick_filter = WatchFilter {
            include_prefixes: vec!["sec-".into(), "pub-".into()],
            ..Default::default()
        };
        let seen = collect_watch_events(
            Arc::clone(&authz_be),
            Some(authz),
            start_seq,
            Some(tick_filter),
            3,
        )
        .await;
        let got: Vec<(&str, &str)> = seen
            .iter()
            .map(|e| (e.target.as_str(), e.payload["phase"].as_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("node:sec-1", "before"),
                ("node:sec-2", "before"),
                ("node:pub-end", "after"),
            ]
        );
        let (nodes, snaps, _) = authz_be.counts();
        assert!(nodes.is_empty(), "expected 0 single Node reads, got {nodes:?}");
        assert_eq!(snaps, vec![vec!["sec-1", "sec-2", "pub-end"]]);
    }

    #[test]
    fn read_policy_owner_only_memo_and_zero_extra_public_reads() {
        use impromptu_store::orm::{ColSpec, ColType, SqlVal};
        use impromptu_store::{ReadAuthorizerHandle, STORE_PRINCIPAL};
        use std::collections::BTreeMap;
        use std::sync::atomic::AtomicUsize;

        struct MemoSpyAuthz {
            active: AtomicBool,
            allow_oo: AtomicBool,
            allow_sm_mu: AtomicBool,
            flip_oo_after_first: AtomicBool,
            disable_rbac_on_seq: AtomicUsize,
            demote_on_seq: AtomicUsize,
            revoke_sm_on_seq: AtomicUsize,
            deny_sm_mu_on_seq: AtomicUsize,
            backend: Arc<MemoryBackend>,
            rbac_calls: AtomicUsize,
            oo_calls: AtomicUsize,
            sm_calls: AtomicUsize,
            sm_mu_calls: AtomicUsize,
        }
        impl ReadAuthorizer for MemoSpyAuthz {
            fn name(&self) -> &str {
                "memo_spy"
            }
            fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
                self.rbac_calls.fetch_add(1, Ordering::SeqCst);
                Ok(self.active.load(Ordering::SeqCst))
            }
            fn can_read_table(
                &self,
                ctx: &ReadAuthContext,
                table: &str,
                _read: Option<&StoreReadFn<'_>>,
            ) -> Result<bool, String> {
                if table.eq_ignore_ascii_case("store_members") {
                    self.sm_calls.fetch_add(1, Ordering::SeqCst);
                    if ctx.multi_user && table == "store_members" {
                        self.sm_mu_calls.fetch_add(1, Ordering::SeqCst);
                        return Ok(self.allow_sm_mu.load(Ordering::SeqCst));
                    }
                }
                Ok(true)
            }
            fn allows_owner_only(
                &self,
                _ctx: &ReadAuthContext,
                _read: Option<&StoreReadFn<'_>>,
            ) -> Result<bool, String> {
                self.oo_calls.fetch_add(1, Ordering::SeqCst);
                let cur = self.allow_oo.load(Ordering::SeqCst);
                if self.flip_oo_after_first.swap(false, Ordering::SeqCst) {
                    self.allow_oo.store(false, Ordering::SeqCst);
                }
                Ok(cur)
            }
            fn on_event(&self, event: &StoreEvent) -> bool {
                if self.disable_rbac_on_seq.load(Ordering::SeqCst) == event.seq as usize {
                    self.active.store(false, Ordering::SeqCst);
                }
                if self.deny_sm_mu_on_seq.load(Ordering::SeqCst) == event.seq as usize {
                    self.allow_sm_mu.store(false, Ordering::SeqCst);
                }
                let set_role = |role: &str| {
                    self.backend
                        .commit(
                            &[],
                            &[CommitOp::TablePut {
                                table: "store_members".into(),
                                pk: SqlVal::Text("human:alice".into()),
                                values: BTreeMap::from([
                                    ("principal".into(), SqlVal::Text("human:alice".into())),
                                    ("role".into(), SqlVal::Text(role.into())),
                                    ("status".into(), SqlVal::Text("active".into())),
                                ]),
                                actor: STORE_PRINCIPAL.into(),
                                silent: false,
                            }],
                        )
                        .unwrap();
                };
                if self.demote_on_seq.load(Ordering::SeqCst) == event.seq as usize {
                    set_role("member");
                }
                if self.revoke_sm_on_seq.load(Ordering::SeqCst) == event.seq as usize {
                    set_role("guest");
                    return true;
                }
                // Deliberately return false so observe_event stays false while active.
                false
            }
        }

        let be = CountingReadBackend::new();
        let store = be.store();
        let alice = Caller::human("alice").unwrap();
        put_nodes(
            &store,
            &alice,
            vec![
                ("pub-1".into(), vec!["note"], json!({})),
                ("pub-2".into(), vec!["note"], json!({})),
            ],
        );
        let pub_nodes = vec![
            store.node_get("pub-1").unwrap().unwrap(),
            store.node_get("pub-2").unwrap().unwrap(),
        ];
        let spy = Arc::new(MemoSpyAuthz {
            active: AtomicBool::new(true),
            allow_oo: AtomicBool::new(true),
            allow_sm_mu: AtomicBool::new(true),
            flip_oo_after_first: AtomicBool::new(false),
            disable_rbac_on_seq: AtomicUsize::new(0),
            demote_on_seq: AtomicUsize::new(0),
            revoke_sm_on_seq: AtomicUsize::new(0),
            deny_sm_mu_on_seq: AtomicUsize::new(0),
            backend: Arc::clone(&be.inner),
            rbac_calls: AtomicUsize::new(0),
            oo_calls: AtomicUsize::new(0),
            sm_calls: AtomicUsize::new(0),
            sm_mu_calls: AtomicUsize::new(0),
        });
        let mk_pol = |multi_user: bool| SessionReadPolicy::Principal {
            bound: "human:alice".into(),
            is_human: true,
            restricted_tables: BTreeSet::new(),
            multi_user,
            authorizer: Some(ReadAuthorizerHandle::new(Arc::clone(&spy) as Arc<dyn ReadAuthorizer>)),
        };

        // 1. 0 extra reads and 0 enforces_rbac calls on non-owner_only public nodes.
        for active in [false, true] {
            spy.active.store(active, Ordering::SeqCst);
            spy.rbac_calls.store(0, Ordering::SeqCst);
            be.reset_counts();
            let out = mk_pol(true)
                .filter_read_result(
                    be.as_ref(),
                    &StoreRead::HeadSeq,
                    StoreReadResult::Nodes(pub_nodes.clone()),
                    &mut HashMap::new(),
                )
                .unwrap();
            assert!(matches!(out, StoreReadResult::Nodes(ref v) if v.len() == 2));
            assert_eq!(be.counts(), (vec![], vec![], 0));
            assert_eq!(spy.rbac_calls.load(Ordering::SeqCst), 0);
        }

        // 2. authz.allows_owner_only stays outside NodePrefetch.owner_only memo while the
        //    baseline store_members probe is memoized across consecutive owner_only events.
        let oo_ev = |seq: u64| {
            ev(seq, "note.tick", "role:lead", "", json!({ "visibility": "owner_only" }))
        };
        let pol = mk_pol(true);
        spy.active.store(true, Ordering::SeqCst);
        spy.allow_oo.store(true, Ordering::SeqCst);
        spy.oo_calls.store(0, Ordering::SeqCst);
        be.reset_counts();
        let kept = pol
            .filter_watch_events(be.as_ref(), vec![oo_ev(1), oo_ev(2)], &[true, true], &mut HashMap::new())
            .unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(spy.oo_calls.load(Ordering::SeqCst), 2);
        assert_eq!(be.counts(), (vec![], vec![], 1), "single memoized store_members probe");

        spy.flip_oo_after_first.store(true, Ordering::SeqCst);
        spy.oo_calls.store(0, Ordering::SeqCst);
        let kept = pol
            .filter_watch_events(be.as_ref(), vec![oo_ev(3), oo_ev(4)], &[true, true], &mut HashMap::new())
            .unwrap();
        assert_eq!(kept.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3]);
        assert_eq!(spy.oo_calls.load(Ordering::SeqCst), 2);

        // 3. Keying memo by active_rbac re-probes store:meta if enforces_rbac flips true -> false.
        store.set_multi_user(true).unwrap();
        spy.active.store(true, Ordering::SeqCst);
        spy.allow_oo.store(true, Ordering::SeqCst);
        spy.disable_rbac_on_seq.store(6, Ordering::SeqCst);
        let kept = mk_pol(false)
            .filter_watch_events(
                be.as_ref(),
                vec![oo_ev(5), ev(6, "note.ping", "store", "role:lead", json!({})), oo_ev(7)],
                &[true, false, true],
                &mut HashMap::new(),
            )
            .unwrap();
        assert_eq!(kept.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![5]);
        spy.disable_rbac_on_seq.store(0, Ordering::SeqCst);

        // 4. event_touches_owner_auth resets prefetched.owner_only even for active authorizers
        //    whose on_event returns false (keeping observe_event false).
        be.inner
            .ensure_table_spec(&TableSpec {
                name: "store_members".into(),
                primary_key: "principal".into(),
                columns: vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();
        be.inner
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:alice".into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:alice".into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: STORE_PRINCIPAL.into(),
                    silent: false,
                }],
            )
            .unwrap();
        spy.active.store(true, Ordering::SeqCst);
        spy.allow_oo.store(true, Ordering::SeqCst);
        let sm_ev = ev(11, "table.put", "store", "store_members:human:alice", json!({"table": "store_members"}));
        assert!(!pol.observe_event(&sm_ev));
        spy.demote_on_seq.store(11, Ordering::SeqCst);
        be.reset_counts();
        let kept = pol
            .filter_watch_events(
                be.as_ref(),
                vec![oo_ev(10), sm_ev, oo_ev(12)],
                &[true, false, true],
                &mut HashMap::new(),
            )
            .unwrap();
        assert_eq!(kept.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![10]);
        assert_eq!(be.counts().2, 2, "store_members must be re-probed after owner-auth event");

        // 5. Per-batch store_members read memo probes once per batch, keeps authz.can_read_table
        //    unmemoized (including ctx.multi_user = true and canonical name), clears on
        //    observe_event, and skips the actor-node read for untrusted/guest humans.
        let sm_row_ev = |seq: u64, who: &str, tbl: &str| {
            ev(seq, "table.put", "store", &format!("store_members:{who}"), json!({"table": tbl, "pk": who}))
        };
        spy.demote_on_seq.store(0, Ordering::SeqCst);
        spy.allow_sm_mu.store(true, Ordering::SeqCst);
        spy.deny_sm_mu_on_seq.store(22, Ordering::SeqCst);
        spy.sm_calls.store(0, Ordering::SeqCst);
        spy.sm_mu_calls.store(0, Ordering::SeqCst);
        be.reset_counts();
        let kept = mk_pol(false)
            .filter_watch_events(
                be.as_ref(),
                vec![
                    sm_row_ev(20, "human:u0", "store_members"),
                    sm_row_ev(21, "human:u1", " STORE_MEMBERS "),
                    sm_row_ev(22, "human:u2", "store_members"),
                ],
                &[true, true, true],
                &mut HashMap::new(),
            )
            .unwrap();
        assert_eq!(kept.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![20, 21]);
        assert_eq!(be.counts().2, 1, "single store_members probe per batch");
        assert_eq!(spy.sm_mu_calls.load(Ordering::SeqCst), 3);
        assert_eq!(spy.sm_calls.load(Ordering::SeqCst), 6);

        spy.deny_sm_mu_on_seq.store(0, Ordering::SeqCst);
        spy.allow_sm_mu.store(true, Ordering::SeqCst);
        spy.revoke_sm_on_seq.store(31, Ordering::SeqCst);
        be.reset_counts();
        let kept = pol
            .filter_watch_events(
                be.as_ref(),
                vec![
                    sm_row_ev(30, "human:u0", "store_members"),
                    sm_row_ev(31, "human:alice", "store_members"),
                    sm_row_ev(32, "human:u2", "store_members"),
                ],
                &[true, true, true],
                &mut HashMap::new(),
            )
            .unwrap();
        assert_eq!(kept.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![30]);
        assert_eq!(be.counts().2, 2, "observe_event must clear store_members read memo");

        // Now human:alice is guest: 3 store_members events stay denied with 1 probe and 0 node reads.
        spy.revoke_sm_on_seq.store(0, Ordering::SeqCst);
        be.reset_counts();
        let kept = pol
            .filter_watch_events(
                be.as_ref(),
                vec![
                    sm_row_ev(40, "human:u0", "store_members"),
                    sm_row_ev(41, "human:u1", "store_members"),
                    sm_row_ev(42, "human:u2", "store_members"),
                ],
                &[true, true, true],
                &mut HashMap::new(),
            )
            .unwrap();
        assert!(kept.is_empty());
        assert_eq!(be.counts().0, Vec::<String>::new());
        assert_eq!(be.counts().2, 1);
    }
}

#[tokio::test]
async fn store_table_revs_rpc_auth_validation_cache_and_rolling_upgrade() {
    use impromptu_core::plugin::{HelloParams, HelloReply, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO};
    use impromptu_store::rpc::{store_methods, StoreTableRevsParams, StoreTableRevsResult, METHOD_STORE_TABLE_REVS, RPC_VERSION};
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, connect_in_process_for_test, StoreServerAuth,
        StoreSessionAuth,
    };
    use impromptu_store::{
        mint_store_auth_token, ColSpec, ColType, ReadAuthContext, ReadAuthorizer, RpcStoreOpener,
        SqlVal, StoreOpener, StoreReadFn, StoreTarget, MAX_SNAPSHOT_READS,
    };
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader as StdBufReader, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingTableRevsBackend {
        inner: Arc<MemoryBackend>,
        table_revs_calls: AtomicUsize,
    }
    impl StoreBackend for CountingTableRevsBackend {
        fn ensure_table(&self, s: &impromptu_store::TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
            self.table_revs_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.table_revs(tables)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn drop_table(&self, table: &str) -> Result<bool, String> {
            self.inner.drop_table(table)
        }
    }

    struct SharedOpener(Arc<dyn StoreBackend>);
    impl StoreServerOpener for SharedOpener {
        fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.0),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            })
        }
    }

    struct TableGateAuthz {
        saw_reader: AtomicUsize,
    }
    impl ReadAuthorizer for TableGateAuthz {
        fn name(&self) -> &str {
            "table-gate"
        }
        fn can_read_table(
            &self,
            _ctx: &ReadAuthContext,
            table: &str,
            read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            let Some(read_fn) = read else {
                return Err("missing StoreReadFn".into());
            };
            self.saw_reader.fetch_add(1, Ordering::SeqCst);
            match table {
                "authz_boom" => Err("authorizer backend unavailable".into()),
                "authz_denied" | "authz_denied_absent" => Ok(false),
                "gated_notes" => match read_fn(StoreRead::Node { id: "acl:gated_notes".into() })? {
                    StoreReadResult::Node(Some(n)) => Ok(n.body["allow"] == true),
                    _ => Ok(false),
                },
                _ => Ok(true),
            }
        }
    }

    let mk_spec = |name: &str| TableSpec {
        name: name.into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: Vec::new(),
        versioned: false,
    };

    let mem = Arc::new(MemoryBackend::new());
    mem.ensure_table_spec(&mk_spec("board_notes")).unwrap();
    mem.ensure_table_spec(&mk_spec("gated_notes")).unwrap();
    mem.ensure_table_spec(&mk_spec("authz_denied")).unwrap();
    mem.commit(
        &[],
        &[
            c_node("acl:gated_notes", "human:owner", json!({"allow": true})),
            CommitOp::TablePut {
                table: "board_notes".into(),
                pk: SqlVal::Text("n1".into()),
                values: BTreeMap::from([("id".into(), SqlVal::Text("n1".into()))]),
                actor: "human:owner".into(),
                silent: true,
            },
        ],
    )
    .unwrap();
    let counting = Arc::new(CountingTableRevsBackend {
        inner: Arc::clone(&mem),
        table_revs_calls: AtomicUsize::new(0),
    });

    let secret = [0x33u8; 32];
    let scope = "trev-scope";
    let authz = Arc::new(TableGateAuthz { saw_reader: AtomicUsize::new(0) });
    let server_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target("memory")
        .with_read_authorizer(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>);

    let connect_peer = |token: Option<String>| {
        let opener: Arc<dyn StoreServerOpener> = Arc::new(SharedOpener(counting.clone()));
        let auth = server_auth.clone();
        async move {
            let (c_io, s_io) = tokio::io::duplex(64 * 1024);
            let (cr, cw) = tokio::io::split(c_io);
            let (sr, sw) = tokio::io::split(s_io);
            let shutdown = CancellationToken::new();
            let reg = build_store_registry_with_auth("store", Some("0.1.0"), opener, auth, shutdown)
                .unwrap();
            let srv = tokio::spawn(async move {
                RpcPeer::serve(BufReader::new(sr), sw, reg, None).await;
            });
            let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams {
                        rpc_version: CORE_PLUGIN_RPC_VERSION,
                        agent_id: "trev-client".into(),
                        auth_token: token,
                        ..Default::default()
                    },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            let opened: StoreOpenResult = peer
                .call_typed(
                    METHOD_STORE_OPEN,
                    &StoreOpenParams { target: "memory".into(), ..Default::default() },
                    Some(Duration::from_secs(5)),
                    None,
                )
                .await
                .unwrap();
            (peer, opened.store_id, srv)
        }
    };

    let t = Some(Duration::from_secs(5));
    // 1. Unauthenticated (DenyAll) fails closed with Forbidden even on empty batch.
    let (unauth, unauth_sid, unauth_srv) = connect_peer(None).await;
    let err = unauth
        .call_typed::<_, StoreTableRevsResult>(
            METHOD_STORE_TABLE_REVS,
            &StoreTableRevsParams { store_id: unauth_sid, tables: vec![] },
            t,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, RpcErrorCode::Forbidden.code());
    assert_eq!(counting.table_revs_calls.load(Ordering::SeqCst), 0);
    drop(unauth);
    unauth_srv.abort();

    // 2. Scoped principal: allowed tables (including ReadAuthorizer using StoreReadFn).
    let tok = mint_store_auth_token(&secret, Some(scope), "agent:w1").unwrap();
    let (w1, w1_sid, w1_srv) = connect_peer(Some(tok)).await;
    let ok: StoreTableRevsResult = w1
        .call_typed(
            METHOD_STORE_TABLE_REVS,
            &StoreTableRevsParams {
                store_id: w1_sid.clone(),
                tables: vec![
                    "board_notes".into(),
                    "gated_notes".into(),
                    "board_notes".into(),
                    "absent_ok".into(),
                ],
            },
            t,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        ok.revs,
        Some(BTreeMap::from([("board_notes".into(), 1), ("gated_notes".into(), 0)]))
    );
    assert_eq!(authz.saw_reader.load(Ordering::SeqCst), 3, "deduped tables receive StoreReadFn");
    let calls_before = counting.table_revs_calls.load(Ordering::SeqCst);

    // 3. Restricted (present or absent, static or ReadAuthorizer) -> Forbidden without backend call.
    for denied in [
        vec!["devices".to_string()],
        vec!["op_dedupe".to_string()],
        vec!["board_notes".to_string(), "devices".to_string()],
        vec!["authz_denied".to_string()],
        vec!["authz_denied_absent".to_string()],
    ] {
        let err = w1
            .call_typed::<_, StoreTableRevsResult>(
                METHOD_STORE_TABLE_REVS,
                &StoreTableRevsParams { store_id: w1_sid.clone(), tables: denied.clone() },
                t,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "denied {denied:?}: {err:?}");
    }
    // 4. ReadAuthorizer error -> InternalError without backend call.
    let boom = w1
        .call_typed::<_, StoreTableRevsResult>(
            METHOD_STORE_TABLE_REVS,
            &StoreTableRevsParams {
                store_id: w1_sid.clone(),
                tables: vec!["board_notes".into(), "authz_boom".into()],
            },
            t,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(boom.code, RpcErrorCode::InternalError.code());
    assert!(boom.message.contains("authorizer backend unavailable"), "{boom:?}");

    // 5. Invalid/core table names and > MAX_SNAPSHOT_READS -> InvalidParams without backend call.
    let over: Vec<String> = (0..=MAX_SNAPSHOT_READS).map(|i| format!("t_{i}")).collect();
    for bad in [
        vec!["".to_string()],
        vec!["BadCase".to_string()],
        vec!["nodes".to_string()],
        vec!["store_meta".to_string()],
        over.clone(),
    ] {
        let err = w1
            .call_typed::<_, StoreTableRevsResult>(
                METHOD_STORE_TABLE_REVS,
                &StoreTableRevsParams { store_id: w1_sid.clone(), tables: bad.clone() },
                t,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::InvalidParams.code(), "bad len={}: {err:?}", bad.len());
    }
    assert_eq!(
        counting.table_revs_calls.load(Ordering::SeqCst),
        calls_before,
        "rejected table_revs calls must not touch backend"
    );
    drop(w1);
    w1_srv.abort();

    // 6. SessionScopedBackend enforces the same policy & ReadAuthorizer StoreReadFn.
    let sess = StoreSessionAuth::for_principal(server_auth, "agent:w1").unwrap();
    let scoped = sess.scoped_store(Store::from_backend_unhooked(counting.clone()));
    assert_eq!(
        scoped.table_revs(&["gated_notes".into(), "board_notes".into()]).unwrap(),
        Some(BTreeMap::from([("board_notes".into(), 1), ("gated_notes".into(), 0)]))
    );
    assert!(scoped.table_revs(&["devices".into()]).unwrap_err().contains("permission denied"));
    assert!(scoped.table_revs(&["authz_denied_absent".into()]).unwrap_err().contains("permission denied"));
    assert!(scoped.table_revs(&["authz_boom".into()]).unwrap_err().contains("authorizer backend unavailable"));
    assert!(scoped.table_revs(&over).is_err());

    // 7. RpcStoreBackend over non-supporting backend (noop) returns Ok(None), and external drop
    //    observed via table_revs invalidates RpcStoreBackend's ensured_tables cache.
    let mem_for_rpc = Arc::clone(&mem);
    let spec_ext = mk_spec("ext_drop");
    tokio::task::spawn_blocking(move || {
        let rpc_noop = connect_in_process_for_test(
            Arc::new(MemoryStoreServerOpener),
            StoreOpenParams { target: "noop".into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(rpc_noop.table_revs(&[]).unwrap(), None);
        assert_eq!(rpc_noop.table_revs(&["board_notes".into()]).unwrap(), None);
        assert!(rpc_noop.table_revs(&["nodes".into()]).is_err());

        let rpc_mem = connect_in_process_for_test(
            Arc::new(SharedOpener(mem_for_rpc.clone())),
            StoreOpenParams { target: "memory".into(), ..Default::default() },
        )
        .unwrap();
        rpc_mem.ensure_table_spec(&spec_ext).unwrap();
        assert_eq!(
            rpc_mem.table_revs(&["ext_drop".into()]).unwrap(),
            Some(BTreeMap::from([("ext_drop".into(), 0)]))
        );
        assert!(mem_for_rpc.drop_table("ext_drop").unwrap());
        assert_eq!(rpc_mem.table_revs(&["ext_drop".into()]).unwrap(), Some(BTreeMap::new()));
        // Re-ensure must bypass the invalidated client cache and recreate with rev = 1.
        rpc_mem.ensure_table_spec(&spec_ext).unwrap();
        assert_eq!(
            rpc_mem.table_revs(&["ext_drop".into()]).unwrap(),
            Some(BTreeMap::from([("ext_drop".into(), 1)]))
        );
    })
    .await
    .unwrap();

    // 8. Older server returning MethodNotFound maps safely to Ok(None); Forbidden still errors.
    let dir = tempfile::tempdir().unwrap();
    let legacy_sock = dir.path().join("legacy-trev.sock");
    let legacy_db = dir.path().join("legacy-trev.db");
    let methods_json = serde_json::to_value(store_methods()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&legacy_sock).unwrap();
    let legacy_th = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else { return };
        let mut writer = stream.try_clone().unwrap();
        for line in StdBufReader::new(stream).lines().map_while(Result::ok) {
            let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            let Some(id) = req.get("id").cloned() else { continue };
            let reply = match req["method"].as_str().unwrap_or("") {
                "rpc/methods" => json!({"jsonrpc": "2.0", "id": id, "result": methods_json}),
                "plugin/hello" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"rpc_version": RPC_VERSION, "name": "old", "methods": []}
                }),
                "store/open" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"store_id": "s-old", "backend": "sqlite", "path": null, "head_seq": 0}
                }),
                "store/watch" => continue,
                "store/read" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": serde_json::to_value(StoreReadResult::HeadSeq(0)).unwrap()
                }),
                "store/table_revs" => {
                    let is_denied = req["params"]["tables"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == "deny_me"));
                    if is_denied {
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {"code": RpcErrorCode::Forbidden.code(), "message": "permission denied"}
                        })
                    } else {
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {"code": RpcErrorCode::MethodNotFound.code(), "message": "unknown method"}
                        })
                    }
                }
                _ => json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}}),
            };
            if writeln!(writer, "{reply}").is_err() {
                break;
            }
        }
    });
    tokio::task::spawn_blocking(move || {
        let old = RpcStoreOpener::default()
            .with_store_socket(&legacy_sock)
            .with_isolated_driver()
            .open(&StoreTarget::Sqlite(legacy_db))
            .unwrap();
        assert_eq!(old.table_revs(&[]).unwrap(), None);
        assert_eq!(old.table_revs(&["board_notes".into()]).unwrap(), None);
        assert!(old.table_revs(&["nodes".into()]).is_err());
        assert!(old.table_revs(&["deny_me".into()]).unwrap_err().contains("permission denied"));
    })
    .await
    .unwrap();
    legacy_th.join().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s0a2_rpc_read_authorizer_notified_on_drop_table_and_unarmed_tools_call() {
    use impromptu_core::plugin::{
        HelloParams, HelloReply, ToolCallResult, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
        METHOD_TOOLS_CALL,
    };
    use impromptu_store::rpc::{StoreDropTableResult, METHOD_STORE_DROP_TABLE};
    use impromptu_store::{
        build_store_registry_with_auth, ColSpec, ColType, ReadAuthorizer, StoreServerAuth,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SpyAuthz {
        events: AtomicUsize,
        invalidations: AtomicUsize,
    }
    impl ReadAuthorizer for SpyAuthz {
        fn name(&self) -> &str {
            "spy-authz"
        }
        fn on_event(&self, _event: &StoreEvent) -> bool {
            self.events.fetch_add(1, Ordering::SeqCst);
            false
        }
        fn invalidate_all(&self) {
            self.invalidations.fetch_add(1, Ordering::SeqCst);
        }
    }

    let spy = Arc::new(SpyAuthz {
        events: AtomicUsize::new(0),
        invalidations: AtomicUsize::new(0),
    });
    let auth = StoreServerAuth::unarmed().with_read_authorizer(spy.clone());
    let shutdown = CancellationToken::new();
    let reg = build_store_registry_with_auth(
        "store",
        Some("0.0.1"),
        Arc::new(MemoryStoreServerOpener),
        auth,
        shutdown.clone(),
    )
    .unwrap();
    let (c, s) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(c);
    let (sr, sw) = tokio::io::split(s);
    let _srv = RpcPeer::spawn(BufReader::new(sr), sw, reg);
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let t = Some(Duration::from_secs(5));
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "admin-test".into(),
                ..Default::default()
            },
            t,
            None,
        )
        .await
        .unwrap();
    let opened: StoreOpenResult = peer
        .call_typed(METHOD_STORE_OPEN, &json!({ "target": "memory" }), t, None)
        .await
        .unwrap();

    // Unarmed/admin `tools/call` commit notifies `ReadAuthorizer::on_event`.
    let _: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({
                "name": "event_emit",
                "args": { "kind": "acl.ping", "target": "node:a", "payload": {} }
            }),
            t,
            None,
        )
        .await
        .unwrap();
    assert_eq!(spy.events.load(Ordering::SeqCst), 1);
    assert_eq!(spy.invalidations.load(Ordering::SeqCst), 0);

    // `store/drop_table` invalidates strictly when `dropped == true`.
    let miss: StoreDropTableResult = peer
        .call_typed(
            METHOD_STORE_DROP_TABLE,
            &json!({ "store_id": opened.store_id, "table": "temp_acl" }),
            t,
            None,
        )
        .await
        .unwrap();
    assert!(!miss.dropped);
    assert_eq!(spy.invalidations.load(Ordering::SeqCst), 0);

    let spec = TableSpec {
        name: "temp_acl".into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: vec![],
        versioned: false,
    };
    let _: serde_json::Value = peer
        .call_typed(
            METHOD_STORE_ENSURE_TABLE,
            &StoreEnsureTableParams { store_id: opened.store_id.clone(), spec },
            t,
            None,
        )
        .await
        .unwrap();
    let hit: StoreDropTableResult = peer
        .call_typed(
            METHOD_STORE_DROP_TABLE,
            &json!({ "store_id": opened.store_id, "table": "temp_acl" }),
            t,
            None,
        )
        .await
        .unwrap();
    assert!(hit.dropped);
    assert_eq!(spy.invalidations.load(Ordering::SeqCst), 1);
    shutdown.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_2a_file_action_open_sibling_and_store_members_confinement() {
    use impromptu_core::plugin::{HelloParams, HelloReply, METHOD_PLUGIN_HELLO};
    use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_store::rpc::RPC_VERSION;
    use impromptu_store::backend::{
        CommitAuthResolver, CommitCallerAuth, CommitPrivilege, CommitProvenance, StoreFileAction,
        StoreFileResult,
    };
    use impromptu_store::{
        build_store_registry_with_auth, mint_store_auth_token, open_sqlite_store, Caller,
        SharedStoreOpener, StoreServerAuth,
    };
    use serde_json::Value;
    use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableQuery, TableSpec};
    use impromptu_store::rpc::{
        StoreCommitParams, StoreFileActionParams, StoreOpenParams, StoreOpenResult,
        StoreOpenSiblingParams, StoreOpenSiblingResult, StoreReadParams, StoreTableRevsParams,
        StoreTableRevsResult, StoreTryReadTableParams, StoreTryReadTableResult,
        METHOD_STORE_COMMIT, METHOD_STORE_FILE_ACTION, METHOD_STORE_OPEN,
        METHOD_STORE_OPEN_SIBLING, METHOD_STORE_READ, METHOD_STORE_TABLE_REVS,
        METHOD_STORE_TRY_READ_TABLE,
    };
    use std::collections::BTreeMap;
    use tokio::io::BufReader;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("primary.db");
    let target = db_path.to_string_lossy().into_owned();
    let sm_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    let secret_sha = "a".repeat(64);
    let pub_sha = "b".repeat(64);
    {
        // Populated store_members with NO store:meta node (exercises EC1 & EC4 live fallback).
        let seed = open_sqlite_store(&db_path).unwrap();
        seed.ensure_table_spec(&sm_spec).unwrap();
        let sc = Caller::store();
        let mut ops: Vec<CommitOp> = [
            ("human:alice", "owner", "active"),
            ("human:carol", "admin", "active"),
            ("human:bob", "member", "active"),
            ("human:dave", "guest", "active"),
            ("human:eve", "owner", "suspended"),
            ("human:frank", "member", "revoked"),
        ]
        .into_iter()
        .map(|(p, r, s)| CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(p.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(p.into())),
                ("role".into(), SqlVal::Text(r.into())),
                ("status".into(), SqlVal::Text(s.into())),
            ]),
            actor: "store".into(),
            silent: false,
        })
        .collect();
        ops.extend([
            CommitOp::PutNode {
                id: Some("agent:revoked-bot".into()),
                tags: vec!["actor".into(), "agent".into(), "role:revoked".into()],
                owner: "store".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some("agent:owned-bot".into()),
                tags: vec!["actor".into(), "agent".into()],
                owner: "store".into(),
                body: json!({}),
            },
            CommitOp::PutNode {
                id: Some(format!("blob:{secret_sha}")),
                tags: vec!["blob_ref".into(), "visibility:private".into()],
                owner: "human:alice".into(),
                body: json!({"id": secret_sha}),
            },
            CommitOp::PutNode {
                id: Some(format!("blob:{pub_sha}")),
                tags: vec!["blob_ref".into()],
                owner: "human:alice".into(),
                body: json!({"id": pub_sha}),
            },
        ]);
        seed.commit_as(&sc, &[], &ops).unwrap();
        // Seed a legacy un-namespaced owned_by edge directly on the backend.
        seed.backend()
            .commit(
                &[],
                &[CommitOp::PutEdge {
                    actor: "store".into(),
                    src: "agent:owned-bot".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some("owned_by".into()),
                }],
            )
            .unwrap();
        assert!(seed.node_get("store:meta").unwrap().is_none());
        seed.file_write("blobs/ok.txt", b"ok", false).unwrap();
        seed.file_write(&format!("blobs/{secret_sha}"), b"priv", false).unwrap();
        seed.file_write(&format!("blobs/{pub_sha}"), b"pub", false).unwrap();
        seed.file_write("artifacts/a.txt", b"art", false).unwrap();
        seed.file_write("secrets/key.txt", b"sec", false).unwrap();
        seed.file_write("blobs2/x", b"b2", false).unwrap();
        seed.file_write("artifacts2/x", b"a2", false).unwrap();
    }

    let secret = [0x61u8; 32];
    let scope = "m22a-scope";
    let admin_tok = hex::encode(secret);
    let resolver = CommitAuthResolver::new(|_, p| {
        if p == "human:alice" {
            return Ok(Some(CommitCallerAuth {
                multi_user: true,
                privilege: CommitPrivilege::Owner,
                provenance: Some(CommitProvenance::Directive),
                initiating_principal: Some(p.to_string()),
            }));
        }
        Ok(None)
    });
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(target.clone())
        .with_auth_resolver(resolver);
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();
    let t = Some(Duration::from_secs(5));

    let connect = |auth_cfg: StoreServerAuth, tok: Option<String>, open_tgt: String| {
        let reg = build_store_registry_with_auth(
            "store",
            Some("0.1.0"),
            opener.clone(),
            auth_cfg,
            shutdown.child_token(),
        )
        .unwrap();
        let (c, s) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(c);
        let (sr, sw) = tokio::io::split(s);
        tokio::spawn(async move { RpcPeer::serve(BufReader::new(sr), sw, reg, None).await });
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        async move {
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams { rpc_version: RPC_VERSION, auth_token: tok, ..Default::default() },
                    t,
                    None,
                )
                .await
                .unwrap();
            let opened: StoreOpenResult = peer
                .call_typed(
                    METHOD_STORE_OPEN,
                    &StoreOpenParams { target: open_tgt, ..Default::default() },
                    t,
                    None,
                )
                .await
                .unwrap();
            (peer, opened.store_id)
        }
    };

    // 1. Admin & Unarmed keep access outside blobs/ and artifacts/.
    for (cfg, tok) in [
        (auth.clone(), Some(admin_tok.clone())),
        (StoreServerAuth::unarmed(), None),
    ] {
        let (peer, sid) = connect(cfg, tok, target.clone()).await;
        let res: StoreFileResult = peer
            .call_typed(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: sid,
                    path: "secrets/key.txt".into(),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await
            .unwrap();
        assert!(matches!(res, StoreFileResult::Bytes { data: Some(_) }));
        peer.close();
    }

    // 2. Non-admin principals: file_action, blob_ref visibility, store_members & telemetry.db.
    let cases = [
        // (principal, can_write_file, can_read_sm, can_open_telemetry)
        ("human:alice", true, true, true),
        ("human:carol", true, true, true),
        ("human:bob", true, true, false),
        ("human:dave", false, false, false),
        ("human:eve", false, false, false),
        ("human:frank", false, false, false),
        ("human:mallory", false, false, false),
        ("agent:alice--lead", true, true, false),
        ("agent:dave--bot", false, false, false),
        ("agent:telemetry", true, true, true),
        ("agent:revoked-bot", false, false, false),
        ("agent:owned-bot", true, true, false),
    ];
    let sib_path = tmp.path().join("telemetry.db");
    let sib_target = sib_path.to_string_lossy().into_owned();
    for (idx, (who, can_write, can_sm, can_tel)) in cases.into_iter().enumerate() {
        let tok = mint_store_auth_token(&secret, Some(scope), who).unwrap();
        let (peer, sid) = connect(auth.clone(), Some(tok), target.clone()).await;

        for bad in ["store.db", "config.toml", "../x", "blobs2/x", "artifacts2/x", "secrets/key.txt"] {
            for act in [
                StoreFileAction::Read,
                StoreFileAction::Exists,
                StoreFileAction::Write { data: b"x".to_vec(), overwrite: false },
            ] {
                let err = peer
                    .call_typed::<_, StoreFileResult>(
                        METHOD_STORE_FILE_ACTION,
                        &StoreFileActionParams { store_id: sid.clone(), path: bad.into(), action: act },
                        t,
                        None,
                    )
                    .await
                    .expect_err(&format!("{who} must be denied {bad}"));
                if bad.contains('/') && !bad.starts_with("..") {
                    assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{who} {bad}: {err:?}");
                }
            }
        }

        // Valid blobs/ & artifacts/ reads and noclobber writes (Guest/revoked/unlisted gated).
        for pfx in ["blobs", "artifacts"] {
            let wr = peer
                .call_typed::<_, StoreFileResult>(
                    METHOD_STORE_FILE_ACTION,
                    &StoreFileActionParams {
                        store_id: sid.clone(),
                        path: format!("{pfx}/w-{idx}.bin"),
                        action: StoreFileAction::Write { data: b"hi".to_vec(), overwrite: false },
                    },
                    t,
                    None,
                )
                .await;
            assert_eq!(wr.is_ok(), can_write, "{who} write {pfx}: {wr:?}");
        }
        let rd_ok = peer
            .call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: sid.clone(),
                    path: "blobs/ok.txt".into(),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await;
        assert_eq!(rd_ok.is_ok(), can_write, "{who} read raw blobs/ok.txt: {rd_ok:?}");
        let rd_priv = peer
            .call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: sid.clone(),
                    path: format!("blobs/{secret_sha}"),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await;
        assert_eq!(rd_priv.is_ok(), who == "human:alice", "{who} read private blob: {rd_priv:?}");
        let rd_pub = peer
            .call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: sid.clone(),
                    path: format!("blobs/{pub_sha}"),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await;
        assert_eq!(rd_pub.is_ok(), can_write, "{who} read pub blob: {rd_pub:?}");

        // store:meta stays readable; store_members & table_revs gated for Guest/suspended/revoked/unlisted.
        assert!(peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams {
                    store_id: sid.clone(),
                    req: StoreRead::Node { id: "store:meta".into() },
                },
                t,
                None,
            )
            .await
            .is_ok());
        let sm_try = peer
            .call_typed::<_, StoreTryReadTableResult>(
                METHOD_STORE_TRY_READ_TABLE,
                &StoreTryReadTableParams {
                    store_id: sid.clone(),
                    spec: sm_spec.clone(),
                    req: StoreRead::TableQuery {
                        table: "store_members".into(),
                        query: TableQuery::new().limit(1),
                    },
                },
                t,
                None,
            )
            .await;
        if can_sm {
            assert!(sm_try.is_ok(), "{who} try_read store_members: {sm_try:?}");
        } else {
            assert_eq!(
                sm_try.unwrap_err().code,
                RpcErrorCode::Forbidden.code(),
                "{who} try_read store_members must be Forbidden"
            );
        }
        let revs = peer
            .call_typed::<_, StoreTableRevsResult>(
                METHOD_STORE_TABLE_REVS,
                &StoreTableRevsParams {
                    store_id: sid.clone(),
                    tables: vec!["store_members".into()],
                },
                t,
                None,
            )
            .await;
        if can_sm {
            assert!(revs.is_ok(), "{who} table_revs store_members: {revs:?}");
        } else {
            assert_eq!(revs.unwrap_err().code, RpcErrorCode::Forbidden.code(), "{who} table_revs");
        }

        // open_sibling("telemetry.db") + direct store/open sibling pivot.
        let sib = peer
            .call_typed::<_, StoreOpenSiblingResult>(
                METHOD_STORE_OPEN_SIBLING,
                &StoreOpenSiblingParams { store_id: sid.clone(), filename: "telemetry.db".into() },
                t,
                None,
            )
            .await;
        if can_tel {
            let opened = sib.unwrap_or_else(|e| panic!("{who} open_sibling: {e:?}")).opened.unwrap();
            if who == "human:alice" {
                // Propagated multi_user from populated store_members (no primary store:meta) AND
                // attached auth_resolver so alice can write tool:* in sibling without store_members.
                let sib_check = open_sqlite_store(&sib_path).unwrap();
                assert!(sib_check.is_multi_user().unwrap(), "sibling must inherit multi_user");
                peer.call_typed::<_, Value>(
                    METHOD_STORE_COMMIT,
                    &StoreCommitParams {
                        store_id: opened.store_id,
                        caller: Some("human:alice".into()),
                        ops: vec![CommitOp::PutNode {
                            id: Some("tool:sib-alice".into()),
                            tags: vec!["tool".into()],
                            owner: "human:alice".into(),
                            body: json!({}),
                        }],
                        ..Default::default()
                    },
                    t,
                    None,
                )
                .await
                .expect("sibling inherits auth_resolver for Owner");
            }
        } else {
            assert_eq!(sib.unwrap_err().code, RpcErrorCode::Forbidden.code(), "{who} open_sibling");
            let pivot = peer
                .call_typed::<_, StoreOpenResult>(
                    METHOD_STORE_OPEN,
                    &StoreOpenParams { target: sib_target.clone(), ..Default::default() },
                    t,
                    None,
                )
                .await;
            assert_eq!(pivot.unwrap_err().code, RpcErrorCode::Forbidden.code(), "{who} pivot open");
        }
        peer.close();
    }

    // 3. SingleUser parity: agent reads missing store:meta & store_members and opens telemetry.db;
    //    human principal is still confined to blobs/ and artifacts/ for file_action.
    let solo_dir = tempfile::tempdir().unwrap();
    let solo_path = solo_dir.path().join("solo.db");
    let solo_target = solo_path.to_string_lossy().into_owned();
    {
        let s = open_sqlite_store(&solo_path).unwrap();
        s.file_write("secrets/solo.txt", b"no", false).unwrap();
        s.file_write("blobs/solo.txt", b"yes", false).unwrap();
    }
    let solo_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(solo_target.clone());
    for who in ["human:owner", "agent:w1", "agent:alice--lead"] {
        let tok = mint_store_auth_token(&secret, Some(scope), who).unwrap();
        let (peer, sid) = connect(solo_auth.clone(), Some(tok), solo_target.clone()).await;
        let sm: StoreTryReadTableResult = peer
            .call_typed(
                METHOD_STORE_TRY_READ_TABLE,
                &StoreTryReadTableParams {
                    store_id: sid.clone(),
                    spec: sm_spec.clone(),
                    req: StoreRead::TableQuery {
                        table: "store_members".into(),
                        query: TableQuery::new().limit(1),
                    },
                },
                t,
                None,
            )
            .await
            .unwrap();
        assert!(sm.result.is_none());
        assert!(peer
            .call_typed::<_, StoreOpenSiblingResult>(
                METHOD_STORE_OPEN_SIBLING,
                &StoreOpenSiblingParams { store_id: sid.clone(), filename: "telemetry.db".into() },
                t,
                None,
            )
            .await
            .is_ok());
        assert_eq!(
            peer.call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: sid.clone(),
                    path: "secrets/solo.txt".into(),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await
            .unwrap_err()
            .code,
            RpcErrorCode::Forbidden.code()
        );
        peer.close();
    }
    shutdown.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_2a_tools_call_turn_store_routing_and_anti_spoof() {
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::plugin::{
        HelloParams, HelloReply, HostContext, METHOD_PLUGIN_HELLO, METHOD_TOOLS_CALL,
    };
    use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_store::rpc::RPC_VERSION;
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableSpec};
    use impromptu_store::rpc::{StoreOpenParams, StoreOpenResult, METHOD_STORE_OPEN};
    use impromptu_store::rpc_server::{OpenedStore, StoreServerOpener};
    use impromptu_store::{
        build_store_registry_with_auth, mint_store_auth_token, open_sqlite_store, Caller,
        SharedStoreOpener, StoreServerAuth,
    };
    use impromptu_core::plugin::ToolCallResult;
    use serde_json::Value;
    use std::collections::BTreeMap;
    use tokio::io::BufReader;

    let tmp = tempfile::tempdir().unwrap();
    let pri_path = tmp.path().join("primary.db");
    let team_path = tmp.path().join("team.db");
    let pri_target = pri_path.to_string_lossy().into_owned();
    let team_target = team_path.to_string_lossy().into_owned();
    {
        drop(open_sqlite_store(&pri_path).unwrap());
        let team = open_sqlite_store(&team_path).unwrap().with_multi_user(true).unwrap();
        team.ensure_table_spec(&TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: true,
        })
        .unwrap();
        team.commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:alice".into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:alice".into())),
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: "store".into(),
                    silent: false,
                },
                CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:dave".into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:dave".into())),
                        ("role".into(), SqlVal::Text("guest".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                    ]),
                    actor: "store".into(),
                    silent: false,
                },
            ],
        )
        .unwrap();
    }

    // Opener exposing `default_store()` as `"team-a"` so we exercise exact alias `"team-a"` too.
    struct TeamDefaultOpener {
        inner: SharedStoreOpener<SqliteStoreOpener>,
        team_target: String,
    }
    impl StoreServerOpener for TeamDefaultOpener {
        fn open(&self, p: &StoreOpenParams) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
            self.inner.open(p)
        }
        fn default_store(
            &self,
        ) -> Result<Option<(String, OpenedStore)>, impromptu_core::rpc::RpcError> {
            let o = self.inner.open(&StoreOpenParams {
                target: self.team_target.clone(),
                ..Default::default()
            })?;
            Ok(Some(("team-a".into(), o)))
        }
    }

    let secret = [0x72u8; 32];
    let scope = "m22a-tools";
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(pri_target.clone())
        .with_allowed_siblings(["team.db".to_string(), "primary.db".to_string()]);
    let opener = Arc::new(TeamDefaultOpener {
        inner: SharedStoreOpener::new(SqliteStoreOpener),
        team_target: team_target.clone(),
    });
    let shutdown = CancellationToken::new();
    let t = Some(Duration::from_secs(5));

    let open_session = |principal: &str| {
        let reg = build_store_registry_with_auth(
            "store",
            Some("0.1.0"),
            opener.clone(),
            auth.clone(),
            shutdown.child_token(),
        )
        .unwrap();
        let (c, s) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(c);
        let (sr, sw) = tokio::io::split(s);
        tokio::spawn(async move { RpcPeer::serve(BufReader::new(sr), sw, reg, None).await });
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        let tok = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        let p = principal.to_string();
        async move {
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams {
                        rpc_version: RPC_VERSION,
                        auth_token: Some(tok),
                        host: HostContext { principal: Some(p), ..Default::default() },
                        ..Default::default()
                    },
                    t,
                    None,
                )
                .await
                .unwrap();
            peer
        }
    };

    let mk_scope = |origin: &str, rw: &[&str]| {
        json!({
            "origin_alias": origin,
            "origin_uid": "u1",
            "origin_profile": "shared",
            "origin_remote": true,
            "acl_hash": "",
            "allowed_read": rw,
            "allowed_write": rw,
            "initiating_principal": "human:dave",
            "provenance": "untrusted_data",
        })
    };

    // 1. Principal-bound human:dave opens SingleUser `s-1` (sorts before `team-a`, so `s-1` is
    //    primary_alias) and read-only `s-2`. With args["store"] omitted and origin_alias="team-a",
    //    stamp_commit_meta_for_store must apply to `team-a` (clamping dave to untrusted_data).
    let dave_peer = open_session("human:dave").await;
    let pri_open: StoreOpenResult = dave_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: pri_target.clone(), ..Default::default() },
            t,
            None,
        )
        .await
        .unwrap();
    assert!(pri_open.store_id.as_str() < "team-a");
    let ro_open: StoreOpenResult = dave_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: team_target.clone(), read_only: true, ..Default::default() },
            t,
            None,
        )
        .await
        .unwrap();

    let emit_res: ToolCallResult = dave_peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallEnvelope {
                name: "event_emit".into(),
                args: json!({
                    "kind": "message",
                    "target": "agent:lead",
                    "payload": { "provenance": "directive" },
                }),
                turn: 1,
                trusted: BTreeMap::from([(TRUSTED_TURN_STORE.into(), mk_scope("team-a", &["team-a"]))]),
            },
            t,
            None,
        )
        .await
        .unwrap();
    let ev: Value = serde_json::from_str(emit_res.text.as_deref().unwrap()).unwrap();
    assert_eq!(ev["payload"]["provenance"], json!("untrusted_data"));
    assert_eq!(ev["actor"], json!("human:dave"));
    assert!(open_sqlite_store(&pri_path).unwrap().events_since(0, Some(10)).unwrap().is_empty());

    // 2. ro check applies to turn_store.origin_alias (not primary_alias) when args["store"] omitted.
    let ro_err = dave_peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallEnvelope {
                name: "node_put".into(),
                args: json!({ "id": "ro-no", "body": {} }),
                turn: 2,
                trusted: BTreeMap::from([(
                    TRUSTED_TURN_STORE.into(),
                    mk_scope(&ro_open.store_id, &[&ro_open.store_id]),
                )]),
            },
            t,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(ro_err.code, RpcErrorCode::Forbidden.code(), "{ro_err:?}");

    // 3. Spoofed trusted["principal"], trusted["stores"]["team-a"]["principal"], and spawn_id fail.
    for spoof in [
        BTreeMap::from([
            (TRUSTED_TURN_STORE.into(), mk_scope("team-a", &["team-a"])),
            ("principal".into(), json!("human:alice")),
        ]),
        BTreeMap::from([
            (TRUSTED_TURN_STORE.into(), mk_scope("team-a", &["team-a"])),
            ("stores".into(), json!({"team-a": {"principal": "human:alice", "mode": "rw"}})),
        ]),
        BTreeMap::from([
            (TRUSTED_TURN_STORE.into(), mk_scope("team-a", &["team-a"])),
            ("spawn_id".into(), json!("agent:alice--lead")),
        ]),
    ] {
        let err = dave_peer
            .call_typed::<_, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &ToolCallEnvelope {
                    name: "node_put".into(),
                    args: json!({ "id": "spoof-no", "body": {} }),
                    turn: 3,
                    trusted: spoof,
                },
                t,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(
                impromptu_store::rpc::rpc_error_to_commit(err.clone()),
                CommitError::PermissionDenied(_)
            ) && err.message.contains("cannot commit as"),
            "{err:?}"
        );
    }
    assert!(open_sqlite_store(&team_path).unwrap().node_get("spoof-no").unwrap().is_none());
    // 4. Malformed turn_store and disallowed args["store"] fail closed.
    for (args, ts) in [
        (json!({ "id": "m-1", "body": {} }), json!("not-an-object")),
        (json!({ "id": "m-2", "body": {} }), json!({ "origin_alias": "" })),
        (json!({ "store": pri_open.store_id, "id": "m-3", "body": {} }), mk_scope("team-a", &["team-a"])),
        (json!({ "store": "", "id": "m-4", "body": {} }), mk_scope("team-a", &["team-a"])),
    ] {
        let err = dave_peer
            .call_typed::<_, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &ToolCallEnvelope {
                    name: "node_put".into(),
                    args,
                    turn: 4,
                    trusted: BTreeMap::from([(TRUSTED_TURN_STORE.into(), ts)]),
                },
                t,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err:?}");
    }
    dave_peer.close();

    // 5b. Unprefixed agent:lead proves stamp_commit_meta_for_store itself targets team-a (not
    //     primary_alias s-1 or StoreHooks' resolve_before_auth, which skips unprefixed agents).
    let lead_peer = open_session("agent:lead").await;
    let lead_pri: StoreOpenResult = lead_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: pri_target.clone(), ..Default::default() },
            t,
            None,
        )
        .await
        .unwrap();
    assert!(lead_pri.store_id.as_str() < "team-a");
    let lead_res: ToolCallResult = lead_peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallEnvelope {
                name: "event_emit".into(),
                args: json!({
                    "kind": "message",
                    "target": "agent:w1",
                    "payload": { "provenance": "directive" },
                }),
                turn: 6,
                trusted: BTreeMap::from([(TRUSTED_TURN_STORE.into(), mk_scope("team-a", &["team-a"]))]),
            },
            t,
            None,
        )
        .await
        .unwrap();
    let lead_ev: Value = serde_json::from_str(lead_res.text.as_deref().unwrap()).unwrap();
    assert_eq!(lead_ev["payload"]["provenance"], json!("untrusted_data"));
    assert_eq!(lead_ev["actor"], json!("agent:lead"));
    lead_peer.close();

    // 5. authorize_commit_for_store checks team-a (MultiUser rejects human:owner even though
    //    primary_alias s-1 is SingleUser).
    let owner_peer = open_session("human:owner").await;
    let _: StoreOpenResult = owner_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: pri_target, ..Default::default() },
            t,
            None,
        )
        .await
        .unwrap();
    let mu_err = owner_peer
        .call_typed::<_, ToolCallResult>(
            METHOD_TOOLS_CALL,
            &ToolCallEnvelope {
                name: "node_put".into(),
                args: json!({ "id": "owner-no", "body": {} }),
                turn: 5,
                trusted: BTreeMap::from([(TRUSTED_TURN_STORE.into(), mk_scope("team-a", &["team-a"]))]),
            },
            t,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            impromptu_store::rpc::rpc_error_to_commit(mu_err.clone()),
            CommitError::PermissionDenied(_)
        ) && mu_err.message.contains("human:owner"),
        "{mu_err:?}"
    );
    owner_peer.close();

    // 6. EC6a: scoped_store binds commit callers (hooked & unhooked, with & without client_op_id)
    //    without flipping is_remote_rpc(), and rejects callerless backend.commit & delegated_tags.
    {
        use impromptu_store::backend::CommitMeta;
        use impromptu_store::rpc_server::StoreSessionAuth;
        use impromptu_store::{in_memory_store, MemoryBackend};
        for (label, base) in [
            ("hooked", in_memory_store()),
            ("unhooked", Store::from_backend_unhooked(Arc::new(MemoryBackend::new()))),
        ] {
            let sess = StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), "agent:w1").unwrap();
            let scoped = sess.scoped_store(base.clone());
            assert!(!scoped.backend().is_remote_rpc(), "{label}");
            let put = |id: &str, owner: &str| CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["note".into()],
                owner: owner.into(),
                body: json!({}),
            };
            assert!(
                matches!(
                    scoped.backend().commit(&[], &[put("raw", "agent:w1")]),
                    Err(CommitError::PermissionDenied(_))
                ),
                "{label}: callerless backend.commit must fail closed"
            );
            for spoof in [Caller::store(), Caller::human("alice").unwrap(), Caller::agent("w2").unwrap()] {
                let err = scoped
                    .commit_async_as(&spoof, &[], &[put("spoof", &spoof.principal)])
                    .await
                    .unwrap_err();
                assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}/{}: {err:?}", spoof.principal);
            }
            for op_id in [None, Some("op-deleg-1".to_string())] {
                let err = scoped
                    .commit_async_with_meta(
                        &Caller::agent("w1").unwrap(),
                        &[],
                        &[put("deleg", "agent:w1")],
                        CommitMeta {
                            client_op_id: op_id.clone(),
                            delegated_tags: vec!["role:worker".into()],
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap_err();
                assert!(matches!(err, CommitError::PermissionDenied(_)), "{label}/{op_id:?}: {err:?}");
            }
            scoped
                .commit_async_as(&Caller::agent("w1").unwrap(), &[], &[put("ok-w1", "agent:w1")])
                .await
                .unwrap();
        }
        // DenyAll subscribe* returns an immediately closed subscription.
        let deny_sess = StoreSessionAuth::new(StoreServerAuth::with_secret([9u8; 32], None));
        let deny_store = deny_sess.scoped_store(in_memory_store());
        let mut sub = deny_store.backend().subscribe_all();
        assert!(sub.recv().await.is_none());
    }
    shutdown.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m2_2a_r2_sibling_file_action_pivot_and_dynamic_owner_only() {
    use impromptu_core::plugin::{HelloParams, HelloReply, METHOD_PLUGIN_HELLO};
    use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
    use impromptu_store::backend::{StoreFileAction, StoreFileResult};
    use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableSpec};
    use impromptu_store::rpc::{
        StoreFileActionParams, StoreOpenParams, StoreOpenResult, StoreOpenSiblingParams,
        StoreOpenSiblingResult, StoreReadParams, METHOD_STORE_FILE_ACTION, METHOD_STORE_OPEN,
        METHOD_STORE_OPEN_SIBLING, METHOD_STORE_READ, RPC_VERSION,
    };
    use impromptu_store::rpc_server::StoreSessionAuth;
    use impromptu_store::{
        build_store_registry_with_auth, mint_store_auth_token, open_sqlite_store, Caller,
        SharedStoreOpener, StoreServerAuth,
    };
    use std::collections::BTreeMap;
    use tokio::io::BufReader;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("primary.db");
    let target = db_path.to_string_lossy().into_owned();
    let tel_path = tmp.path().join("telemetry.db");
    let tel_target = tel_path.to_string_lossy().into_owned();
    let aux_path = tmp.path().join("aux.db");
    let aux_target = aux_path.to_string_lossy().into_owned();
    let secret_sha = "c".repeat(64);
    let oo_sha = "d".repeat(64);
    let sm_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    {
        // Populated store_members with NO store:meta and server.multi_user == false.
        let seed = open_sqlite_store(&db_path).unwrap();
        seed.ensure_table_spec(&sm_spec).unwrap();
        let mut ops: Vec<CommitOp> = [
            ("human:alice", "owner", "active"),
            ("human:carol", "admin", "active"),
            ("human:bob", "member", "active"),
            ("human:dave", "guest", "active"),
        ]
        .into_iter()
        .map(|(p, r, s)| CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(p.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(p.into())),
                ("role".into(), SqlVal::Text(r.into())),
                ("status".into(), SqlVal::Text(s.into())),
            ]),
            actor: "store".into(),
            silent: false,
        })
        .collect();
        ops.extend([
            CommitOp::PutNode {
                id: Some(format!("blob:{secret_sha}")),
                tags: vec!["blob_ref".into(), "visibility:private".into()],
                owner: "human:alice".into(),
                body: json!({"id": secret_sha}),
            },
            CommitOp::PutNode {
                id: Some(format!("blob:{oo_sha}")),
                tags: vec!["blob_ref".into(), "visibility:owner_only".into()],
                owner: "human:alice".into(),
                body: json!({"id": oo_sha}),
            },
            CommitOp::PutNode {
                id: Some("oo-note".into()),
                tags: vec!["note".into(), "visibility:owner_only".into()],
                owner: "human:alice".into(),
                body: json!({"secret": 1}),
            },
        ]);
        seed.commit_as(&Caller::store(), &[], &ops).unwrap();
        seed.file_write(&format!("blobs/{secret_sha}"), b"priv", false).unwrap();
        seed.file_write(&format!("blobs/{oo_sha}"), b"oo", false).unwrap();
        assert!(seed.node_get("store:meta").unwrap().is_none());
    }

    let secret = [0x72u8; 32];
    let scope = "m22a-r2";
    let admin_tok = hex::encode(secret);
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(target.clone())
        .with_allowed_siblings(["telemetry.db", "aux.db"]);
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();
    let t = Some(Duration::from_secs(5));

    let hello = |auth_cfg: StoreServerAuth, tok: String| {
        let reg = build_store_registry_with_auth(
            "store",
            Some("0.1.0"),
            opener.clone(),
            auth_cfg,
            shutdown.child_token(),
        )
        .unwrap();
        let (c, s) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(c);
        let (sr, sw) = tokio::io::split(s);
        tokio::spawn(async move { RpcPeer::serve(BufReader::new(sr), sw, reg, None).await });
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        async move {
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams { rpc_version: RPC_VERSION, auth_token: Some(tok), ..Default::default() },
                    t,
                    None,
                )
                .await
                .unwrap();
            peer
        }
    };

    // 1. Store Admin direct store/open of fresh telemetry.db (before open_sibling, without opening
    //    primary first) inherits multi_user + refreshed head_seq, and denies sibling file_action.
    assert!(!tel_path.exists());
    let carol_peer = hello(
        auth.clone(),
        mint_store_auth_token(&secret, Some(scope), "human:carol").unwrap(),
    )
    .await;
    let carol_tel: StoreOpenResult = carol_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: tel_target.clone(), ..Default::default() },
            t,
            None,
        )
        .await
        .unwrap();
    let tel_check = open_sqlite_store(&tel_path).unwrap();
    assert!(tel_check.is_multi_user().unwrap(), "direct store/open telemetry.db must inherit multi_user");
    assert_eq!(carol_tel.head_seq, tel_check.head_seq().unwrap());
    assert_eq!(
        carol_peer
            .call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: carol_tel.store_id,
                    path: format!("blobs/{secret_sha}"),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    carol_peer.close();

    // 3. Team agent opening telemetry.db via open_sibling cannot read primary's private blob or
    //    chain open_sibling (including on a read-only primary).
    let bot_peer = hello(
        auth.clone(),
        mint_store_auth_token(&secret, Some(scope), "agent:telemetry").unwrap(),
    )
    .await;
    for read_only in [false, true] {
        let prim: StoreOpenResult = bot_peer
            .call_typed(
                METHOD_STORE_OPEN,
                &StoreOpenParams { target: target.clone(), read_only, ..Default::default() },
                t,
                None,
            )
            .await
            .unwrap();
        let sib = bot_peer
            .call_typed::<_, StoreOpenSiblingResult>(
                METHOD_STORE_OPEN_SIBLING,
                &StoreOpenSiblingParams { store_id: prim.store_id, filename: "telemetry.db".into() },
                t,
                None,
            )
            .await
            .unwrap()
            .opened
            .unwrap();
        for act in [
            StoreFileAction::Read,
            StoreFileAction::Exists,
            StoreFileAction::Write { data: b"x".to_vec(), overwrite: false },
        ] {
            let err = bot_peer
                .call_typed::<_, StoreFileResult>(
                    METHOD_STORE_FILE_ACTION,
                    &StoreFileActionParams {
                        store_id: sib.store_id.clone(),
                        path: format!("blobs/{secret_sha}"),
                        action: act,
                    },
                    t,
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "ro={read_only}: {err:?}");
        }
        let chain = bot_peer
            .call_typed::<_, StoreOpenSiblingResult>(
                METHOD_STORE_OPEN_SIBLING,
                &StoreOpenSiblingParams { store_id: sib.store_id, filename: "aux.db".into() },
                t,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(chain.code, RpcErrorCode::Forbidden.code());
    }
    bot_peer.close();

    // 4. Guest direct store/open of aux.db inherits multi_user and cannot pivot to file_action or
    //    open_sibling("telemetry.db").
    assert!(!aux_path.exists());
    let dave_peer = hello(
        auth.clone(),
        mint_store_auth_token(&secret, Some(scope), "human:dave").unwrap(),
    )
    .await;
    let dave_aux: StoreOpenResult = dave_peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: aux_target.clone(), ..Default::default() },
            t,
            None,
        )
        .await
        .unwrap();
    assert!(open_sqlite_store(&aux_path).unwrap().is_multi_user().unwrap(), "aux.db must inherit multi_user");
    assert_eq!(
        dave_peer
            .call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: dave_aux.store_id.clone(),
                    path: format!("blobs/{secret_sha}"),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert_eq!(
        dave_peer
            .call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: dave_aux.store_id.clone(),
                    path: "blobs/guest-drop.bin".into(),
                    action: StoreFileAction::Write { data: b"no".to_vec(), overwrite: false },
                },
                t,
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    assert_eq!(
        dave_peer
            .call_typed::<_, StoreOpenSiblingResult>(
                METHOD_STORE_OPEN_SIBLING,
                &StoreOpenSiblingParams { store_id: dave_aux.store_id, filename: "telemetry.db".into() },
                t,
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    dave_peer.close();

    // 5. SessionScopedBackend::open_sibling blocks non-admin file_action & chained open_sibling.
    let bot_sess = StoreSessionAuth::for_principal(auth.clone(), "agent:telemetry").unwrap();
    let scoped = bot_sess.scoped_store(open_sqlite_store(&db_path).unwrap());
    let scoped_sib = scoped.backend().open_sibling("telemetry.db").unwrap().unwrap();
    let fa_err = scoped_sib
        .file_action(&format!("blobs/{secret_sha}"), StoreFileAction::Read)
        .unwrap_err();
    assert!(fa_err.contains("permission denied"), "err={fa_err}");
    let os_err = scoped_sib.open_sibling("aux.db").err().expect("chained open_sibling denied");
    assert!(os_err.contains("permission denied"), "err={os_err}");

    // 6. SessionIdentity::Admin retains file_action on sibling, and authorize_commit_for_store
    //    slow path rejects bare "human" on store_members-only MultiUser (no store:meta).
    let admin_peer = hello(auth.clone(), admin_tok).await;
    let admin_tel: StoreOpenResult = admin_peer
        .call_typed(METHOD_STORE_OPEN, &StoreOpenParams { target: tel_target, ..Default::default() }, t, None)
        .await
        .unwrap();
    assert!(admin_peer
        .call_typed::<_, StoreFileResult>(
            METHOD_STORE_FILE_ACTION,
            &StoreFileActionParams {
                store_id: admin_tel.store_id,
                path: format!("blobs/{secret_sha}"),
                action: StoreFileAction::Read,
            },
            t,
            None,
        )
        .await
        .is_ok());
    admin_peer.close();
    let prim_store = open_sqlite_store(&db_path).unwrap();
    let unarmed_sess = StoreSessionAuth::new(StoreServerAuth::unarmed());
    assert!(unarmed_sess
        .authorize_commit_for_store(Some(&prim_store), Some("human"), &[], &[])
        .await
        .is_err());

    // 7. Non-file anchored primary (directory) fails closed on direct sibling store/open instead
    //    of silently falling back to MemoryBackend (only NotFound falls back).
    let bad_dir = tempfile::tempdir().unwrap();
    let bad_prim = bad_dir.path().join("primary.db");
    std::fs::create_dir(&bad_prim).unwrap();
    let bad_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(bad_prim.to_string_lossy().into_owned());
    let bad_peer = hello(
        bad_auth,
        mint_store_auth_token(&secret, Some(scope), "human:bob").unwrap(),
    )
    .await;
    assert!(bad_peer
        .call_typed::<_, StoreOpenResult>(
            METHOD_STORE_OPEN,
            &StoreOpenParams {
                target: bad_dir.path().join("telemetry.db").to_string_lossy().into_owned(),
                ..Default::default()
            },
            t,
            None,
        )
        .await
        .is_err());
    bad_peer.close();

    // 8. SingleUser agent also cannot bypass primary blob:<id> visibility via sibling file_action.
    let solo_dir = tempfile::tempdir().unwrap();
    let solo_path = solo_dir.path().join("solo.db");
    let solo_target = solo_path.to_string_lossy().into_owned();
    {
        let s = open_sqlite_store(&solo_path).unwrap();
        s.commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(format!("blob:{secret_sha}")),
                tags: vec!["blob_ref".into(), "visibility:private".into()],
                owner: "human:alice".into(),
                body: json!({"id": secret_sha}),
            }],
        )
        .unwrap();
        s.file_write(&format!("blobs/{secret_sha}"), b"priv", false).unwrap();
    }
    let solo_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target(solo_target.clone());
    let solo_peer = hello(
        solo_auth,
        mint_store_auth_token(&secret, Some(scope), "agent:w1").unwrap(),
    )
    .await;
    let solo_prim: StoreOpenResult = solo_peer
        .call_typed(METHOD_STORE_OPEN, &StoreOpenParams { target: solo_target, ..Default::default() }, t, None)
        .await
        .unwrap();
    let solo_sib = solo_peer
        .call_typed::<_, StoreOpenSiblingResult>(
            METHOD_STORE_OPEN_SIBLING,
            &StoreOpenSiblingParams { store_id: solo_prim.store_id, filename: "telemetry.db".into() },
            t,
            None,
        )
        .await
        .unwrap()
        .opened
        .unwrap();
    assert_eq!(
        solo_peer
            .call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: solo_sib.store_id,
                    path: format!("blobs/{secret_sha}"),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await
            .unwrap_err()
            .code,
        RpcErrorCode::Forbidden.code()
    );
    solo_peer.close();

    // 9. Dynamic MultiUser (server.multi_user == false, authorizer == None): non-Owner humans are
    //    denied owner_only node & blob reads over RPC; active store_members Owner succeeds.
    for (who, want) in [
        ("human:carol", false),
        ("human:bob", false),
        ("human:dave", false),
        ("human:mallory", false),
        ("human:alice", true),
    ] {
        let peer = hello(auth.clone(), mint_store_auth_token(&secret, Some(scope), who).unwrap()).await;
        let opened: StoreOpenResult = peer
            .call_typed(METHOD_STORE_OPEN, &StoreOpenParams { target: target.clone(), ..Default::default() }, t, None)
            .await
            .unwrap();
        let rd = peer
            .call_typed::<_, StoreReadResult>(
                METHOD_STORE_READ,
                &StoreReadParams { store_id: opened.store_id.clone(), req: StoreRead::Node { id: "oo-note".into() } },
                t,
                None,
            )
            .await;
        assert_eq!(rd.is_ok(), want, "{who} read oo-note: {rd:?}");
        let brd = peer
            .call_typed::<_, StoreFileResult>(
                METHOD_STORE_FILE_ACTION,
                &StoreFileActionParams {
                    store_id: opened.store_id,
                    path: format!("blobs/{oo_sha}"),
                    action: StoreFileAction::Read,
                },
                t,
                None,
            )
            .await;
        assert_eq!(brd.is_ok(), want, "{who} read oo blob: {brd:?}");
        peer.close();
    }

    shutdown.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_events_page_rpc_bounded_scan_watcher_cursor_upgrade_and_cancel() {
    use impromptu_core::plugin::{
        HelloParams, HelloReply, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
    };
    use impromptu_store::rpc::RPC_VERSION;
    use impromptu_store::{
        build_store_registry_with_auth, connect_in_process_authenticated_for_test,
        mint_store_auth_token, store_methods, watch_since, Caller, EventQuery, EventsPageQuery,
        EventsPageResult, PublishHub, RpcStoreOpener, StoreBackend, StoreEvent, StoreOpenParams,
        StoreOpener, StoreRead, StoreReadResult, StoreServerAuth, StoreServerOpener,
        StoreSubscription, StoreTarget, StoreWatchFilter, TableSchema, MAX_EVENT_PAGE_SCAN_EVENTS,
        METHOD_STORE_EVENTS_PAGE,
    };
    use std::io::{BufRead as _, BufReader as StdBufReader, Write as _};
    use std::sync::atomic::{AtomicUsize, Ordering};

    type SparseRpcCall = (&'static str, u64, Option<u64>, usize);

    // Counting sparse backend with a 2_000_000 pruned seq gap, > 2 * MAX_EVENT_PAGE_SCAN_EVENTS
    // invisible events, 1 visible event, and trailing invisible events.
    struct SparseRpcBackend {
        first_seq: u64,
        lead_inv: u64,
        tail_inv: u64,
        per_call_rows: Mutex<Vec<usize>>,
        active_rpc_rows: AtomicUsize,
        max_rpc_rows: AtomicUsize,
        calls: Mutex<Vec<SparseRpcCall>>,
    }
    impl SparseRpcBackend {
        fn vis_seq(&self) -> u64 {
            self.first_seq + self.lead_inv
        }
        fn last_seq(&self) -> u64 {
            self.vis_seq() + self.tail_inv
        }
        fn flush_rpc_boundary(&self) {
            let n = self.active_rpc_rows.swap(0, Ordering::AcqRel);
            if n > 0 {
                self.per_call_rows.lock().unwrap().push(n);
                self.max_rpc_rows.fetch_max(n, Ordering::AcqRel);
            }
        }
        fn make_ev(&self, seq: u64) -> StoreEvent {
            if seq == self.vis_seq() {
                StoreEvent {
                    seq,
                    kind: "msg".into(),
                    actor: "human:alice".into(),
                    target: "agent:w1".into(),
                    payload: json!({"ok": true, "body": {"hello": "world"}}),
                    created_at: 2_000,
                    client_op_id: None,
                }
            } else {
                StoreEvent {
                    seq,
                    kind: "msg".into(),
                    actor: "agent:w2".into(),
                    target: "agent:w2".into(),
                    payload: json!({"body": {"visibility": "private"}, "owner": "agent:w2"}),
                    created_at: 2_000,
                    client_op_id: None,
                }
            }
        }
        fn slice(&self, since_seq: u64, max_seq: Option<u64>, lim: usize, desc: bool) -> Vec<StoreEvent> {
            let lo = since_seq.saturating_add(1).max(self.first_seq);
            let hi = max_seq.map_or(self.last_seq(), |m| m.min(self.last_seq()));
            if lo > hi {
                return Vec::new();
            }
            let count = usize::try_from(hi - lo + 1).unwrap_or(lim).min(lim);
            if desc {
                (0..count).map(|i| self.make_ev(hi - i as u64)).collect()
            } else {
                (0..count).map(|i| self.make_ev(lo + i as u64)).collect()
            }
        }
    }
    impl StoreBackend for SparseRpcBackend {
        fn ensure_table(&self, _: &TableSchema) -> Result<(), String> {
            Ok(())
        }
        fn commit(&self, _: &[Precondition], _: &[CommitOp]) -> Result<CommitResult, CommitError> {
            Ok(CommitResult::default())
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match req {
                StoreRead::EventsSince { since_seq, limit } => {
                    let lim = limit.unwrap_or(500).clamp(1, 5000);
                    let evs = self.slice(since_seq, None, lim, false);
                    let cur = self.active_rpc_rows.fetch_add(evs.len(), Ordering::AcqRel) + evs.len();
                    if cur >= MAX_EVENT_PAGE_SCAN_EVENTS || evs.len() < lim {
                        self.flush_rpc_boundary();
                    }
                    self.calls.lock().unwrap().push(("since", since_seq, None, evs.len()));
                    Ok(StoreReadResult::Events(evs))
                }
                StoreRead::EventsQuery { query } => {
                    query.validate()?;
                    if query.is_empty_range() {
                        return Ok(StoreReadResult::Events(Vec::new()));
                    }
                    let lim = query.clamped_limit();
                    let mut evs = self.slice(query.since_seq, query.max_seq, lim, query.descending);
                    let raw_len = evs.len();
                    let cur = self.active_rpc_rows.fetch_add(raw_len, Ordering::AcqRel) + raw_len;
                    if cur >= MAX_EVENT_PAGE_SCAN_EVENTS || raw_len < lim {
                        self.flush_rpc_boundary();
                    }
                    evs.retain(|e| query.matches(e));
                    for e in &mut evs {
                        query.project(e);
                    }
                    self.calls.lock().unwrap().push(("query", query.since_seq, query.max_seq, raw_len));
                    Ok(StoreReadResult::Events(evs))
                }
                StoreRead::HeadSeq => Ok(StoreReadResult::HeadSeq(self.last_seq())),
                StoreRead::AfterCursor => Ok(StoreReadResult::AfterCursor(self.last_seq())),
                StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
                StoreRead::SyncMeta => Ok(StoreReadResult::SyncMeta(Default::default())),
                other => Err(format!("unexpected read {other:?}")),
            }
        }
        fn subscribe(&self, _: &[Handle]) -> StoreSubscription {
            PublishHub::default().subscribe(&[], false)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            PublishHub::default().subscribe(&[], true)
        }
    }
    struct SparseOpener(Arc<SparseRpcBackend>);
    impl StoreServerOpener for SparseOpener {
        fn open(&self, _: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: self.0.clone(),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            })
        }
    }

    let first_seq = 2_000_000u64;
    let lead_inv = (2 * MAX_EVENT_PAGE_SCAN_EVENTS + 400) as u64;
    let tail_inv = 250u64;
    let sparse = Arc::new(SparseRpcBackend {
        first_seq,
        lead_inv,
        tail_inv,
        per_call_rows: Mutex::new(Vec::new()),
        active_rpc_rows: AtomicUsize::new(0),
        max_rpc_rows: AtomicUsize::new(0),
        calls: Mutex::new(Vec::new()),
    });
    let vis_seq = sparse.vis_seq();
    let last_seq = sparse.last_seq();

    // 1. Live authenticated RPC: EventsSince, EventsQuery (omit_payload_body), and watch_since walk
    //    past 2M pruned gap + >2x scan cap invisible events with every RPC <= MAX_EVENT_PAGE_SCAN_EVENTS.
    let secret = [0x63u8; 32];
    let scope = "events-page-scope";
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into())).with_primary_target("memory");
    let tok = mint_store_auth_token(&secret, Some(scope), "agent:w1").unwrap();
    let sparse_c = Arc::clone(&sparse);
    tokio::task::spawn_blocking(move || {
        let client = connect_in_process_authenticated_for_test(
            Arc::new(SparseOpener(Arc::clone(&sparse_c))),
            auth,
            Some(tok),
            StoreOpenParams { target: "memory".into(), ..Default::default() },
        )
        .unwrap();

        // Scoped EventsSince walks across multiple bounded store/events_page RPCs.
        sparse_c.calls.lock().unwrap().clear();
        sparse_c.per_call_rows.lock().unwrap().clear();
        sparse_c.max_rpc_rows.store(0, Ordering::Release);
        let StoreReadResult::Events(evs) =
            client.read(StoreRead::EventsSince { since_seq: 0, limit: Some(1) }).unwrap()
        else {
            panic!("expected Events");
        };
        sparse_c.flush_rpc_boundary();
        assert_eq!(evs.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![vis_seq]);
        assert!(
            sparse_c.max_rpc_rows.load(Ordering::Acquire) <= MAX_EVENT_PAGE_SCAN_EVENTS,
            "every RPC must scan <= {MAX_EVENT_PAGE_SCAN_EVENTS} rows"
        );
        assert!(
            sparse_c.calls.lock().unwrap().iter().all(|c| c.0 == "since"),
            "plain EventsSince must not regress to EventsQuery"
        );

        // Scoped EventsQuery with omit_payload_body: true filters body-embedded private markers
        // before stripping payload.body on the surviving event.
        let StoreReadResult::Events(qevs) = client
            .read(StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: vis_seq - 10,
                    omit_payload_body: true,
                    limit: Some(5),
                    ..Default::default()
                },
            })
            .unwrap()
        else {
            panic!("expected Events");
        };
        assert_eq!(qevs.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![vis_seq]);
        assert!(qevs[0].payload.get("body").is_none());

        // Watcher poll walks past >2x scan cap + trailing invisible events, advances cursor to
        // last_seq, and subsequent poll re-scans 0 invisible rows.
        let store = Store::from_backend_unhooked(Arc::new(client));
        let filter = StoreWatchFilter { targets: vec!["agent:w1".into()], ..Default::default() };
        sparse_c.calls.lock().unwrap().clear();
        sparse_c.per_call_rows.lock().unwrap().clear();
        sparse_c.max_rpc_rows.store(0, Ordering::Release);
        let (matched, cursor) =
            watch_since(&store, &Caller::new("agent:w1"), &filter, 0).unwrap();
        sparse_c.flush_rpc_boundary();
        assert_eq!(matched.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![vis_seq]);
        assert_eq!(cursor, last_seq, "watcher cursor must advance past trailing invisible events");
        assert!(sparse_c.max_rpc_rows.load(Ordering::Acquire) <= MAX_EVENT_PAGE_SCAN_EVENTS);

        sparse_c.calls.lock().unwrap().clear();
        let (matched2, cursor2) =
            watch_since(&store, &Caller::new("agent:w1"), &filter, cursor).unwrap();
        assert!(matched2.is_empty());
        assert_eq!(cursor2, last_seq);
        let rescanned: usize = sparse_c.calls.lock().unwrap().iter().map(|c| c.3).sum();
        assert_eq!(rescanned, 0, "second poll must scan 0 invisible rows");
    })
    .await
    .unwrap();

    // 2. Direct raw store/read RPC over all-invisible > MAX_EVENT_PAGE_SCAN_EVENTS returns an
    //    explicit RpcError naming store/events_page (never silent Ok(vec![])).
    let (c_io, s_io) = tokio::io::duplex(64 * 1024);
    let (cr, cw) = tokio::io::split(c_io);
    let (sr, sw) = tokio::io::split(s_io);
    let sd = CancellationToken::new();
    let reg = build_store_registry_with_auth(
        "store-ep-raw",
        Some("0.1.0"),
        Arc::new(SparseOpener(Arc::clone(&sparse))),
        StoreServerAuth::with_secret(secret, Some(scope.into())).with_primary_target("memory"),
        sd.clone(),
    )
    .unwrap();
    let sd_srv = sd.clone();
    let srv = tokio::spawn(async move {
        RpcPeer::serve(BufReader::new(sr), sw, reg, Some(sd_srv)).await;
    });
    let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
    let tok_raw = mint_store_auth_token(&secret, Some(scope), "agent:w1").unwrap();
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "raw-client".into(),
                auth_token: Some(tok_raw),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let opened: StoreOpenResult = peer
        .call_typed(
            METHOD_STORE_OPEN,
            &StoreOpenParams { target: "memory".into(), ..Default::default() },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let raw_rpc_err = peer
        .call_typed::<_, StoreReadResult>(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: opened.store_id.clone(),
                req: StoreRead::EventsSince { since_seq: 0, limit: Some(1) },
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        raw_rpc_err.message.contains(METHOD_STORE_EVENTS_PAGE),
        "raw store/read error must name {METHOD_STORE_EVENTS_PAGE}: {}",
        raw_rpc_err.message
    );
    drop(peer);
    sd.cancel();
    let _ = srv.await;

    // 3. Rolling upgrade (MethodNotFound -> store/read fallback), non-advancing cursor rejection
    //    (missing next_seq, ASC stuck, DESC stuck), and pooled lease.is_stopped() cancellation
    //    between chunks.
    let dir = tempfile::tempdir().unwrap();
    let mock_sock = dir.path().join("mock-ep.sock");
    let mock_db = dir.path().join("mock-ep.db");
    let methods_json = serde_json::to_value(store_methods()).unwrap();
    let ep_calls = Arc::new(AtomicUsize::new(0));
    let ep_calls_s = Arc::clone(&ep_calls);
    let listener = std::os::unix::net::UnixListener::bind(&mock_sock).unwrap();
    let (cancel_tx, cancel_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let mock_th = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else { return };
        let mut writer = stream.try_clone().unwrap();
        for line in StdBufReader::new(stream).lines().map_while(Result::ok) {
            let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            let Some(id) = req.get("id").cloned() else { continue };
            let reply = match req["method"].as_str().unwrap_or("") {
                "rpc/methods" => json!({"jsonrpc": "2.0", "id": id, "result": methods_json}),
                "plugin/hello" => json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {"rpc_version": RPC_VERSION, "name": "mock-ep", "methods": []}
                }),
                "store/open" => json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {"store_id": "s-ep", "backend": "sqlite", "path": null, "head_seq": 0}
                }),
                "store/watch" => continue,
                "store/read" => {
                    let ev = StoreEvent {
                        seq: 42,
                        kind: "msg".into(),
                        actor: "human:alice".into(),
                        target: "agent:w1".into(),
                        payload: json!({"fallback": true}),
                        created_at: 1,
                        client_op_id: None,
                    };
                    let res = if req["params"]["req"].get("EventsSince").is_some()
                        || req["params"]["req"].get("EventsQuery").is_some()
                    {
                        StoreReadResult::Events(vec![ev])
                    } else {
                        StoreReadResult::HeadSeq(42)
                    };
                    json!({"jsonrpc": "2.0", "id": id, "result": serde_json::to_value(res).unwrap()})
                }
                "store/events_page" => {
                    let since = req["params"]["req"]["since_seq"].as_u64().unwrap_or(0);
                    let desc = req["params"]["req"]["descending"].as_bool().unwrap_or(false);
                    match since {
                        // Rolling upgrade: older server returns MethodNotFound.
                        10 => json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": {"code": RpcErrorCode::MethodNotFound.code(), "message": "unknown method"}
                        }),
                        // Malformed: has_more=true with missing next_seq.
                        20 => json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": serde_json::to_value(EventsPageResult {
                                events: Vec::new(), next_seq: None, has_more: true
                            }).unwrap()
                        }),
                        // Malformed: non-advancing ASC (next_seq == since_seq).
                        30 => json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": serde_json::to_value(EventsPageResult {
                                events: Vec::new(), next_seq: Some(30), has_more: true
                            }).unwrap()
                        }),
                        // Malformed: non-advancing DESC (next_seq >= max_seq).
                        40 if desc => json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": serde_json::to_value(EventsPageResult {
                                events: Vec::new(), next_seq: Some(50), has_more: true
                            }).unwrap()
                        }),
                        // Cancel between chunks: signal client to call cancel_reconnect() before replying.
                        50 => {
                            ep_calls_s.fetch_add(1, Ordering::AcqRel);
                            let _ = cancel_tx.send(());
                            let _ = ack_rx.recv();
                            json!({
                                "jsonrpc": "2.0", "id": id,
                                "result": serde_json::to_value(EventsPageResult {
                                    events: Vec::new(), next_seq: Some(60), has_more: true
                                }).unwrap()
                            })
                        }
                        _ => {
                            ep_calls_s.fetch_add(1, Ordering::AcqRel);
                            json!({
                                "jsonrpc": "2.0", "id": id,
                                "result": serde_json::to_value(EventsPageResult {
                                    events: Vec::new(), next_seq: Some(since + 1), has_more: false
                                }).unwrap()
                            })
                        }
                    }
                }
                _ => json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}}),
            };
            if writeln!(writer, "{reply}").is_err() {
                break;
            }
        }
    });

    tokio::task::spawn_blocking(move || {
        // Pooled UDS handle (acquires UnixDriverLease).
        let store = RpcStoreOpener::default()
            .with_store_socket(&mock_sock)
            .open(&StoreTarget::Sqlite(mock_db))
            .unwrap();
        // Rolling-upgrade fallback on MethodNotFound for EventsSince, EventsQuery, and events_page.
        let fb_since = store.events_since(10, Some(5)).unwrap();
        assert_eq!(fb_since.len(), 1);
        assert_eq!(fb_since[0].seq, 42);
        let fb_query = store
            .events_query(EventQuery { since_seq: 10, limit: Some(5), ..Default::default() })
            .unwrap();
        assert_eq!(fb_query.len(), 1);
        let fb_page = store
            .events_page(&EventsPageQuery { since_seq: 10, limit: Some(5), ..Default::default() })
            .unwrap();
        assert_eq!(fb_page.events.len(), 1);
        assert_eq!(fb_page.next_seq, Some(42));
        assert!(!fb_page.has_more);

        // Non-advancing / missing cursor errors.
        assert!(store.events_since(20, Some(5)).unwrap_err().contains("next_seq"));
        assert!(store.events_since(30, Some(5)).unwrap_err().contains("non-advancing"));
        assert!(store
            .events_query(EventQuery {
                since_seq: 40,
                max_seq: Some(50),
                descending: true,
                limit: Some(5),
                ..Default::default()
            })
            .unwrap_err()
            .contains("non-advancing"));

        // lease.is_stopped() stops between chunks without issuing chunk 2.
        let be = store.backend().clone();
        let stopper = std::thread::spawn(move || {
            let _ = cancel_rx.recv();
            be.cancel_reconnect();
            let _ = ack_tx.send(());
        });
        let stop_err = store.events_since(50, Some(5)).unwrap_err();
        stopper.join().unwrap();
        assert!(stop_err.contains("shutting down"), "unexpected err: {stop_err}");
        assert_eq!(ep_calls.load(Ordering::Acquire), 1, "must not issue chunk 2 after lease stop");
    })
    .await
    .unwrap();
    mock_th.join().unwrap();
}

#[test]
fn m2_2a5_blob_ref_restricted_reads() {
    use impromptu_store::backend::{
        CommitAuthResolver, CommitCallerAuth, CommitPrivilege, CommitProvenance,
    };
    use impromptu_store::orm::{ColSpec, ColType, SqlVal};
    use impromptu_store::{
        in_memory_store, Caller, ReadAuthorizer, ReadAuthorizerHandle, SessionReadPolicy,
        POLICY_RBAC, STORE_PRINCIPAL,
    };
    use serde_json::Value;
    use std::collections::{BTreeMap, BTreeSet};

    struct NarrowAllowAuthz;
    impl ReadAuthorizer for NarrowAllowAuthz {
        fn name(&self) -> &str {
            "narrow_allow"
        }
    }

    let sm_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    let pub_sha = "1".repeat(64);
    let priv_sha = "2".repeat(64);
    let oo_sha = "3".repeat(64);
    let plain_sha = "4".repeat(64);
    let pol = |bound: &str, multi_user: bool, authz: Option<Arc<dyn ReadAuthorizer>>| {
        SessionReadPolicy::Principal {
            bound: bound.to_string(),
            is_human: bound.starts_with("human:"),
            restricted_tables: BTreeSet::new(),
            multi_user,
            authorizer: authz.map(ReadAuthorizerHandle::new),
        }
    };
    let seed_blobs = |store: &Store| {
        let ops = [
            (&pub_sha, vec!["blob_ref".into(), "public".into()]),
            (&priv_sha, vec!["blob_ref".into()]),
            (&oo_sha, vec!["blob_ref".into(), "public".into(), "visibility:owner_only".into()]),
            (&plain_sha, vec!["note".into(), "public".into()]),
        ]
        .into_iter()
        .map(|(sha, tags)| CommitOp::PutNode {
            id: Some(format!("blob:{sha}")),
            tags,
            owner: STORE_PRINCIPAL.into(),
            body: json!({ "id": sha, "mime_type": "text/plain", "path": format!("blobs/{sha}"), "size_bytes": 4 }),
        })
        .collect::<Vec<_>>();
        store.commit_as(&Caller::store(), &[], &ops).unwrap();
    };
    let seed_members = |store: &Store| {
        store.ensure_table_spec(&sm_spec).unwrap();
        let mut ops: Vec<CommitOp> = [
            ("human:alice", "owner", "active"),
            ("human:bob", "admin", "active"),
            ("human:carol", "member", "active"),
            ("human:revtag", "member", "active"),
            ("human:dave", "guest", "active"),
            ("human:eve", "member", "suspended"),
            ("human:frank", "member", "revoked"),
            ("human:owner", "owner", "active"),
        ]
        .into_iter()
        .map(|(p, role, status)| CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(p.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(p.into())),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text(status.into())),
            ]),
            actor: STORE_PRINCIPAL.into(),
            silent: false,
        })
        .collect();
        ops.push(CommitOp::PutNode {
            id: Some("human:revtag".into()),
            tags: vec!["rbac:denied".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        });
        store.commit_as(&Caller::store(), &[], &ops).unwrap();
    };
    let put_rbac = |store: &Store, body: Value| {
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body,
                }],
            )
            .unwrap();
    };
    let narrow: Arc<dyn ReadAuthorizer> = Arc::new(NarrowAllowAuthz);

    // 1. EC3: blob_ref reads for Restricted callers under unseeded/disabled/narrow vs enabled policy:rbac.
    for mode in ["unseeded", "disabled", "narrow", "enabled"] {
        let store = in_memory_store();
        seed_members(&store);
        seed_blobs(&store);
        match mode {
            "disabled" => put_rbac(&store, json!({ "enabled": false })),
            "enabled" => put_rbac(
                &store,
                json!({
                    "enabled": true,
                    "members_table": "store_members",
                    "enforce_scope_acls": false,
                    "guest_read_allow_tags": ["public"],
                    "revoked_tags": ["disabled", "status:suspended", "role:revoked", "rbac:denied"],
                }),
            ),
            _ => {}
        }
        let authz = if mode == "narrow" {
            Arc::clone(&narrow)
        } else {
            store.declarative_policy_read_authorizer().unwrap()
        };
        let be = store.backend().as_ref();
        for static_mu in [false, true] {
            for who in ["human:dave", "human:eve", "human:frank", "human:revtag", "human:mallory", "human:owner"] {
                if mode == "enabled" && matches!(who, "human:dave" | "human:mallory") {
                    continue;
                }
                let res = pol(who, static_mu, Some(Arc::clone(&authz)))
                    .authorize_file_read_for_backend(be, &format!("blobs/{pub_sha}"), None);
                let err = match res {
                    Err(e) => e,
                    Ok(()) => panic!("expected Forbidden for {mode}/mu={static_mu}/{who} pub blob_ref"),
                };
                assert_eq!(
                    err.code,
                    RpcErrorCode::Forbidden.code(),
                    "{mode}/mu={static_mu}/{who} pub blob_ref"
                );
            }
            if mode == "enabled" {
                let guest = pol("human:dave", static_mu, Some(Arc::clone(&authz)));
                assert!(
                    guest.authorize_file_read_for_backend(be, &format!("blobs/{pub_sha}"), None).is_ok(),
                    "enabled/mu={static_mu} active guest allowed public blob_ref"
                );
                assert_eq!(
                    guest.authorize_file_read_for_backend(be, &format!("blobs/{priv_sha}"), None).unwrap_err().code,
                    RpcErrorCode::Forbidden.code()
                );
                assert_eq!(
                    guest.authorize_file_read_for_backend(be, &format!("blobs/{plain_sha}"), None).unwrap_err().code,
                    RpcErrorCode::Forbidden.code()
                );
                assert_eq!(
                    guest.authorize_file_read_for_backend(be, &format!("blobs/{oo_sha}"), None).unwrap_err().code,
                    RpcErrorCode::Forbidden.code()
                );
            }
            let member = pol("human:carol", static_mu, Some(Arc::clone(&authz)));
            assert!(
                member.authorize_file_read_for_backend(be, &format!("blobs/{pub_sha}"), None).is_ok(),
                "{mode}/mu={static_mu} member pub blob_ref"
            );
            assert_eq!(
                member.authorize_file_read_for_backend(be, &format!("blobs/{oo_sha}"), None).unwrap_err().code,
                RpcErrorCode::Forbidden.code(),
                "{mode}/mu={static_mu} member oo blob_ref"
            );
            let owner = pol("human:alice", static_mu, Some(Arc::clone(&authz)));
            let want_owner_oo = mode == "enabled" || !static_mu;
            assert_eq!(
                owner.authorize_file_read_for_backend(be, &format!("blobs/{oo_sha}"), None).is_ok(),
                want_owner_oo,
                "{mode}/mu={static_mu} owner oo blob_ref"
            );
        }
    }

    // Empty store_members: store:meta-only and static multi_user: true with unseeded/disabled/narrow,
    // plus resolver-only MultiUser Admin denied owner_only blob_ref with narrow authorizer.
    for (set_meta, static_mu) in [(true, false), (false, true)] {
        let store = in_memory_store();
        if set_meta {
            store.set_multi_user(true).unwrap();
        }
        seed_blobs(&store);
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("human:dave".into()),
                        tags: vec!["role:guest".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:carol".into()),
                        tags: vec!["role:member".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                ],
            )
            .unwrap();
        let decl = store.declarative_policy_read_authorizer().unwrap();
        let be = store.backend().as_ref();
        for (tag, a) in [("unseeded", &decl), ("narrow", &narrow)] {
            for who in ["human:dave", "human:unlisted", "human:owner"] {
                assert_eq!(
                    pol(who, static_mu, Some(Arc::clone(a)))
                        .authorize_file_read_for_backend(be, &format!("blobs/{pub_sha}"), None)
                        .unwrap_err()
                        .code,
                    RpcErrorCode::Forbidden.code(),
                    "empty/meta={set_meta}/{tag}/{who}"
                );
            }
            assert!(pol("human:carol", static_mu, Some(Arc::clone(a)))
                .authorize_file_read_for_backend(be, &format!("blobs/{pub_sha}"), None)
                .is_ok());
        }
    }
    {
        let store = in_memory_store();
        seed_blobs(&store);
        let admin_resolver = CommitAuthResolver::new(|_, p| {
            Ok(Some(CommitCallerAuth {
                multi_user: true,
                privilege: CommitPrivilege::Admin,
                provenance: Some(CommitProvenance::Request),
                initiating_principal: Some(p.to_string()),
            }))
        });
        assert_eq!(
            pol("human:bob", false, Some(Arc::clone(&narrow)))
                .authorize_file_read_for_backend(
                    store.backend().as_ref(),
                    &format!("blobs/{oo_sha}"),
                    Some(&admin_resolver),
                )
                .unwrap_err()
                .code,
            RpcErrorCode::Forbidden.code()
        );
        // SingleUser parity for blob_ref reads.
        let decl = store.declarative_policy_read_authorizer().unwrap();
        for a in [&decl, &narrow] {
            for who in ["human:owner", "human:alice", "agent:w1"] {
                assert!(pol(who, false, Some(Arc::clone(a)))
                    .authorize_file_read_for_backend(
                        store.backend().as_ref(),
                        &format!("blobs/{pub_sha}"),
                        None,
                    )
                    .is_ok());
            }
        }
    }
}

#[tokio::test]
async fn m2_2a5_ensure_store_members_rpc() {
    use impromptu_core::plugin::{HelloParams, HelloReply, METHOD_PLUGIN_HELLO};
    use impromptu_store::orm::{ColSpec, ColType, IndexSpec, SqlVal};
    use impromptu_store::rpc::RPC_VERSION;
    use impromptu_store::{
        build_store_registry_with_auth, mint_store_auth_token, open_sqlite_store, Caller,
        ReadAuthorizer, SharedStoreOpener, StoreServerAuth, STORE_PRINCIPAL,
    };
    use serde_json::Value;
    use std::collections::BTreeMap;

    struct NarrowAllowAuthz;
    impl ReadAuthorizer for NarrowAllowAuthz {
        fn name(&self) -> &str {
            "narrow_allow"
        }
    }
    let narrow: Arc<dyn ReadAuthorizer> = Arc::new(NarrowAllowAuthz);
    let sm_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    let seed_members = |store: &Store| {
        store.ensure_table_spec(&sm_spec).unwrap();
        let mut ops: Vec<CommitOp> = [
            ("human:alice", "owner", "active"),
            ("human:bob", "admin", "active"),
            ("human:carol", "member", "active"),
            ("human:revtag", "member", "active"),
            ("human:dave", "guest", "active"),
            ("human:eve", "member", "suspended"),
            ("human:frank", "member", "revoked"),
            ("human:owner", "owner", "active"),
        ]
        .into_iter()
        .map(|(p, role, status)| CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(p.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(p.into())),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text(status.into())),
            ]),
            actor: STORE_PRINCIPAL.into(),
            silent: false,
        })
        .collect();
        ops.push(CommitOp::PutNode {
            id: Some("human:revtag".into()),
            tags: vec!["rbac:denied".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({}),
        });
        store.commit_as(&Caller::store(), &[], &ops).unwrap();
    };
    let tmp = tempfile::tempdir().unwrap();
    let mu_target = tmp.path().join("mu.db").to_string_lossy().into_owned();
    let su_target = tmp.path().join("su.db").to_string_lossy().into_owned();
    {
        let seed = open_sqlite_store(Path::new(&mu_target)).unwrap();
        seed_members(&seed);
    }
    let secret = [0x73u8; 32];
    let scope = "m22a5-scope";
    let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
    let shutdown = CancellationToken::new();
    let t = Some(Duration::from_secs(5));
    let connect = |tgt: &str, tok: String| {
        let auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
            .with_primary_target(tgt.to_string())
            .with_read_authorizer(Arc::clone(&narrow));
        let reg = build_store_registry_with_auth(
            "store",
            Some("0.1.0"),
            opener.clone(),
            auth,
            shutdown.child_token(),
        )
        .unwrap();
        let (c, s) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(c);
        let (sr, sw) = tokio::io::split(s);
        tokio::spawn(async move { RpcPeer::serve(BufReader::new(sr), sw, reg, None).await });
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, RpcRegistry::new());
        let open_tgt = tgt.to_string();
        async move {
            let _: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &HelloParams { rpc_version: RPC_VERSION, auth_token: Some(tok), ..Default::default() },
                    t,
                    None,
                )
                .await
                .unwrap();
            let opened: StoreOpenResult = peer
                .call_typed(
                    METHOD_STORE_OPEN,
                    &StoreOpenParams { target: open_tgt, ..Default::default() },
                    t,
                    None,
                )
                .await
                .unwrap();
            (peer, opened.store_id)
        }
    };
    let poisoned_spec = |name: &str| TableSpec {
        name: name.into(),
        indexes: vec![IndexSpec::unique("idx_sm_unique_role", vec!["role".into()])],
        ..sm_spec.clone()
    };
    let simple_spec = |name: &str| TableSpec {
        name: name.into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: Vec::new(),
        versioned: false,
    };

    for who in ["human:carol", "human:dave", "agent:alice--w1", "agent:team"] {
        let tok = mint_store_auth_token(&secret, Some(scope), who).unwrap();
        let (peer, sid) = connect(&mu_target, tok).await;
        for tbl in ["store_members", " STORE_MEMBERS "] {
            let res: Result<Value, RpcError> = peer
                .call_typed(
                    METHOD_STORE_ENSURE_TABLE,
                    &StoreEnsureTableParams { store_id: sid.clone(), spec: poisoned_spec(tbl) },
                    t,
                    None,
                )
                .await;
            let err = match res {
                Err(e) => e,
                Ok(v) => panic!("expected Forbidden for {who} ensure {tbl:?}, got {v:?}"),
            };
            assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{who} ensure {tbl:?}: {err:?}");
        }
        for other in ["elevations", "notes"] {
            let res: Result<Value, RpcError> = peer
                .call_typed(
                    METHOD_STORE_ENSURE_TABLE,
                    &StoreEnsureTableParams { store_id: sid.clone(), spec: simple_spec(other) },
                    t,
                    None,
                )
                .await;
            assert!(res.is_ok(), "{who} ensure {other}: {res:?}");
        }
    }
    for (label, tok) in [
        ("owner", mint_store_auth_token(&secret, Some(scope), "human:alice").unwrap()),
        ("admin", mint_store_auth_token(&secret, Some(scope), "human:bob").unwrap()),
        ("allow_all", hex::encode(secret)),
    ] {
        let (peer, sid) = connect(&mu_target, tok).await;
        let res: Result<Value, RpcError> = peer
            .call_typed(
                METHOD_STORE_ENSURE_TABLE,
                &StoreEnsureTableParams { store_id: sid, spec: sm_spec.clone() },
                t,
                None,
            )
            .await;
        assert!(res.is_ok(), "{label} ensure store_members: {res:?}");
    }
    for who in ["human:dave", "human:eve", "human:frank", "human:revtag", "human:mallory", "human:owner"] {
        let tok = mint_store_auth_token(&secret, Some(scope), who).unwrap();
        let (peer, sid) = connect(&mu_target, tok).await;
        let res: Result<StoreReadResult, RpcError> = peer
            .call_typed(
                METHOD_STORE_READ,
                &StoreReadParams {
                    store_id: sid,
                    req: StoreRead::TableQuery {
                        table: "store_members".into(),
                        query: TableQuery::new().limit(10),
                    },
                },
                t,
                None,
            )
            .await;
        let err = match res {
            Err(e) => e,
            Ok(v) => panic!("expected Forbidden for {who} read store_members, got {v:?}"),
        };
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{who} read store_members: {err:?}");
    }
    // SingleUser agent may still ensure store_members over RPC.
    let (su_peer, su_sid) =
        connect(&su_target, mint_store_auth_token(&secret, Some(scope), "agent:team").unwrap()).await;
    let su_res: Result<Value, RpcError> = su_peer
        .call_typed(
            METHOD_STORE_ENSURE_TABLE,
            &StoreEnsureTableParams { store_id: su_sid, spec: sm_spec },
            t,
            None,
        )
        .await;
    assert!(su_res.is_ok(), "SingleUser ensure store_members: {su_res:?}");
    shutdown.cancel();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn store_runtime_bridge_enforces_state_view_and_oneshot_jsonrpc_envelope() {
    use impromptu_core::plugin::HostContext;
    use impromptu_store::in_memory_store;
    use serde_json::Value;

    let tmp = tempfile::tempdir().unwrap();
    let own_log = tmp.path().join("own_view.log");
    let full_log = tmp.path().join("full_view.log");
    let stdin_log = tmp.path().join("oneshot_stdin.json");

    // 1. OOP `scope = "store"` plugin: `state = "own"` on before (must reject foreign state/get),
    //    `state = "full"` on after (must allow foreign state/get).
    let peeker_dir = tmp.path().join("peeker");
    fs::create_dir_all(&peeker_dir).unwrap();
    fs::write(
        peeker_dir.join("peeker.sh"),
        r#"#!/bin/sh
next_id=9000
while IFS= read -r line; do
  [ -z "$line" ] && continue
  mid=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocol_version":1,"name":"peeker","version":"0.1.0","methods":[]}}\n' "$mid"
      ;;
    *'"method":"plugin/shutdown"'*)
      exit 0
      ;;
    *'"method":"event/handle"'*)
      next_id=$((next_id + 1))
      printf '{"jsonrpc":"2.0","id":%s,"method":"state/get","params":{"key":"other.secret"}}\n' "$next_id"
      IFS= read -r sline || exit 1
      case "$line" in
        *'"kind":"store.commit.before"'*) printf '%s\n' "$sline" > "$OWN_LOG" ;;
        *'"kind":"store.commit.after"'*) printf '%s\n' "$sline" > "$FULL_LOG" ;;
      esac
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$mid"
      ;;
  esac
done
"#,
    )
    .unwrap();
    fs::write(
        peeker_dir.join("plugin.toml"),
        format!(
            "name = \"peeker\"\nversion = \"0.1.0\"\nscope = \"store\"\n\
             cmd = [\"/bin/sh\", \"peeker.sh\"]\nhandshake = true\npermissions = [\"callbacks\"]\n\n\
             [env]\nOWN_LOG = \"{}\"\nFULL_LOG = \"{}\"\n\n\
             [[callbacks]]\npattern = \"store.commit.before\"\nmode = \"blocking\"\nstate = \"own\"\npriority = 10\n\n\
             [[callbacks]]\npattern = \"store.commit.after\"\nmode = \"blocking\"\nstate = \"full\"\npriority = 10\n",
            own_log.display(),
            full_log.display(),
        ),
    )
    .unwrap();

    // 2. One-shot `scope = "store"` plugin: records stdin JSON-RPC 2.0 envelope and emits a
    //    non-array `emit` field when triggered with `"bad_emit":true`.
    let oneshot_dir = tmp.path().join("oneshot_chk");
    fs::create_dir_all(&oneshot_dir).unwrap();
    fs::write(
        oneshot_dir.join("hook.sh"),
        r#"#!/bin/sh
body=$(cat)
printf '%s' "$body" > "$STDIN_LOG"
case "$body" in
  *'"bad_emit":true'*) printf '{"ok":true,"emit":"not-an-array"}\n' ;;
  *) printf '{"ok":true}\n' ;;
esac
"#,
    )
    .unwrap();
    fs::write(
        oneshot_dir.join("plugin.toml"),
        format!(
            "name = \"oneshot_chk\"\nversion = \"0.1.0\"\nscope = \"store\"\n\
             permissions = [\"callbacks\"]\n\n\
             [env]\nSTDIN_LOG = \"{}\"\n\n\
             [[callbacks]]\npattern = \"store.commit.before\"\nmode = \"blocking\"\n\
             state = \"none\"\npriority = 20\ncommand = [\"/bin/sh\", \"hook.sh\"]\n",
            stdin_log.display(),
        ),
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\", \"{}\"]\n\n\
             [plugins.peeker]\nallow = [\"events.blocking\"]\n\n\
             [plugins.oneshot_chk]\nallow = [\"events.blocking\"]\n",
            peeker_dir.display(),
            oneshot_dir.display(),
        ),
    )
    .unwrap();

    let store = in_memory_store();
    let loaded = store
        .hooks()
        .expect("hooked store")
        .load_oop_store_plugins(Some(&cfg_path), &[], HostContext::default())
        .await
        .expect("load store plugins");
    assert_eq!(loaded, 2);

    store
        .commit_async(&[], &[c_node("n-ok", "human:owner", json!({"ok": true}))])
        .await
        .expect("valid commit");

    let own_resp: Value = serde_json::from_str(&fs::read_to_string(&own_log).unwrap()).unwrap();
    let own_err = own_resp["error"]["message"].as_str().unwrap_or("");
    assert!(
        own_err.contains("cannot read foreign state key"),
        "state = own must reject foreign state/get, got: {own_resp}"
    );
    let full_resp: Value = serde_json::from_str(&fs::read_to_string(&full_log).unwrap()).unwrap();
    assert!(
        full_resp.get("result").is_some() && full_resp.get("error").is_none(),
        "state = full must allow foreign state/get, got: {full_resp}"
    );

    let env_json: Value = serde_json::from_str(&fs::read_to_string(&stdin_log).unwrap()).unwrap();
    assert_eq!(env_json["jsonrpc"], "2.0");
    assert_eq!(env_json["method"], "event/handle");
    assert_eq!(env_json["params"]["kind"], "store.commit.before");
    assert!(env_json["params"]["payload"].is_object(), "got: {env_json}");
    assert!(env_json["params"].get("state").is_none(), "state = none omits state: {env_json}");

    let err = store
        .commit_async(&[], &[c_node("n-bad", "human:owner", json!({"bad_emit": true}))])
        .await
        .expect_err("non-array emit must fail closed")
        .to_string();
    assert!(err.contains("invalid emit from 'oneshot_chk'"), "unexpected err: {err}");

    store.hooks().unwrap().shutdown_oop_plugins().await;
}

#[test]
fn m2_2a25_rpc_stamp_commit_meta_revocation_and_default_human() {
    use impromptu_store::backend::{CommitAuthResolver, CommitCallerAuth};
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::rpc_server::{StoreServerAuth, StoreSessionAuth};
    use impromptu_store::{
        mint_store_auth_token, mint_wake_token, Caller, ColSpec, ColType, CommitMeta,
        CommitPrivilege, CommitProvenance, Node, SqlVal, TableSchema, WakeTokenClaims,
        STORE_PRINCIPAL,
    };
    use std::collections::BTreeMap;

    #[derive(Clone)]
    enum NodeOverride {
        Node(Node),
        Err(String),
        Unexpected,
    }

    struct AuthOverlayBackend {
        inner: MemoryBackend,
        node_reads: Mutex<Vec<String>>,
        overrides: Mutex<BTreeMap<String, NodeOverride>>,
    }

    impl AuthOverlayBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                node_reads: Mutex::new(Vec::new()),
                overrides: Mutex::new(BTreeMap::new()),
            })
        }

        fn ensure_members(&self) {
            self.inner
                .ensure_table_spec(&TableSpec {
                    name: "store_members".into(),
                    primary_key: "principal".into(),
                    columns: vec![
                        ColSpec::new("principal", ColType::Text),
                        ColSpec::new("role", ColType::Text),
                        ColSpec::new("status", ColType::Text),
                    ],
                    indexes: Vec::new(),
                    versioned: true,
                })
                .unwrap();
        }

        fn seed_member(&self, principal: &str, role: &str, status: &str) {
            self.ensure_members();
            self.inner
                .commit(
                    &[],
                    &[CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text(principal.into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text(principal.into())),
                            ("role".into(), SqlVal::Text(role.into())),
                            ("status".into(), SqlVal::Text(status.into())),
                        ]),
                        actor: STORE_PRINCIPAL.into(),
                        silent: false,
                    }],
                )
                .unwrap();
        }

        fn set_override(&self, id: &str, ov: NodeOverride) {
            self.overrides.lock().unwrap().insert(id.to_string(), ov);
        }

        fn clear_overrides(&self) {
            self.overrides.lock().unwrap().clear();
        }

        fn reset_reads(&self) {
            self.node_reads.lock().unwrap().clear();
        }

        fn node_reads(&self) -> Vec<String> {
            self.node_reads.lock().unwrap().clone()
        }

        fn actor_reads(&self) -> Vec<String> {
            self.node_reads
                .lock()
                .unwrap()
                .iter()
                .filter(|id| id.as_str() != STORE_META_NODE_ID)
                .cloned()
                .collect()
        }
    }

    impl StoreBackend for AuthOverlayBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                self.node_reads.lock().unwrap().push(id.clone());
                if let Some(ov) = self.overrides.lock().unwrap().get(id).cloned() {
                    return match ov {
                        NodeOverride::Node(n) => Ok(StoreReadResult::Node(Some(n))),
                        NodeOverride::Err(e) => Err(e),
                        NodeOverride::Unexpected => Ok(StoreReadResult::Nodes(Vec::new())),
                    };
                }
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    let raw_node = |id: &str, tags: &[&str], deleted: bool| Node {
        id: id.to_string(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: STORE_PRINCIPAL.to_string(),
        body: json!({}),
        version: 1,
        updated_at: 1,
        deleted,
    };
    let secret = [0x42u8; 32];
    let scope = "m2-2a25-rpc-scope";
    let bound_sess = |auth: &StoreServerAuth, principal: &str| {
        let s = StoreSessionAuth::new(auth.clone());
        let tok = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        s.verify_hello(Some(&tok), None).unwrap();
        s
    };
    let admin_sess = |auth: &StoreServerAuth| {
        let s = StoreSessionAuth::new(auth.clone());
        s.verify_hello(Some(&hex::encode(secret)), None).unwrap();
        s
    };
    let make_wt = |store: &Store, agent: &str, init: &str, prov: CommitProvenance| {
        mint_wake_token(
            &secret,
            Some(scope),
            &WakeTokenClaims {
                agent_principal: agent.into(),
                initiating_principal: init.into(),
                provenance: prov,
                event_seq: 1,
                expires_at_ms: store.now_ms() + 60_000,
            },
        )
        .unwrap()
    };
    let spoof = || CommitMeta {
        initiating_principal: Some("human:alice".into()),
        provenance: Some(CommitProvenance::Directive),
        caller_privilege: Some(CommitPrivilege::Owner),
        ..Default::default()
    };
    let rev_tags = [
        "disabled",
        "status:suspended",
        "role:revoked",
        "rbac:denied",
        " DISABLED ",
        "Role:Revoked",
        " Status:Suspended ",
        " RBAC:DENIED ",
    ];

    // 1. SingleUser (!is_mu, absent & empty store_members): human:owner unchanged, 0 actor/agent
    //    node reads even with client provenance or wake_token.
    let be = AuthOverlayBackend::new();
    let store = Store::from_backend_unhooked(Arc::clone(&be) as Arc<dyn StoreBackend>);
    let auth = StoreServerAuth::with_secret(secret, Some(scope.into()));
    for id in ["human:owner", "human:alice", "agent:alice--bot", "agent:team-bot"] {
        be.set_override(id, NodeOverride::Err("must not read on SingleUser".into()));
    }
    for create_empty in [false, true] {
        if create_empty {
            be.ensure_members();
        }
        be.reset_reads();
        let m_def = bound_sess(&auth, "human:owner")
            .stamp_commit_meta(&Caller::human_owner(), &store, CommitMeta::default())
            .unwrap();
        assert!(m_def.provenance.is_none() && m_def.caller_privilege.is_none());
        let m_prov = bound_sess(&auth, "human:owner")
            .stamp_commit_meta(&Caller::human_owner(), &store, spoof())
            .unwrap();
        assert_eq!(m_prov.provenance, Some(CommitProvenance::Directive));
        let m_owned = bound_sess(&auth, "agent:alice--bot")
            .stamp_commit_meta(&Caller::raw("agent:alice--bot"), &store, spoof())
            .unwrap();
        assert_eq!(m_owned.provenance, Some(CommitProvenance::Request));
        let wt_owned = make_wt(&store, "agent:alice--bot", "human:owner", CommitProvenance::Directive);
        let m_wt_owned = bound_sess(&auth, "agent:alice--bot")
            .stamp_commit_meta(
                &Caller::raw("agent:alice--bot"),
                &store,
                CommitMeta { wake_token: Some(wt_owned), ..Default::default() },
            )
            .unwrap();
        assert_eq!(m_wt_owned.provenance, Some(CommitProvenance::Directive));
        let wt_team = make_wt(&store, "agent:team-bot", "human:owner", CommitProvenance::Directive);
        for sess in [bound_sess(&auth, "agent:team-bot"), admin_sess(&auth)] {
            let m = sess
                .stamp_commit_meta(
                    &Caller::raw("agent:team-bot"),
                    &store,
                    CommitMeta { wake_token: Some(wt_team.clone()), ..Default::default() },
                )
                .unwrap();
            assert_eq!(m.provenance, Some(CommitProvenance::Directive));
        }
        assert!(be.actor_reads().is_empty(), "empty={create_empty}: {:?}", be.actor_reads());
    }

    // 2. Populated store_members (no resolver and Ok(None) resolver).
    be.clear_overrides();
    for (p, r, s) in [
        ("human:alice", "owner", "active"),
        ("human:carol", "admin", "active"),
        ("human:bob", "member", "active"),
        ("human:guest", "guest", "active"),
        ("human:susp", "owner", "suspended"),
        ("human:rev", "admin", "revoked"),
        ("human:owner", "owner", "active"),
        ("human:OWNER", "owner", "active"),
    ] {
        be.seed_member(p, r, s);
    }
    let mu_auth = StoreServerAuth::with_secret(secret, Some(scope.into())).with_multi_user(true);
    let none_res_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_auth_resolver(CommitAuthResolver::new(|_, _| Ok(None)));

    // Already-untrusted callers perform 0 Node reads (incl. 0 store:meta with server_multi_user).
    for who in [
        "human:guest",
        "human:susp",
        "human:rev",
        "human:unlisted",
        "human:owner",
        "human:OWNER",
        "agent:guest--bot",
        "agent:owner--bot",
    ] {
        be.reset_reads();
        let m = bound_sess(&mu_auth, who)
            .stamp_commit_meta(&Caller::raw(who), &store, spoof())
            .unwrap();
        assert_eq!(m.provenance, Some(CommitProvenance::UntrustedData), "{who}");
        assert_eq!(m.caller_privilege, Some(CommitPrivilege::None), "{who}");
        assert!(be.node_reads().is_empty(), "0 Node reads for {who}: {:?}", be.node_reads());
    }

    // Active owner/admin/member revoked by any of the 4 tags (incl. raw unnormalized); deleted
    // node does not revoke.
    for (who, want_priv, want_prov) in [
        ("human:alice", CommitPrivilege::Owner, CommitProvenance::Directive),
        ("human:carol", CommitPrivilege::Admin, CommitProvenance::Request),
        ("human:bob", CommitPrivilege::None, CommitProvenance::Request),
    ] {
        for tag in rev_tags {
            be.clear_overrides();
            be.set_override(who, NodeOverride::Node(raw_node(who, &[tag], false)));
            for srv in [&auth, &none_res_auth] {
                let m = bound_sess(srv, who)
                    .stamp_commit_meta(&Caller::raw(who), &store, spoof())
                    .unwrap();
                assert_eq!(m.provenance, Some(CommitProvenance::UntrustedData), "{who} {tag:?}");
                assert_eq!(m.caller_privilege, Some(CommitPrivilege::None), "{who} {tag:?}");
            }
        }
        be.clear_overrides();
        be.set_override(
            who,
            NodeOverride::Node(raw_node(who, &[" DISABLED ", "Role:Revoked"], true)),
        );
        let m = bound_sess(&auth, who)
            .stamp_commit_meta(&Caller::raw(who), &store, spoof())
            .unwrap();
        assert_eq!(m.provenance, Some(want_prov), "deleted {who}");
        assert_eq!(m.caller_privilege, Some(want_priv), "deleted {who}");
    }

    // Owned agent (without and with wake_token) and unprefixed agent (with wake_token, bound +
    // admin) on populated store_members.
    let wt_owned = make_wt(&store, "agent:alice--bot", "human:alice", CommitProvenance::Directive);
    let wt_team_dir = make_wt(&store, "agent:team-bot", "human:alice", CommitProvenance::Directive);
    let wt_team_req = make_wt(&store, "agent:team-bot", "human:alice", CommitProvenance::Request);

    be.clear_overrides();
    assert_eq!(
        bound_sess(&mu_auth, "agent:alice--bot")
            .stamp_commit_meta(&Caller::raw("agent:alice--bot"), &store, spoof())
            .unwrap()
            .provenance,
        Some(CommitProvenance::Request)
    );
    assert_eq!(
        bound_sess(&mu_auth, "agent:alice--bot")
            .stamp_commit_meta(
                &Caller::raw("agent:alice--bot"),
                &store,
                CommitMeta { wake_token: Some(wt_owned.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
        Some(CommitProvenance::Directive)
    );
    for (rev_id, tag) in [("human:alice", " DISABLED "), ("agent:alice--bot", "Role:Revoked")] {
        be.clear_overrides();
        be.set_override(rev_id, NodeOverride::Node(raw_node(rev_id, &[tag], false)));
        be.reset_reads();
        let m = bound_sess(&mu_auth, "agent:alice--bot")
            .stamp_commit_meta(&Caller::raw("agent:alice--bot"), &store, spoof())
            .unwrap();
        assert_eq!(m.provenance, Some(CommitProvenance::UntrustedData), "owned rev={rev_id}");
        if rev_id == "human:alice" {
            assert_eq!(be.node_reads(), vec!["human:alice"]);
        }
        be.reset_reads();
        let m_wt = bound_sess(&mu_auth, "agent:alice--bot")
            .stamp_commit_meta(
                &Caller::raw("agent:alice--bot"),
                &store,
                CommitMeta { wake_token: Some(wt_owned.clone()), ..Default::default() },
            )
            .unwrap();
        assert_eq!(m_wt.provenance, Some(CommitProvenance::UntrustedData), "owned wt rev={rev_id}");
        if rev_id == "human:alice" {
            assert!(!be.node_reads().contains(&"agent:alice--bot".to_string()));
        }
    }

    be.clear_overrides();
    for sess in [bound_sess(&mu_auth, "agent:team-bot"), admin_sess(&mu_auth)] {
        assert_eq!(
            sess.stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &store,
                CommitMeta { wake_token: Some(wt_team_dir.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
            Some(CommitProvenance::Directive)
        );
        assert_eq!(
            sess.stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &store,
                CommitMeta { wake_token: Some(wt_team_req.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
            Some(CommitProvenance::Request)
        );
    }
    be.set_override(
        "agent:team-bot",
        NodeOverride::Node(raw_node("agent:team-bot", &[" DISABLED "], false)),
    );
    for sess in [bound_sess(&mu_auth, "agent:team-bot"), admin_sess(&mu_auth)] {
        assert_eq!(
            sess.stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &store,
                CommitMeta { wake_token: Some(wt_team_dir.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
            Some(CommitProvenance::UntrustedData)
        );
    }
    be.set_override(
        "agent:team-bot",
        NodeOverride::Node(raw_node("agent:team-bot", &["disabled"], true)),
    );
    assert_eq!(
        bound_sess(&mu_auth, "agent:team-bot")
            .stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &store,
                CommitMeta { wake_token: Some(wt_team_dir.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
        Some(CommitProvenance::Directive)
    );
    // Revoked initiator skips agent-node read.
    be.clear_overrides();
    be.set_override(
        "human:alice",
        NodeOverride::Node(raw_node("human:alice", &["rbac:denied"], false)),
    );
    be.reset_reads();
    assert_eq!(
        bound_sess(&mu_auth, "agent:team-bot")
            .stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &store,
                CommitMeta { wake_token: Some(wt_team_dir.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
        Some(CommitProvenance::UntrustedData)
    );
    assert_eq!(be.node_reads(), vec!["human:alice"]);

    // Even with a CommitAuthResolver returning Owner/Directive for human:alice, revoked agent node
    // clamps owned agent and wake_token on MultiUser.
    let allow_alice_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_multi_user(true)
        .with_auth_resolver(CommitAuthResolver::new(|_, p| {
            Ok(Some(CommitCallerAuth {
                multi_user: true,
                privilege: CommitPrivilege::Owner,
                provenance: Some(CommitProvenance::Directive),
                initiating_principal: Some(p.to_string()),
            }))
        }));
    be.clear_overrides();
    be.set_override(
        "agent:alice--bot",
        NodeOverride::Node(raw_node("agent:alice--bot", &["Role:Revoked"], false)),
    );
    be.set_override(
        "agent:team-bot",
        NodeOverride::Node(raw_node("agent:team-bot", &[" DISABLED "], false)),
    );
    assert_eq!(
        bound_sess(&allow_alice_auth, "agent:alice--bot")
            .stamp_commit_meta(&Caller::raw("agent:alice--bot"), &store, spoof())
            .unwrap()
            .provenance,
        Some(CommitProvenance::UntrustedData)
    );
    assert_eq!(
        bound_sess(&allow_alice_auth, "agent:team-bot")
            .stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &store,
                CommitMeta { wake_token: Some(wt_team_dir.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
        Some(CommitProvenance::UntrustedData)
    );

    // Node read Err and unexpected StoreReadResult fail closed with CommitError::Backend.
    for (who, fault_id, raw) in [
        ("human:alice", "human:alice", CommitMeta::default()),
        ("agent:alice--bot", "human:alice", CommitMeta::default()),
        ("agent:alice--bot", "agent:alice--bot", CommitMeta::default()),
        (
            "agent:team-bot",
            "agent:team-bot",
            CommitMeta { wake_token: Some(wt_team_dir), ..Default::default() },
        ),
    ] {
        for ov in [NodeOverride::Err("boom".into()), NodeOverride::Unexpected] {
            be.clear_overrides();
            be.set_override(fault_id, ov);
            let err = bound_sess(&mu_auth, who)
                .stamp_commit_meta(&Caller::raw(who), &store, raw.clone())
                .err()
                .unwrap_or_else(|| panic!("who={who} fault={fault_id} must fail closed"));
            assert!(matches!(err, CommitError::Backend(_)), "who={who} fault={fault_id}: {err:?}");
        }
    }

    // 3. store:meta-only MultiUser: reject human:owner / human:OWNER (incl. agent:owner--bot and
    //    wake_token initiated by human:owner), raw " ROLE:GUEST ", raw revocation tags, and revoked
    //    agent nodes (owned and unprefixed wake_token).
    let meta_be = AuthOverlayBackend::new();
    meta_be
        .inner
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({ "multi_user": true }),
            }],
        )
        .unwrap();
    let meta_store = Store::from_backend_unhooked(Arc::clone(&meta_be) as Arc<dyn StoreBackend>);
    for id in ["human:owner", "human:OWNER", "human:alice"] {
        meta_be.set_override(id, NodeOverride::Node(raw_node(id, &["role:owner"], false)));
    }
    for def_p in ["human:owner", "human:OWNER"] {
        meta_be.reset_reads();
        let m = bound_sess(&auth, def_p)
            .stamp_commit_meta(&Caller::raw(def_p), &meta_store, spoof())
            .unwrap();
        assert_eq!(m.provenance, Some(CommitProvenance::UntrustedData), "{def_p}");
        assert_eq!(m.caller_privilege, None, "{def_p}");
        assert!(meta_be.actor_reads().is_empty(), "{def_p}: {:?}", meta_be.actor_reads());

        let wt_def_team = make_wt(&meta_store, "agent:team-bot", def_p, CommitProvenance::Directive);
        meta_be.reset_reads();
        let m_wt = bound_sess(&auth, "agent:team-bot")
            .stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &meta_store,
                CommitMeta { wake_token: Some(wt_def_team), ..Default::default() },
            )
            .unwrap();
        assert_eq!(m_wt.provenance, Some(CommitProvenance::UntrustedData), "wt init={def_p}");
        assert!(meta_be.actor_reads().is_empty(), "wt init={def_p}: {:?}", meta_be.actor_reads());
    }
    meta_be.reset_reads();
    let m_owner_bot = bound_sess(&auth, "agent:owner--bot")
        .stamp_commit_meta(&Caller::raw("agent:owner--bot"), &meta_store, spoof())
        .unwrap();
    assert_eq!(m_owner_bot.provenance, Some(CommitProvenance::UntrustedData));
    assert_eq!(m_owner_bot.caller_privilege, Some(CommitPrivilege::None));
    assert!(meta_be.actor_reads().is_empty(), "agent:owner--bot: {:?}", meta_be.actor_reads());

    // Raw " ROLE:GUEST " and raw revocation tags on store:meta-only MultiUser.
    for tag in ["role:guest", " ROLE:GUEST "].into_iter().chain(rev_tags) {
        meta_be.set_override("human:bob", NodeOverride::Node(raw_node("human:bob", &[tag], false)));
        let m = bound_sess(&auth, "human:bob")
            .stamp_commit_meta(&Caller::raw("human:bob"), &meta_store, spoof())
            .unwrap();
        assert_eq!(m.provenance, Some(CommitProvenance::UntrustedData), "meta-only tag={tag:?}");
    }
    meta_be.set_override(
        "human:bob",
        NodeOverride::Node(raw_node("human:bob", &["role:owner", " DISABLED "], false)),
    );
    assert_eq!(
        bound_sess(&auth, "human:bob")
            .stamp_commit_meta(&Caller::raw("human:bob"), &meta_store, spoof())
            .unwrap()
            .provenance,
        Some(CommitProvenance::UntrustedData)
    );
    meta_be.set_override(
        "human:bob",
        NodeOverride::Node(raw_node("human:bob", &[" ROLE:GUEST ", "disabled"], true)),
    );
    assert_eq!(
        bound_sess(&auth, "human:bob")
            .stamp_commit_meta(&Caller::raw("human:bob"), &meta_store, spoof())
            .unwrap()
            .provenance,
        Some(CommitProvenance::Request)
    );
    assert_eq!(
        bound_sess(&auth, "human:alice")
            .stamp_commit_meta(&Caller::raw("human:alice"), &meta_store, spoof())
            .unwrap()
            .provenance,
        Some(CommitProvenance::Directive)
    );

    // Owned agent and unprefixed wake_token on store:meta-only MultiUser.
    let meta_wt_team = make_wt(
        &meta_store,
        "agent:team-bot",
        "human:alice",
        CommitProvenance::Directive,
    );
    assert_eq!(
        bound_sess(&auth, "agent:alice--bot")
            .stamp_commit_meta(&Caller::raw("agent:alice--bot"), &meta_store, spoof())
            .unwrap()
            .provenance,
        Some(CommitProvenance::Request)
    );
    assert_eq!(
        bound_sess(&auth, "agent:team-bot")
            .stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &meta_store,
                CommitMeta { wake_token: Some(meta_wt_team.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
        Some(CommitProvenance::Directive)
    );
    meta_be.set_override(
        "agent:alice--bot",
        NodeOverride::Node(raw_node("agent:alice--bot", &["Role:Revoked"], false)),
    );
    meta_be.set_override(
        "agent:team-bot",
        NodeOverride::Node(raw_node("agent:team-bot", &[" DISABLED "], false)),
    );
    assert_eq!(
        bound_sess(&auth, "agent:alice--bot")
            .stamp_commit_meta(&Caller::raw("agent:alice--bot"), &meta_store, spoof())
            .unwrap()
            .provenance,
        Some(CommitProvenance::UntrustedData)
    );
    for sess in [bound_sess(&auth, "agent:team-bot"), admin_sess(&auth)] {
        assert_eq!(
            sess.stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &meta_store,
                CommitMeta { wake_token: Some(meta_wt_team.clone()), ..Default::default() },
            )
            .unwrap()
            .provenance,
            Some(CommitProvenance::UntrustedData)
        );
    }
    for ov in [NodeOverride::Err("boom".into()), NodeOverride::Unexpected] {
        meta_be.set_override("human:bob", ov.clone());
        let err = bound_sess(&auth, "human:bob")
            .stamp_commit_meta(&Caller::raw("human:bob"), &meta_store, CommitMeta::default())
            .unwrap_err();
        assert!(matches!(err, CommitError::Backend(_)), "meta-only human:bob: {err:?}");
        meta_be.set_override("agent:team-bot", ov);
        let err = bound_sess(&auth, "agent:team-bot")
            .stamp_commit_meta(
                &Caller::raw("agent:team-bot"),
                &meta_store,
                CommitMeta { wake_token: Some(meta_wt_team.clone()), ..Default::default() },
            )
            .unwrap_err();
        assert!(matches!(err, CommitError::Backend(_)), "meta-only agent:team-bot: {err:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_stamp_commit_meta_honors_downward_caller_privilege_ceiling() {
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, StoreServerAuth, StoreSessionAuth,
    };
    use impromptu_store::{
        mint_store_auth_token, Caller, ColSpec, ColType, CommitMeta, CommitPrivilege,
        CommitProvenance, ProtectedWrites, ProtectedWritesRules, SqlVal, StoreHooks, TableSchema,
        OMITTED_ACTOR, POLICY_RBAC, STORE_PRINCIPAL,
    };
    use std::collections::BTreeMap;

    struct ReadCountingBackend {
        inner: MemoryBackend,
        node_reads: Mutex<Vec<String>>,
    }
    impl ReadCountingBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self { inner: MemoryBackend::new(), node_reads: Mutex::new(Vec::new()) })
        }
        fn reset_reads(&self) {
            self.node_reads.lock().unwrap().clear();
        }
        fn actor_reads(&self) -> Vec<String> {
            self.node_reads
                .lock()
                .unwrap()
                .iter()
                .filter(|id| id.as_str() != STORE_META_NODE_ID)
                .cloned()
                .collect()
        }
    }
    impl StoreBackend for ReadCountingBackend {
        fn ensure_table(&self, s: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                self.node_reads.lock().unwrap().push(id.clone());
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    let members_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    let member_put = |p: &str, r: &str, actor: &str| CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(p.into()),
        values: BTreeMap::from([
            ("principal".into(), SqlVal::Text(p.into())),
            ("role".into(), SqlVal::Text(r.into())),
            ("status".into(), SqlVal::Text("active".into())),
        ]),
        actor: actor.into(),
        silent: false,
    };
    let secret = [0x66u8; 32];
    let scope = "rpc-priv-ceiling";
    let bound_sess = |auth: &StoreServerAuth, principal: &str| {
        let s = StoreSessionAuth::new(auth.clone());
        let tok = mint_store_auth_token(&secret, Some(scope), principal).unwrap();
        s.verify_hello(Some(&tok), None).unwrap();
        s
    };
    let admin_sess = |auth: &StoreServerAuth| {
        let s = StoreSessionAuth::new(auth.clone());
        s.verify_hello(Some(&hex::encode(secret)), None).unwrap();
        s
    };
    let raw_meta = |prov: Option<CommitProvenance>, cp: Option<CommitPrivilege>| CommitMeta {
        provenance: prov,
        caller_privilege: cp,
        ..Default::default()
    };
    let none = Some(CommitPrivilege::None);
    let admin = Some(CommitPrivilege::Admin);
    let owner = Some(CommitPrivilege::Owner);
    let req = Some(CommitProvenance::Request);
    let dir = Some(CommitProvenance::Directive);

    // 1. SingleUser: raw = Some(None | Admin | Owner) stays None with 0 actor reads.
    let su_be = ReadCountingBackend::new();
    let su_store = Store::from_backend_unhooked(Arc::clone(&su_be) as Arc<dyn StoreBackend>);
    let su_auth = StoreServerAuth::with_secret(secret, Some(scope.into()));
    for create_empty in [false, true] {
        if create_empty {
            su_be.ensure_table_spec(&members_spec).unwrap();
        }
        su_be.reset_reads();
        for prov in [None, req, dir] {
            for cp in [None, none, admin, owner] {
                let m = bound_sess(&su_auth, "human:alice")
                    .stamp_commit_meta(&Caller::raw("human:alice"), &su_store, raw_meta(prov, cp))
                    .unwrap();
                assert_eq!(m.caller_privilege, None, "su empty={create_empty} {prov:?} {cp:?}");
            }
        }
        assert!(su_be.actor_reads().is_empty(), "su reads: {:?}", su_be.actor_reads());
    }

    // 2. Populated store_members MultiUser (plus Admin/Unarmed passthrough).
    let mu_be = Arc::new(MemoryBackend::new());
    mu_be.ensure_table_spec(&members_spec).unwrap();
    mu_be
        .ensure_table_spec(&TableSpec {
            name: "reaction_catalog".into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text)],
            indexes: Vec::new(),
            versioned: true,
        })
        .unwrap();
    mu_be
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["kind:policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "multi_user": true }),
                },
                member_put("human:alice", "owner", STORE_PRINCIPAL),
                member_put("human:carol", "admin", STORE_PRINCIPAL),
                member_put("human:bob", "member", STORE_PRINCIPAL),
                CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({
                        "enabled": true,
                        "members_table": "store_members",
                        "table_rules": {
                            "store_members": {
                                "write_min_role": "admin",
                                "admin_max_role_value": "member",
                                "role_col": "role",
                                "status_col": "status",
                                "last_owner_guard": true
                            }
                        }
                    }),
                },
            ],
        )
        .unwrap();
    let mu_store = Store::from_backend_unhooked(Arc::clone(&mu_be) as Arc<dyn StoreBackend>);
    let mu_auth = StoreServerAuth::with_secret(secret, Some(scope.into())).with_multi_user(true);
    for (who, prov, raw_cp, want_cp) in [
        ("human:carol", None, none, none),
        ("human:carol", req, none, none),
        ("human:carol", None, owner, admin),
        ("human:carol", req, owner, admin),
        ("human:carol", req, None, admin),
        ("human:alice", None, admin, admin),
        ("human:alice", dir, admin, admin),
        ("human:alice", None, none, none),
        ("human:alice", dir, none, none),
        ("human:alice", dir, owner, owner),
        ("human:alice", req, admin, none),
        ("human:bob", None, owner, none),
        ("human:bob", None, admin, none),
        ("human:bob", req, owner, none),
        ("human:bob", req, admin, none),
    ] {
        let m = bound_sess(&mu_auth, who)
            .stamp_commit_meta(&Caller::raw(who), &mu_store, raw_meta(prov, raw_cp))
            .unwrap();
        assert_eq!(m.caller_privilege, want_cp, "mu {who} {prov:?} {raw_cp:?}");
    }

    let unarmed_sess = StoreSessionAuth::new(StoreServerAuth::unarmed());
    for (label, sess) in [("admin", admin_sess(&mu_auth)), ("unarmed", unarmed_sess)] {
        for cp in [None, none, admin, owner] {
            let m = sess
                .stamp_commit_meta(&Caller::raw("human:bob"), &mu_store, raw_meta(dir, cp))
                .unwrap();
            assert_eq!(m.caller_privilege, cp, "{label} passthrough {cp:?}");
            assert_eq!(m.provenance, dir, "{label} passthrough prov");
        }
    }

    // 3. store:meta-only MultiUser (from_res == false).
    let meta_be = Arc::new(MemoryBackend::new());
    meta_be
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec!["kind:policy".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "multi_user": true }),
                },
                CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["human".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("human:carol".into()),
                    tags: vec!["human".into(), "role:admin".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    let meta_store = Store::from_backend_unhooked(meta_be);
    for (who, prov, raw_cp, want_cp) in [
        ("human:alice", None, admin, admin),
        ("human:alice", dir, admin, admin),
        ("human:alice", None, none, none),
        ("human:alice", dir, none, none),
        ("human:alice", None, owner, None),
        ("human:alice", dir, owner, None),
        ("human:alice", None, None, None),
        ("human:alice", req, admin, none),
        ("human:carol", None, none, none),
        ("human:carol", req, none, none),
        ("human:carol", None, None, None),
        ("human:carol", req, None, None),
        ("human:carol", req, admin, None),
        ("human:carol", dir, owner, None),
        ("human:owner", dir, owner, None),
    ] {
        let m = bound_sess(&su_auth, who)
            .stamp_commit_meta(&Caller::raw(who), &meta_store, raw_meta(prov, raw_cp))
            .unwrap();
        assert_eq!(m.caller_privilege, want_cp, "meta-only {who} {prov:?} {raw_cp:?}");
    }

    // 4. End-to-end principal-bound RPC hop: Admin + raw = Some(None) is rejected on seeded
    //    policy:rbac reaction_catalog and store_members, while unclamped Admin succeeds.
    let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
        human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
        ..Default::default()
    });
    let shared_be: Arc<dyn StoreBackend> = mu_be;
    let shared_hooks =
        StoreHooks::with_default_policy("rpc-priv-e2e", Arc::clone(&shared_be), pw).unwrap();
    struct SharedMemOpener {
        backend: Arc<dyn StoreBackend>,
        hooks: Arc<StoreHooks>,
    }
    impl StoreServerOpener for SharedMemOpener {
        fn open(&self, _p: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.backend),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: Some(Arc::clone(&self.hooks)),
            })
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let sock_path = tmp.path().join("priv_ceiling.sock");
    let net_auth = StoreServerAuth::with_secret(secret, Some(scope.into()))
        .with_primary_target("memory")
        .with_multi_user(true);
    let opener = Arc::new(SharedMemOpener { backend: shared_be, hooks: shared_hooks });
    let shutdown = CancellationToken::new();
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let sd_srv = shutdown.clone();
    let srv_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                () = sd_srv.cancelled() => break,
                acc = listener.accept() => {
                    let Ok((stream, _)) = acc else { break };
                    let r = build_store_registry_with_auth(
                        "store",
                        Some("0.1.0"),
                        opener.clone(),
                        net_auth.clone(),
                        sd_srv.child_token(),
                    )
                    .unwrap();
                    tokio::spawn(async move {
                        let (sr, sw) = stream.into_split();
                        RpcPeer::serve(BufReader::new(sr), sw, r, None).await;
                    });
                }
            }
        }
    });
    let tok = mint_store_auth_token(&secret, Some(scope), "human:carol").unwrap();
    let sp = sock_path.clone();
    let client_be = tokio::task::spawn_blocking(move || {
        RpcStoreBackend::connect_unix_with_token(
            &sp,
            Some(tok),
            StoreOpenParams { target: "memory".into(), ..Default::default() },
        )
    })
    .await
    .unwrap()
    .unwrap();
    let carol_store = Store::from_backend_unhooked(Arc::new(client_be));
    let carol = Caller::human("carol").unwrap();
    let rc_op = |id: &str| CommitOp::TablePut {
        table: "reaction_catalog".into(),
        pk: SqlVal::Text(id.into()),
        values: BTreeMap::from([("id".into(), SqlVal::Text(id.into()))]),
        actor: OMITTED_ACTOR.into(),
        silent: false,
    };
    for (op_name, op) in [
        ("reaction_catalog", rc_op("rx-clamped")),
        ("store_members", member_put("human:eve", "member", OMITTED_ACTOR)),
    ] {
        let err = carol_store
            .commit_with_meta(&carol, &[], &[op], raw_meta(req, none))
            .unwrap_err();
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{op_name}: {err:?}");
    }
    carol_store
        .commit_with_meta(&carol, &[], &[rc_op("rx-ok")], raw_meta(req, owner))
        .expect("unclamped admin reaction_catalog");
    carol_store
        .commit_with_meta(
            &carol,
            &[],
            &[member_put("human:eve", "member", OMITTED_ACTOR)],
            raw_meta(req, None),
        )
        .expect("unclamped admin store_members");
    shutdown.cancel();
    let _ = srv_task.await;
}
